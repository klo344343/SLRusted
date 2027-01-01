//! `AlphaWarheadController`: extracted countdown scenarios, cancellation and map events.

use std::collections::HashMap;

use mirror_proto::{RemoteCall, function_hash};
use serde::Deserialize;
use serde_json::json;
use sl_net::{MirrorServer, server::RELIABLE, world::World};
use sl_proto::{ObjectTemplate, Schema};

use crate::decontamination::subtitle;
use crate::objects::set_sync_var;

pub const COMPONENT: &str = "AlphaWarheadController";
pub const INTERNAL_PANEL: &str = "AlphaWarheadNukesitePanel";
pub const ACTIVATION_PANEL: &str = "AlphaWarheadActivationPanel";
/// `WarheadScenarioType`, checked against schema.json.
const START: u8 = 0;
const RESUME: u8 = 1;
/// `WarheadScenarioType.DeadmanSwitch`, from schema.json.
const DEADMAN_SWITCH: u8 = 2;
/// `SubtitleType`.
const ENGAGED: u8 = 24;
const CANCELLED: u8 = 25;
const RESUMED: u8 = 26;
/// `DeadMansSwitchAnnouncer.Subtitle`: `SubtitleType.DeadMansSwitch` in schema.json.
pub const DEADMAN_ANNOUNCEMENT: u8 = 31;
const INEVITABLE_TIME: f64 = 10.0;

#[derive(Clone, Debug)]
pub struct Config {
    pub start_duration: i32,
    pub cooldown: f64,
    pub open_doors: bool,
    pub lock_gates: bool,
    pub isolate_checkpoints: bool,
    pub auto_start: f64,
    pub auto_lock: bool,
}

impl Default for Config {
    fn default() -> Self {
        // AlphaWarheadController.Start and DoorEventOpenerExtension.Trigger config defaults.
        Self {
            start_duration: 90,
            cooldown: 40.0,
            open_doors: true,
            lock_gates: true,
            isolate_checkpoints: false,
            auto_start: 0.0,
            auto_lock: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
struct Scenario {
    time: i32,
    additional: f64,
}

#[derive(Clone, Copy, Debug, Deserialize)]
struct DeadmanScenario {
    time: i32,
    additional: f64,
}

impl DeadmanScenario {
    fn scenario(self) -> Scenario {
        Scenario {
            time: self.time,
            additional: self.additional,
        }
    }
}

impl Scenario {
    fn total(self) -> f64 {
        f64::from(self.time) + self.additional
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    OpenDoors,
    ReleaseDoors,
    CloseBlastDoors,
    Detonate,
    Subtitle(Vec<u8>),
}

/// `AlphaWarheadNukesitePanel.PanelColliderId`.
const CANCEL_BUTTON: u8 = 1;
const LEVER: u8 = 2;
/// `AlphaWarheadNukesitePanel.EnableAnimatorCooldown`.
const LEVER_ENABLE_ANIMATION: f32 = 0.35;
/// Serialized `_leverCooldown` is 1 s on all three inspected 15.0 PB2 panels.
const DEFAULT_LEVER_COOLDOWN: f32 = 1.0;

struct Panel {
    template: ObjectTemplate,
    script: &'static str,
    colliders: Vec<(u8, [f32; 3])>,
    enabled: bool,
    unlocked: bool,
    scanner: u8,
    activator: u8,
    denied_cooldown: f64,
    denied_at: f64,
    lever_cooldown: f32,
    last_lever_switch: f64,
}

#[derive(Default)]
pub struct Panels {
    entries: HashMap<u32, Panel>,
    blast_doors: Vec<(u32, ObjectTemplate)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelAction {
    None,
    Start,
    Cancel,
    LeverToggled { panel: u32, enabled: bool },
    Unlocked { panel: u32 },
}

impl Panels {
    /// The network identity's own interactable colliders, including the exterior reader.
    pub fn add(
        &mut self,
        id: u32,
        template: &ObjectTemplate,
        position: [f32; 3],
        rotation: [f32; 4],
        now: f64,
    ) -> bool {
        if template.behaviour_index("BlastDoor").is_some() {
            self.blast_doors.push((id, template.clone()));
        }
        let Some((script, component)) = [INTERNAL_PANEL, ACTIVATION_PANEL]
            .into_iter()
            .find_map(|s| template.behaviour_index(s).map(|i| (s, i)))
        else {
            return false;
        };
        let b = &template.behaviours[component];
        let read_bool = |name: &str| {
            b.sync_var_index(name)
                .is_some_and(|i| b.state.sync_vars.get(i).first() == Some(&1))
        };
        let (scanner, activator, denied_cooldown) = if script == ACTIVATION_PANEL {
            let Some(scanner) = b
                .settings
                .get("_keycardColliderId")
                .and_then(|v| v.as_u64())
                .and_then(|v| u8::try_from(v).ok())
            else {
                return false;
            };
            let Some(activator) = b
                .settings
                .get("_activatorColliderId")
                .and_then(|v| v.as_u64())
                .and_then(|v| u8::try_from(v).ok())
            else {
                return false;
            };
            let Some(cooldown) = b
                .settings
                .get("_deniedCooldownDuration")
                .and_then(|v| v.as_f64())
                .filter(|v| v.is_finite() && *v >= 0.0)
            else {
                return false;
            };
            (scanner, activator, cooldown)
        } else {
            (0, 0, 0.0)
        };
        let colliders = template
            .colliders
            .iter()
            .filter(|c| c.target.as_ref().is_some_and(|t| t.script == script))
            .map(|c| {
                (
                    c.collider_id,
                    crate::geometry::add(position, crate::geometry::rotate(rotation, c.point)),
                )
            })
            .collect();
        self.entries.insert(
            id,
            Panel {
                template: template.clone(),
                script,
                colliders,
                enabled: read_bool("enabled"),
                unlocked: read_bool("_unlocked"),
                scanner,
                activator,
                denied_cooldown,
                denied_at: now,
                lever_cooldown: b
                    .settings
                    .get("_leverCooldown")
                    .and_then(|value| value.as_f64())
                    .map(|seconds| seconds as f32)
                    .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
                    .unwrap_or(DEFAULT_LEVER_COOLDOWN),
                last_lever_switch: 0.0,
            },
        );
        true
    }

    pub fn handles(&self, net_id: u32) -> bool {
        self.entries.contains_key(&net_id)
    }

    /// `AlphaWarheadOutsitePanel.nukeside.enabled`: the lever in the warhead room.
    pub fn nukesite_enabled(&self) -> bool {
        self.entries
            .values()
            .any(|p| p.script == INTERNAL_PANEL && p.enabled)
    }

    /// Whether any internal (warhead-room) panel is registered.
    pub fn has_internal_panel(&self) -> bool {
        self.entries.values().any(|p| p.script == INTERNAL_PANEL)
    }

    /// `nukeside.Networkenabled = value` (the `warhead enable/disable` commands).
    pub fn set_nukesite_enabled(&mut self, schema: &Schema, world: &mut World, value: bool) {
        for (id, panel) in self
            .entries
            .iter_mut()
            .filter(|(_, p)| p.script == INTERNAL_PANEL)
        {
            panel.enabled = value;
            panel.set(schema, world, *id, "enabled", value);
        }
    }

    pub fn close_blast_doors(&self, schema: &Schema, world: &mut World) {
        for (id, template) in &self.blast_doors {
            if let Some(o) = world.get_mut(*id) {
                let _ = set_sync_var(schema, template, o, "BlastDoor", "_isOpen", json!(false));
            }
        }
    }

    /// `AlphaWarheadActivationPanel.ServerInteractKeycard` and its permission callback.
    #[allow(clippy::too_many_arguments)]
    pub fn interact_with_feedback(
        &mut self,
        id: u32,
        collider_id: u8,
        player: crate::doors::Interactor,
        schema: &Schema,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> (PanelAction, Option<crate::doors::PermissionFeedback>) {
        let before = self.entries.get(&id).and_then(|panel| {
            let near = panel.colliders.iter().any(|(collider, point)| {
                *collider == collider_id
                    && crate::geometry::sqr_distance(*point, player.position)
                        <= crate::doors::MAX_DISTANCE.powi(2)
            });
            (panel.script == ACTIVATION_PANEL
                && collider_id == panel.scanner
                && !panel.unlocked
                && player.alive
                && near
                && !player.bypass)
                .then_some(panel.denied_at)
        });
        let action = self.interact(id, collider_id, player, schema, world, server, now);
        let feedback = before.and_then(|denied_at| {
            let panel = self.entries.get(&id)?;
            let success = if panel.unlocked {
                true
            } else if panel.denied_at != denied_at {
                false
            } else {
                return None;
            };
            Some(crate::doors::PermissionFeedback {
                required: crate::doors::permission::ALPHA_WARHEAD,
                success,
                requester: None,
            })
        });
        (action, feedback)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn interact(
        &mut self,
        id: u32,
        collider_id: u8,
        player: crate::doors::Interactor,
        schema: &Schema,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> PanelAction {
        let armed = self
            .entries
            .values()
            .any(|p| p.script == INTERNAL_PANEL && p.enabled);
        let Some(panel) = self.entries.get_mut(&id) else {
            return PanelAction::None;
        };
        let near = panel.colliders.iter().any(|(c, p)| {
            *c == collider_id
                && crate::geometry::sqr_distance(*p, player.position)
                    <= crate::doors::MAX_DISTANCE.powi(2)
        });
        if !player.alive || !near {
            return PanelAction::None;
        }
        if panel.script == INTERNAL_PANEL {
            if collider_id == CANCEL_BUTTON {
                return PanelAction::Cancel;
            }
            if collider_id == LEVER {
                let enabling = !panel.enabled;
                let seconds = panel.lever_cooldown
                    + if enabling {
                        LEVER_ENABLE_ANIMATION
                    } else {
                        0.0
                    };
                if now < panel.last_lever_switch + f64::from(seconds) {
                    return PanelAction::None;
                }
                panel.last_lever_switch = now;
                panel.enabled = enabling;
                panel.set(schema, world, id, "enabled", panel.enabled);
                return PanelAction::LeverToggled {
                    panel: id,
                    enabled: panel.enabled,
                };
            }
        } else if collider_id == panel.activator {
            if armed && panel.unlocked {
                return PanelAction::Start;
            }
        } else if collider_id == panel.scanner && !panel.unlocked {
            if player.permissions & crate::doors::permission::ALPHA_WARHEAD != 0 {
                panel.unlocked = true;
                panel.set(schema, world, id, "_unlocked", true);
                panel.rpc(
                    world,
                    server,
                    id,
                    "System.Void AlphaWarheadActivationPanel::RpcGranted()",
                    Vec::new(),
                    now,
                );
                return PanelAction::Unlocked { panel: id };
            } else if now - panel.denied_at > panel.denied_cooldown {
                panel.denied_at = now;
                panel.rpc(world, server, id, "System.Void AlphaWarheadActivationPanel::RpcDenied(Interactables.Interobjects.DoorUtils.DoorPermissionFlags)", player.permissions.to_le_bytes().to_vec(), now);
            }
        }
        PanelAction::None
    }
}

impl Panel {
    fn set(&self, schema: &Schema, world: &mut World, id: u32, name: &str, value: bool) {
        if let Some(o) = world.get_mut(id) {
            let _ = set_sync_var(schema, &self.template, o, self.script, name, json!(value));
        }
    }

    fn rpc(
        &self,
        world: &World,
        server: &mut MirrorServer,
        id: u32,
        signature: &str,
        payload: Vec<u8>,
        now: f64,
    ) {
        if let Some(i) = self.template.behaviour_index(self.script) {
            world.send_rpc(
                server,
                RemoteCall {
                    net_id: id,
                    component_index: i as u8,
                    function_hash: function_hash(signature),
                    payload,
                },
                true,
                RELIABLE,
                now,
            );
        }
    }
}

pub struct Warhead {
    pub config: Config,
    net_id: u32,
    template: ObjectTemplate,
    starts: Vec<Scenario>,
    resumes: Vec<Scenario>,
    deadman: Option<Scenario>,
    scenario_id: u8,
    scenario_type: u8,
    started: f64,
    cooldown_end: f64,
    doors_opened: bool,
    blast_doors_shut: bool,
    detonated: bool,
    pub locked: bool,
    automatic_available: bool,
    kills: i32,
    events: Vec<Event>,
}

impl Warhead {
    /// `AlphaWarheadController.Start`: select the configured scenario from the prefab.
    pub fn new(net_id: u32, template: &ObjectTemplate, config: Config) -> Option<Self> {
        let b = template
            .behaviours
            .get(template.behaviour_index(COMPONENT)?)?;
        let read = |key: &str| -> Option<Vec<Scenario>> {
            let scenarios: Vec<Scenario> =
                serde_json::from_value(b.settings.get(key)?.clone()).ok()?;
            (!scenarios.is_empty()
                && scenarios.len() <= usize::from(u8::MAX) + 1
                && scenarios
                    .iter()
                    .all(|s| s.time > 0 && s.additional.is_finite() && s.additional >= 0.0))
            .then_some(scenarios)
        };
        let starts = read("StartScenarios")?;
        let resumes = read("ResumeScenarios")?;
        let deadman = b
            .settings
            .get("DeadmanSwitchScenario")
            .and_then(|v| serde_json::from_value::<DeadmanScenario>(v.clone()).ok())
            .filter(|s| s.time > 0 && s.additional.is_finite() && s.additional >= 0.0)
            .map(DeadmanScenario::scenario);
        let default_id = usize::try_from(b.settings.get("DefaultScenarioId")?.as_u64()?).ok()?;
        // AlphaWarheadController.Start scans the serialized array in order and selects
        // the first duration no greater than the absolute configured duration.
        let duration = config.start_duration.unsigned_abs();
        let id = starts
            .iter()
            .position(|s| s.time as u32 <= duration)
            .unwrap_or(default_id);
        if id >= starts.len() {
            return None;
        }
        Some(Self {
            automatic_available: config.auto_start > 0.0,
            config,
            net_id,
            template: template.clone(),
            starts,
            resumes,
            deadman,
            scenario_id: id as u8,
            scenario_type: START,
            started: 0.0,
            cooldown_end: 0.0,
            doors_opened: false,
            blast_doors_shut: false,
            detonated: false,
            locked: false,
            kills: 0,
            events: Vec::new(),
        })
    }

    fn scenario(&self) -> Scenario {
        match self.scenario_type {
            DEADMAN_SWITCH => self
                .deadman
                .unwrap_or(self.starts[usize::from(self.scenario_id)]),
            RESUME => self.resumes[usize::from(self.scenario_id)],
            _ => self.starts[usize::from(self.scenario_id)],
        }
    }

    pub fn in_progress(&self) -> bool {
        self.started != 0.0
    }

    pub fn remaining(&self, now: f64) -> f64 {
        (self.started + self.scenario().total() - now).max(0.0)
    }

    /// The SCP-953 reaction waits until the scenario's additional time has elapsed.
    pub(crate) fn at_voice_countdown(&self, now: f64) -> bool {
        self.in_progress() && !self.detonated && self.remaining(now) <= f64::from(self.scenario().time)
    }

    pub fn detonated(&self) -> bool {
        self.detonated
    }

    pub fn deadman_started(&self) -> bool {
        self.scenario_type == DEADMAN_SWITCH
    }

    pub fn deadman_available(&self) -> bool {
        self.deadman.is_some()
    }

    /// `AlphaWarheadController` config values re-read on `ConfigFile.ReloadGameConfigs`.
    /// The controller retains its current scenario until the next round;
    /// the automatic countdown re-arms when its time changes from disabled to enabled.
    pub fn reload_config(&mut self, config: Config) {
        let was_auto = self.config.auto_start;
        if was_auto <= 0.0 && config.auto_start > 0.0 && !self.detonated {
            self.automatic_available = true;
        }
        self.config = config;
    }

    pub fn kills(&self) -> Option<i32> {
        self.detonated.then_some(self.kills)
    }

    pub fn add_kill(&mut self) {
        self.kills += 1;
    }

    pub fn sync(&self, schema: &Schema, world: &mut World) {
        if let Some(object) = world.get_mut(self.net_id) {
            let _ = set_sync_var(
                schema,
                &self.template,
                object,
                COMPONENT,
                "Info",
                json!({
                    "StartTime": self.started, "ScenarioId": self.scenario_id,
                    "ScenarioType": self.scenario_type
                }),
            );
            let _ = set_sync_var(
                schema,
                &self.template,
                object,
                COMPONENT,
                "CooldownEndTime",
                json!(self.cooldown_end),
            );
        }
    }

    /// `StartDetonation`: a locked controller or its cooldown rejects the button.
    pub fn start(&mut self, schema: &Schema, world: &mut World, now: f64, automatic: bool) -> bool {
        self.start_with(schema, world, now, automatic, false)
    }

    /// `InstantPrepare`: no countdown and no cooldown.
    pub fn instant_prepare(&mut self, schema: &Schema, world: &mut World) {
        self.started = 0.0;
        self.cooldown_end = 0.0;
        self.sync(schema, world);
    }

    /// `CooldownEndTime > NetworkTime.time`: the warhead is restarting after a cancel.
    pub fn cooling_down(&self, now: f64) -> bool {
        self.cooldown_end > now
    }

    /// `ForceTime(remaining)`: `InstantPrepare`, a start without subtitles, then the start time
    /// moved so `remaining` seconds are left (also when the locked controller refused to
    /// start, as in C#).
    pub fn force_time(&mut self, schema: &Schema, world: &mut World, now: f64, remaining: f64) {
        self.started = 0.0;
        self.cooldown_end = 0.0;
        self.start_with(schema, world, now, false, true);
        self.started = now + remaining - self.scenario().total();
        self.sync(schema, world);
    }

    fn start_with(
        &mut self,
        schema: &Schema,
        world: &mut World,
        now: f64,
        automatic: bool,
        suppress_subtitles: bool,
    ) -> bool {
        if self.in_progress()
            || self.cooldown_end > now
            || self.locked
            || !now.is_finite()
            || now <= 0.0
        {
            return false;
        }
        self.started = now;
        self.detonated = false;
        self.doors_opened = false;
        if automatic {
            self.locked |= self.config.auto_lock;
            self.automatic_available = false;
        }
        self.sync(schema, world);
        if suppress_subtitles {
            return true;
        }
        let kind = match self.scenario_type {
            DEADMAN_SWITCH => DEADMAN_ANNOUNCEMENT,
            RESUME => RESUMED,
            _ => ENGAGED,
        };
        self.events.push(Event::Subtitle(subtitle(
            kind,
            Some(&self.scenario().time.to_string()),
        )));
        true
    }

    /// `DeadmanSwitch.StartWarhead`: select the extracted DMS duration, instant-prepare, start,
    /// and lock the controller. Missing local DMS scenario data fails closed.
    pub fn start_deadman(&mut self, schema: &Schema, world: &mut World, now: f64) -> bool {
        if self.deadman.is_none() {
            return false;
        }
        if self.scenario_type == DEADMAN_SWITCH {
            return true;
        }
        if !now.is_finite() || now <= 0.0 || self.detonated {
            return false;
        }
        self.started = 0.0;
        self.cooldown_end = 0.0;
        self.scenario_type = DEADMAN_SWITCH;
        self.scenario_id = 0;
        self.sync(schema, world);
        self.locked = false;
        if !self.start(schema, world, now, false) {
            return false;
        }
        self.locked = true;
        self.sync(schema, world);
        true
    }

    /// `CancelDetonation`: round the remaining time up to the closest resume scenario.
    pub fn cancel(&mut self, schema: &Schema, world: &mut World, now: f64) -> bool {
        if !self.in_progress() || self.remaining(now) <= INEVITABLE_TIME || self.locked {
            return false;
        }
        let remaining = self.remaining(now).min(f64::from(self.scenario().time)) as i32;
        let mut best = i32::MAX;
        for (id, scenario) in self.resumes.iter().enumerate() {
            let delta = scenario.time - remaining;
            if delta >= 0 && delta <= best {
                best = delta;
                self.scenario_id = id as u8;
            }
        }
        self.scenario_type = RESUME;
        self.started = 0.0;
        self.cooldown_end = now + self.config.cooldown;
        self.sync(schema, world);
        self.events.push(Event::ReleaseDoors);
        self.events.push(Event::Subtitle(subtitle(CANCELLED, None)));
        true
    }

    /// `ServerUpdateDetonationTime` and `ServerUpdateAutonuke`.
    pub fn update(
        &mut self,
        schema: &Schema,
        world: &mut World,
        now: f64,
        round_elapsed: Option<f64>,
    ) -> Vec<Event> {
        if self.in_progress() {
            let remaining = self.remaining(now);
            if !self.blast_doors_shut && remaining < 2.0 {
                self.blast_doors_shut = true;
                self.events.push(Event::CloseBlastDoors);
            }
            if self.config.open_doors
                && !self.doors_opened
                && remaining < f64::from(self.scenario().time)
            {
                self.doors_opened = true;
                self.events.push(Event::OpenDoors);
            }
            if !self.detonated && remaining <= 0.0 {
                self.detonated = true;
                self.events.push(Event::Detonate);
            }
        }
        if self.automatic_available
            && !self.detonated
            && !self.in_progress()
            && round_elapsed.is_some_and(|t| t >= self.config.auto_start)
        {
            self.start(schema, world, now, true);
        }
        std::mem::take(&mut self.events)
    }

    /// `AlphaWarheadController.RpcDetonate(achieve: true)` at detonation.
    pub fn detonate_rpc(&self, world: &World, server: &mut MirrorServer, now: f64) {
        let Some(index) = self.template.behaviour_index(COMPONENT) else {
            return;
        };
        world.send_rpc(
            server,
            RemoteCall {
                net_id: self.net_id,
                component_index: index as u8,
                function_hash: function_hash(
                    "System.Void AlphaWarheadController::RpcDetonate(System.Boolean)",
                ),
                payload: vec![1],
            },
            true,
            RELIABLE,
            now,
        );
    }
}

#[cfg(test)]
mod lever_tests {
    use super::*;
    use crate::doors::Interactor;

    #[test]
    fn nukesite_lever_uses_elapsed_time_and_distinct_enable_disable_thresholds() {
        let template = ObjectTemplate {
            scene_id: 0,
            asset_id: 7,
            server_only: false,
            object: "test panel".into(),
            local_scale: [1.0; 3],
            local_position: [0.0; 3],
            local_rotation: [0.0, 0.0, 0.0, 1.0],
            net_id_waypoint: false,
            colliders: Vec::new(),
            behaviours: Vec::new(),
        };
        let schema = serde_json::from_value::<Schema>(json!({
            "messages": [], "behaviours": [], "generated_writers": {}, "writers": {}
        }))
        .unwrap();
        let mut world = World::new();
        let mut server = MirrorServer::new(Default::default());
        let mut panels = Panels::default();
        panels.entries.insert(
            1,
            Panel {
                template,
                script: INTERNAL_PANEL,
                colliders: vec![(LEVER, [0.0; 3])],
                enabled: false,
                unlocked: false,
                scanner: 0,
                activator: 0,
                denied_cooldown: 0.0,
                denied_at: 0.0,
                lever_cooldown: 1.0,
                last_lever_switch: 0.0,
            },
        );
        let mut lever = |now| {
            panels.interact(
                1,
                LEVER,
                Interactor {
                    position: [0.0; 3],
                    alive: true,
                    permissions: 0,
                    bypass: false,
                },
                &schema,
                &mut world,
                &mut server,
                now,
            )
        };
        assert_eq!(lever(1.34), PanelAction::None);
        assert_eq!(
            lever(2.0),
            PanelAction::LeverToggled {
                panel: 1,
                enabled: true
            }
        );
        assert_eq!(lever(2.999), PanelAction::None);
        assert_eq!(
            lever(3.0),
            PanelAction::LeverToggled {
                panel: 1,
                enabled: false
            }
        );
        assert_eq!(lever(4.0), PanelAction::None);
        assert_eq!(lever(4.349), PanelAction::None);
        // No frame updates at all; the cutoff depends only on elapsed server time.
        assert_eq!(
            lever(3.0 + f64::from(1.35_f32)),
            PanelAction::LeverToggled {
                panel: 1,
                enabled: true
            }
        );
    }
}
