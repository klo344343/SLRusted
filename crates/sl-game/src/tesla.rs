//! Server-side Tesla gate detector and burst timing (`TeslaGateController`).

use std::collections::HashMap;

use sl_net::ConnectionId;
use sl_net::world::World;
use sl_proto::{ObjectTemplate, Schema};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Config {
    pub trigger_radius: f32,
    pub idle_radius: f32,
    pub windup_time: f32,
    pub cooldown_time: f32,
    pub inactive_time: f32,
}

impl Config {
    pub fn validate(self) -> Result<Self, &'static str> {
        let values = [
            self.trigger_radius,
            self.idle_radius,
            self.windup_time,
            self.cooldown_time,
            self.inactive_time,
        ];
        if values.iter().any(|v| !v.is_finite() || *v < 0.0) {
            return Err("TeslaGate settings must be finite and nonnegative");
        }
        Ok(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Player {
    pub connection: ConnectionId,
    pub role: i8,
    pub position: [f32; 3],
    pub alive: bool,
    /// `Scp106Role.CanActivateShock` is false while submerged.
    pub scp106_submerged: bool,
    /// SCP-079 idle range is based on its camera position, not its player transform.
    pub scp079_camera_position: Option<[f32; 3]>,
    /// SCP-106 idle range is false while Stalking.
    pub scp106_stalking: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    IdleStarted { gate: u32 },
    IdleStopped { gate: u32 },
    Triggered { gate: u32, player: ConnectionId },
    Shocked { gate: u32, player: ConnectionId },
    BurstComplete { gate: u32 },
    InstantBurst { gate: u32 },
}

#[derive(Clone, Debug)]
struct Gate {
    config: Config,
    position: [f32; 3],
    inactive: f32,
    /// Last encoded `InactiveTime` bytes published by this module. `None` before the first sync.
    synced_inactive: Option<Vec<u8>>,
    idle: bool,
    in_progress: bool,
    windup_left: f32,
    cooldown_left: f32,
    instant: bool,
    target: Option<ConnectionId>,
    shocked: bool,
}

#[derive(Clone, Debug, Default)]
pub struct TeslaGates {
    gates: Vec<(u32, Gate)>,
    index: HashMap<u32, usize>,
    behaviours: HashMap<u32, (u8, usize)>,
    special_roles: HashMap<ConnectionId, (bool, bool, Option<[f32; 3]>)>,
    templates: HashMap<u32, ObjectTemplate>,
    /// Number of `InactiveTime` writes attempted. Diagnostic for the idle regression test.
    sync_calls: u64,
}

impl TeslaGates {
    pub fn add(&mut self, id: u32, position: [f32; 3], config: Config) -> Result<(), &'static str> {
        let config = config.validate()?;
        if !position.iter().all(|v| v.is_finite()) {
            return Err("TeslaGate position must be finite");
        }
        if let Some(&i) = self.index.get(&id) {
            self.gates[i].1 = Gate::new(config, position);
        } else {
            self.index.insert(id, self.gates.len());
            self.gates.push((id, Gate::new(config, position)));
        }
        Ok(())
    }

    pub fn add_from_template(
        &mut self,
        id: u32,
        template: &sl_proto::ObjectTemplate,
        position: [f32; 3],
    ) -> Result<(), String> {
        let i = template
            .behaviour_index("TeslaGate")
            .ok_or_else(|| "TeslaGate component missing".to_owned())?;
        let b = &template.behaviours[i];
        let f = |key: &str| {
            b.settings
                .get(key)
                .and_then(serde_json::Value::as_f64)
                .map(|v| v as f32)
                .ok_or_else(|| {
                    format!("TeslaGate setting {key} missing; regenerate identities.json")
                })
        };
        let config = Config {
            trigger_radius: f("sizeOfTrigger")?,
            idle_radius: f("distanceToIdle")?,
            windup_time: f("windupTime")?,
            cooldown_time: f("cooldownTime")?,
            inactive_time: b
                .settings
                .get("InactiveTime")
                .and_then(serde_json::Value::as_f64)
                .map(|v| v as f32)
                .unwrap_or(0.0),
        };
        self.add(id, position, config).map_err(str::to_owned)?;
        let component = u8::try_from(i)
            .map_err(|_| "TeslaGate component index exceeds protocol range".to_owned())?;
        let sync_index = b
            .sync_var_index("InactiveTime")
            .ok_or_else(|| "TeslaGate InactiveTime SyncVar missing".to_owned())?;
        self.behaviours.insert(id, (component, sync_index));
        self.templates.insert(id, template.clone());
        Ok(())
    }

    pub fn handles(&self, id: u32) -> bool {
        self.index.contains_key(&id)
    }
    pub fn inactive_time(&self, id: u32) -> Option<f32> {
        self.index.get(&id).map(|&i| self.gates[i].1.inactive)
    }
    pub fn is_in_progress(&self, id: u32) -> bool {
        self.index
            .get(&id)
            .is_some_and(|&i| self.gates[i].1.in_progress)
    }
    pub fn network_indices(&self, id: u32) -> Option<(u8, usize)> {
        self.behaviours.get(&id).copied()
    }

    /// How many `InactiveTime` writes have been attempted. Used by the idle regression test.
    pub fn sync_calls(&self) -> u64 {
        self.sync_calls
    }
    pub fn gate_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.gates.iter().map(|(id, _)| *id)
    }

    pub fn gate_positions(&self) -> impl Iterator<Item = (u32, [f32; 3])> + '_ {
        self.gates.iter().map(|(id, g)| (*id, g.position))
    }

    /// The gate's idle radius (`TeslaGate.IsInIdleRange`), for the tantrum destruction.
    pub fn idle_radius(&self, id: u32) -> Option<f32> {
        self.index
            .get(&id)
            .map(|&i| self.gates[i].1.config.idle_radius)
    }

    /// `Scp2176Projectile.ServerOverloadTesla`: sets `InactiveTime = (InactiveTime > 0 ? 0.1 :
    /// lockdown_duration - 1.0)`, emits `RpcInstantBurst`, and clears `ServerSideIdle(false)`.
    pub fn overload_2176(
        &mut self,
        id: u32,
        lockdown_duration: f32,
        schema: &Schema,
        world: &mut World,
    ) -> Vec<Event> {
        let Some(&i) = self.index.get(&id) else {
            return Vec::new();
        };
        let mut events = Vec::new();
        let gate = &mut self.gates[i].1;
        gate.inactive = if gate.inactive > 0.0 {
            0.1
        } else {
            (lockdown_duration - 1.0).max(0.0)
        };
        events.push(Event::InstantBurst { gate: id });
        if gate.idle {
            gate.idle = false;
            events.push(Event::IdleStopped { gate: id });
        }
        self.sync_inactive_time(id, schema, world);
        events
    }
    pub fn special_role_state(
        &mut self,
        conn: ConnectionId,
        submerged: bool,
        stalking: bool,
        camera: Option<[f32; 3]>,
    ) {
        self.special_roles
            .insert(conn, (submerged, stalking, camera));
    }
    pub fn set_player_role_state(&self, players: &mut [Player]) {
        for p in players {
            if let Some((submerged, stalking, camera)) = self.special_roles.get(&p.connection) {
                p.scp106_submerged = *submerged;
                p.scp106_stalking = *stalking;
                p.scp079_camera_position = *camera;
            }
        }
    }

    /// Publishes `InactiveTime` only when a write is actually needed. The local cache alone is
    /// not sufficient: an external write through `SyncVars::set` or a direct `sync_vars`
    /// replacement must force the local value to be written again. Both the cache and the bytes
    /// currently in the world therefore have to match the value we would publish.
    pub fn sync_inactive_time(&mut self, id: u32, schema: &Schema, world: &mut World) -> bool {
        let Some(&i) = self.index.get(&id) else {
            return false;
        };
        let Some(template) = self.templates.get(&id) else {
            return false;
        };
        let Some(&(component, sync_index)) = self.behaviours.get(&id) else {
            return false;
        };
        let inactive = self.gates[i].1.inactive;
        let expected = inactive.to_le_bytes();
        let published = world
            .get(id)
            .and_then(|object| object.components.get(usize::from(component)))
            .and_then(|component| {
                let vars = &component.state().sync_vars;
                (sync_index < vars.len()).then(|| vars.get(sync_index))
            });
        if self.gates[i].1.synced_inactive.as_deref() == Some(expected.as_slice())
            && published == Some(expected.as_slice())
        {
            return false;
        }
        let Some(object) = world.get_mut(id) else {
            return false;
        };
        let changed = match crate::objects::set_sync_var(
            schema,
            template,
            object,
            "TeslaGate",
            "InactiveTime",
            serde_json::json!(inactive),
        ) {
            Ok(changed) => changed,
            Err(_) => return false,
        };
        // The first sync is due even when the world already holds the same bytes: after it the
        // gate is known to be published and the per-tick encode can be skipped.
        self.gates[i].1.synced_inactive = Some(expected.to_vec());
        self.sync_calls += 1;
        changed
    }

    /// `TeslaGateController.FixedUpdate`; `players` must be in `ReferenceHub.AllHubs` order.
    pub fn update(&mut self, players: &[Player], fixed_delta: f32) -> Vec<Event> {
        if !fixed_delta.is_finite() || fixed_delta < 0.0 {
            return Vec::new();
        }
        let mut events = Vec::new();
        for (id, gate) in &mut self.gates {
            if gate.inactive > 0.0 {
                gate.inactive = (gate.inactive - fixed_delta).max(0.0);
                continue;
            }
            let idle_player = players.iter().find(|p| p.alive && is_idle_range(gate, p));
            let should_idle = idle_player.is_some();
            if should_idle != gate.idle {
                gate.idle = should_idle;
                events.push(if should_idle {
                    Event::IdleStarted { gate: *id }
                } else {
                    Event::IdleStopped { gate: *id }
                });
            }
            let trigger = (!gate.in_progress)
                .then(|| {
                    players.iter().find(|p| {
                        p.alive
                            && can_shock(gate, p)
                            && distance(gate.position, p.position) < gate.config.trigger_radius
                    })
                })
                .flatten();
            if let Some(player) = trigger {
                gate.in_progress = true;
                gate.windup_left = gate.config.windup_time;
                gate.cooldown_left = gate.config.cooldown_time;
                gate.target = Some(player.connection);
                gate.instant = false;
                gate.shocked = false;
                events.push(Event::Triggered {
                    gate: *id,
                    player: player.connection,
                });
            }
            if gate.in_progress {
                if gate.instant {
                    gate.cooldown_left -= fixed_delta;
                    if gate.cooldown_left <= 0.0 {
                        gate.in_progress = false;
                        events.push(Event::BurstComplete { gate: *id });
                    }
                } else if !gate.shocked {
                    gate.windup_left -= fixed_delta;
                    if gate.windup_left <= 0.0 {
                        if let Some(player) = gate.target {
                            events.push(Event::Shocked { gate: *id, player });
                        }
                        gate.shocked = true;
                        gate.cooldown_left = gate.config.cooldown_time;
                    }
                } else {
                    gate.cooldown_left -= fixed_delta;
                    if gate.cooldown_left <= 0.0 {
                        gate.in_progress = false;
                        events.push(Event::BurstComplete { gate: *id });
                    }
                }
            }
        }
        events
    }

    /// `TeslaHitMsg`: validates the serialized `NetworkBehaviour` reference and the native
    /// 2.2x trigger-radius distance. `ReadNetworkBehaviour<TeslaGate>` resolves the component
    /// index as well as the net id; a wrong index would return a null gate on the client.
    pub fn validate_hit_message(&self, id: u32, component: u8, position: [f32; 3]) -> bool {
        self.index.get(&id).is_some_and(|&i| {
            let gate = &self.gates[i].1;
            self.behaviours
                .get(&id)
                .is_some_and(|(c, _)| *c == component)
                && position.iter().all(|v| v.is_finite())
                && distance(gate.position, position) <= gate.config.trigger_radius * 2.2
        })
    }

    /// SCP-079's authoritative public action: schedule the gate's short instant burst.
    pub fn scp079_burst(&mut self, id: u32) -> Option<Event> {
        let i = *self.index.get(&id)?;
        let gate = &mut self.gates[i].1;
        if gate.in_progress || gate.inactive > 0.0 {
            return None;
        }
        gate.in_progress = true;
        gate.instant = true;
        gate.shocked = true;
        gate.windup_left = 0.0;
        gate.cooldown_left = 0.5;
        Some(Event::InstantBurst { gate: id })
    }
}

impl Gate {
    fn new(config: Config, position: [f32; 3]) -> Self {
        Self {
            inactive: config.inactive_time,
            synced_inactive: None,
            config,
            position,
            idle: false,
            in_progress: false,
            windup_left: 0.0,
            cooldown_left: 0.0,
            instant: false,
            target: None,
            shocked: false,
        }
    }
}

fn can_shock(gate: &Gate, p: &Player) -> bool {
    if p.role == crate::roles::role::SCP_079 {
        return false;
    }
    if p.role == crate::roles::role::SCP_106 && p.scp106_submerged {
        return false;
    }
    distance(gate.position, p.position) < gate.config.trigger_radius
}

fn is_idle_range(gate: &Gate, p: &Player) -> bool {
    if p.role == crate::roles::role::SCP_079 {
        // `Scp079Role.IsInIdleRange`: the camera's grid cell equals the gate's
        // (`RoomUtils.CompareCoords`), not a distance check.
        return p
            .scp079_camera_position
            .is_some_and(|pos| crate::zones::coords(gate.position) == crate::zones::coords(pos));
    }
    if p.role == crate::roles::role::SCP_106 && p.scp106_stalking {
        return false;
    }
    distance(gate.position, p.position) < gate.config.idle_radius
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn gate_config() -> Config {
        Config {
            trigger_radius: 2.0,
            idle_radius: 4.0,
            windup_time: 1.0,
            cooldown_time: 2.0,
            inactive_time: 0.0,
        }
    }
    fn player(connection: ConnectionId, position: [f32; 3]) -> Player {
        Player {
            connection,
            role: crate::roles::role::CLASS_D,
            position,
            alive: true,
            scp106_submerged: false,
            scp079_camera_position: None,
            scp106_stalking: false,
        }
    }
    #[test]
    fn trigger_windup_burst_and_cooldown_are_distinct_events() {
        let mut gates = TeslaGates::default();
        gates.add(1, [0.0; 3], gate_config()).unwrap();
        let p = player(1, [1.0, 0.0, 0.0]);
        assert_eq!(
            gates.update(&[p], 0.1),
            vec![
                Event::IdleStarted { gate: 1 },
                Event::Triggered { gate: 1, player: 1 }
            ]
        );
        assert_eq!(
            gates.update(&[], 1.0),
            vec![
                Event::IdleStopped { gate: 1 },
                Event::Shocked { gate: 1, player: 1 }
            ]
        );
        assert!(gates.is_in_progress(1));
        assert_eq!(
            gates.update(&[], 2.0),
            vec![Event::BurstComplete { gate: 1 }]
        );
    }
    #[test]
    fn inactive_gate_does_not_idle_or_trigger_and_hit_validation_uses_22_radius() {
        let mut gates = TeslaGates::default();
        gates
            .add(
                1,
                [0.0; 3],
                Config {
                    inactive_time: 1.0,
                    ..gate_config()
                },
            )
            .unwrap();
        gates.behaviours.insert(1, (3, 0));
        assert!(gates.validate_hit_message(1, 3, [4.0, 0.0, 0.0]));
        assert!(!gates.validate_hit_message(1, 2, [4.0, 0.0, 0.0]));
        assert!(!gates.validate_hit_message(1, 3, [4.5, 0.0, 0.0]));
        assert!(gates.update(&[player(1, [1.0, 0.0, 0.0])], 0.5).is_empty());
    }
    #[test]
    fn scp106_sinkhole_and_079_never_shock_but_079_exposes_burst_hook() {
        let mut gates = TeslaGates::default();
        gates.add(1, [0.0; 3], gate_config()).unwrap();
        let mut f = player(1, [1.0, 0.0, 0.0]);
        f.role = crate::roles::role::SCP_106;
        f.scp106_submerged = true;
        assert!(
            !gates
                .update(&[f], 0.1)
                .iter()
                .any(|e| matches!(e, Event::Triggered { .. }))
        );
        assert_eq!(gates.scp079_burst(1), Some(Event::InstantBurst { gate: 1 }));
    }
    #[test]
    fn scp079_idles_a_gate_from_the_same_grid_cell() {
        let mut gates = TeslaGates::default();
        gates.add(1, [30.0, 0.0, 15.0], gate_config()).unwrap();
        let mut drone = player(1, [0.0, 6000.0, 0.0]);
        drone.role = crate::roles::role::SCP_079;
        // Same cell (GridScale 15/100/15), several meters away: still idling.
        drone.scp079_camera_position = Some([33.0, 2.0, 12.0]);
        assert_eq!(
            gates.update(&[drone], 0.1),
            vec![Event::IdleStarted { gate: 1 }]
        );
        // A neighbouring cell does not idle the gate.
        drone.scp079_camera_position = Some([45.0, 2.0, 15.0]);
        assert_eq!(
            gates.update(&[drone], 0.1),
            vec![Event::IdleStopped { gate: 1 }]
        );
    }

    /// `Session::update_tesla` calls `sync_inactive_time` every gameplay tick. Encoding the same
    /// SyncVar 600 times is wasted work; only a real change (including an external SyncVar write)
    /// may write again.
    #[test]
    fn unchanged_inactive_time_is_not_rewritten_every_tick() {
        use std::sync::Arc;

        use mirror_proto::component::{ComponentState, SyncVars};
        use serde_json::json;
        use sl_net::ServerConfig;
        use sl_proto::Schema;
        use sl_proto::templates::BehaviourTemplate;

        let schema = Arc::new(Schema {
            game_version: None,
            messages: Vec::new(),
            behaviours: Vec::new(),
            writers: HashMap::from([(
                "float".to_owned(),
                "Mirror.NetworkWriterExtensions::WriteFloat".to_owned(),
            )]),
            generated_writers: HashMap::new(),
            status_effects: HashMap::new(),
            central_master_key_pem: None,
            enums: Vec::new(),
        });
        let settings = HashMap::from([
            ("sizeOfTrigger".to_owned(), json!(2.0)),
            ("distanceToIdle".to_owned(), json!(4.0)),
            ("windupTime".to_owned(), json!(1.0)),
            ("cooldownTime".to_owned(), json!(2.0)),
            ("InactiveTime".to_owned(), json!(0.0)),
        ]);
        let behaviour = BehaviourTemplate {
            script: "TeslaGate".to_owned(),
            path: "TeslaGate".to_owned(),
            enabled: true,
            state: ComponentState::new(SyncVars::new(vec![1], vec![vec![0; 4]]), 0),
            custom_serialize: None,
            unset: Vec::new(),
            sync_vars: vec![("InactiveTime".to_owned(), "float".to_owned())],
            effects: Vec::new(),
            settings,
            door: None,
            blast: None,
            elevator: None,
            airlock: None,
            decontamination: Vec::new(),
        };
        let template = ObjectTemplate {
            scene_id: 0,
            asset_id: 0,
            server_only: false,
            object: "TeslaGate".to_owned(),
            local_scale: [1.0; 3],
            local_position: [0.0; 3],
            local_rotation: [0.0, 0.0, 0.0, 1.0],
            net_id_waypoint: false,
            colliders: Vec::new(),
            behaviours: vec![behaviour],
        };
        let mut server = sl_net::MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let id = world.spawn(
            &mut server,
            crate::objects::instantiate(&template),
            None,
            0.0,
        );
        let mut gates = TeslaGates::default();
        gates
            .add_from_template(id, &template, [0.0; 3])
            .expect("valid synthetic gate");

        for _ in 0..600 {
            gates.sync_inactive_time(id, &schema, &mut world);
        }
        assert_eq!(
            gates.sync_calls(),
            1,
            "an unchanged gate must not be resynchronized on later ticks"
        );

        // A direct SyncVars replacement bypasses the generated setter and its dirty bit.
        let replacement = SyncVars::new(vec![1], vec![99.0f32.to_le_bytes().to_vec()]);
        world.get_mut(id).unwrap().components[0]
            .state_mut()
            .sync_vars = replacement;
        gates.sync_inactive_time(id, &schema, &mut world);
        assert_eq!(
            gates.sync_calls(),
            2,
            "an external SyncVar write must force a rewrite"
        );
        let vars = &world.get(id).unwrap().components[0].state().sync_vars;
        assert_eq!(vars.get(0), &0.0f32.to_le_bytes());

        gates.overload_2176(id, 5.0, &schema, &mut world);
        assert_eq!(
            gates.sync_calls(),
            3,
            "a real InactiveTime change must still be published"
        );
    }
}
