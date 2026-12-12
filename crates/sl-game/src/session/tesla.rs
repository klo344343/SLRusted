//! Session bridge for Tesla gate hazards and their client RPCs.

use mirror_proto::{NetworkReader, RemoteCall, function_hash};
use rand::Rng;
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, server::RELIABLE};
use sl_proto::ObjectTemplate;

use super::{Log, Session};
use crate::damage::{CassieDeathOverride, DamageHandler, cassie_death, translation};
use crate::players::Players;
use crate::roles::role;
use crate::subtitles::ty;

/// `TeslaHitMsg` (15.0): a `NetworkBehaviour` reference (`u32 netId`, then
/// `u8 componentIndex` when non-null) followed by the `TriggerReason` byte.
/// A null reference writes only the zero net id plus the reason byte.
fn decode_hit(payload: &[u8]) -> Option<Option<(u32, u8)>> {
    let mut reader = NetworkReader::new(payload);
    let gate = reader.read_u32().ok()?;
    if gate == 0 {
        reader.read_u8().ok()?;
        return reader.remaining().eq(&0).then_some(None);
    }
    let component = reader.read_u8().ok()?;
    reader.read_u8().ok()?;
    reader.remaining().eq(&0).then_some(Some((gate, component)))
}

fn tesla_hit_handler() -> DamageHandler {
    DamageHandler::universal_with_cassie(
        rand::thread_rng().gen_range(200..300) as f32,
        translation::TESLA,
        CassieDeathOverride {
            announcement: cassie_death::TESLA_ANNOUNCEMENT,
            subtitle: ty::TERMINATED_BY_SECURITY_SYSTEM,
        },
    )
}

const RPC_DO_IDLE: &str = "System.Void TeslaGate::RpcDoIdle()";
const RPC_DONE_IDLING: &str = "System.Void TeslaGate::RpcDoneIdling()";
const RPC_PLAY_ANIMATION: &str = "System.Void TeslaGate::RpcPlayAnimation(TeslaGate/TriggerReason)";
const RPC_INSTANT_BURST: &str = "System.Void TeslaGate::RpcInstantBurst(TeslaGate/TriggerReason)";

// `TeslaGate.TriggerReason` (byte enum): None=0, PlayerTriggering=1, Scp079=2, Scp2176=3, Custom=4.
const REASON_PLAYER_TRIGGERING: u8 = 1;
const REASON_SCP079: u8 = 2;
const REASON_SCP2176: u8 = 3;

impl Session {
    pub fn add_tesla(
        &mut self,
        id: u32,
        template: &ObjectTemplate,
        position: [f32; 3],
        _rotation: [f32; 4],
    ) -> Result<(), String> {
        self.teslas.add_from_template(id, template, position)
    }

    /// Updates all gates in insertion order. Damage is not applied here: the original server
    /// waits for the client's `TeslaHitMsg` after its own lethal-box check.
    pub fn update_tesla(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        fixed_delta: f32,
    ) -> Vec<Log> {
        if self.teslas.gate_ids().next().is_none() {
            return Vec::new();
        }
        let mut active = Vec::with_capacity(self.order.len());
        for &conn in &self.order {
            let Some(state) = self.roles.get(&conn) else {
                continue;
            };
            active.push(crate::tesla::Player {
                connection: conn,
                role: state.role,
                position: state.position,
                alive: state.is_alive()
                    && (players.get(conn).is_some() || conn == sl_net::world::HOST_CONNECTION),
                scp106_submerged: false,
                scp079_camera_position: None,
                scp106_stalking: false,
            });
        }
        self.teslas.set_player_role_state(&mut active);
        let events = self.teslas.update(&active, fixed_delta);
        for id in self.teslas.gate_ids().collect::<Vec<_>>() {
            self.teslas.sync_inactive_time(id, &self.schema, world);
        }
        let logs = Vec::new();
        for event in events {
            match event {
                crate::tesla::Event::IdleStarted { gate } => {
                    self.tesla_rpc(gate, RPC_DO_IDLE, None, world, server, now)
                }
                crate::tesla::Event::IdleStopped { gate } => {
                    self.tesla_rpc(gate, RPC_DONE_IDLING, None, world, server, now)
                }
                crate::tesla::Event::Triggered { gate, .. } => {
                    // `TeslaGate.ServerSideWaitForAnimation`: only the animation starts here.
                    self.tesla_rpc(
                        gate,
                        RPC_PLAY_ANIMATION,
                        Some(REASON_PLAYER_TRIGGERING),
                        world,
                        server,
                        now,
                    );
                }
                crate::tesla::Event::InstantBurst { gate } => self.tesla_rpc(
                    gate,
                    RPC_INSTANT_BURST,
                    Some(REASON_PLAYER_TRIGGERING),
                    world,
                    server,
                    now,
                ),
                crate::tesla::Event::Shocked { gate, .. } => {
                    // `ServerSideWaitForAnimation` destroys tantrums after `windupTime`, before
                    // the cooldown. Lethal damage still waits for the client's hit message.
                    let pos = self
                        .teslas
                        .gate_positions()
                        .find(|(id, _)| *id == gate)
                        .map(|(_, p)| p);
                    if let Some(pos) = pos
                        && let Some(range) = self.teslas.idle_radius(gate)
                    {
                        for net_id in self.tantrums_in_tesla_range(pos, range) {
                            self.destroy_tantrum_by_id(net_id, players, world, server, now);
                        }
                    }
                }
                crate::tesla::Event::BurstComplete { .. } => {}
            }
        }
        logs
    }

    pub fn set_tesla_079_camera(&mut self, conn: ConnectionId, position: Option<[f32; 3]>) {
        self.teslas.special_role_state(conn, false, false, position);
    }

    pub fn set_tesla_106_state(&mut self, conn: ConnectionId, submerged: bool, stalking: bool) {
        self.teslas
            .special_role_state(conn, submerged, stalking, None);
    }

    /// Validated counterpart of `TeslaGateController.ServerReceiveMessage`. The payload is the
    /// native `TeslaHitMsg` (`WriteNetworkBehaviour`: net id + component index), not a bare id.
    pub fn on_tesla_hit_message(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let (gate, component) = match decode_hit(payload) {
            // A null `TeslaGate` reference is a valid message that the original logs and ignores.
            Some(None) => return true,
            Some(Some(hit)) => hit,
            None => return false,
        };
        let Some(state) = self.roles.get(&conn).copied() else {
            return false;
        };
        if !self
            .teslas
            .validate_hit_message(gate, component, state.position)
        {
            return false;
        }
        let handler = tesla_hit_handler();
        self.deal_damage(conn, handler, None, players, world, server, now);
        true
    }

    /// `Scp2176Projectile.ServerOverloadTesla`: the gate state plus the RPCs it implies.
    pub(crate) fn overload_tesla_2176(
        &mut self,
        gate: u32,
        lockdown_duration: f32,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let events = self
            .teslas
            .overload_2176(gate, lockdown_duration, &self.schema, world);
        for event in events {
            match event {
                crate::tesla::Event::InstantBurst { gate } => self.tesla_rpc(
                    gate,
                    RPC_INSTANT_BURST,
                    Some(REASON_SCP2176),
                    world,
                    server,
                    now,
                ),
                crate::tesla::Event::IdleStopped { gate } => {
                    self.tesla_rpc(gate, RPC_DONE_IDLING, None, world, server, now)
                }
                _ => {}
            }
        }
    }

    /// SCP-079's public interaction hook for forcing its gate burst.
    pub fn scp079_burst_tesla(
        &mut self,
        conn: ConnectionId,
        gate: u32,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        if self
            .roles
            .get(&conn)
            .is_none_or(|p| p.role != role::SCP_079)
        {
            return false;
        }
        if self.teslas.scp079_burst(gate).is_none() {
            return false;
        }
        self.tesla_rpc(
            gate,
            RPC_INSTANT_BURST,
            Some(REASON_SCP079),
            world,
            server,
            now,
        );
        true
    }

    fn tesla_rpc(
        &self,
        id: u32,
        signature: &str,
        reason: Option<u8>,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some((component, _)) = self.teslas.network_indices(id) else {
            return;
        };
        world.send_rpc(
            server,
            RemoteCall {
                net_id: id,
                component_index: component,
                function_hash: function_hash(signature),
                payload: reason.into_iter().collect(),
            },
            true,
            RELIABLE,
            now,
        );
    }
}

#[cfg(test)]
mod hit_decode_tests {
    use super::*;

    #[test]
    fn native_tesla_hit_payload_is_six_bytes_and_a_null_is_five() {
        // 15.0 frame: u32 netId, u8 componentIndex, u8 TriggerReason.
        assert_eq!(decode_hit(&[7, 0, 0, 0, 3, 1]), Some(Some((7, 3))));
        assert_eq!(decode_hit(&[0, 0, 0, 0, 1]), Some(None));
        // Missing reason byte (either branch) and trailing garbage are invalid.
        assert_eq!(decode_hit(&[7, 0, 0, 0, 3]), None);
        assert_eq!(decode_hit(&[0, 0, 0, 0]), None);
        assert_eq!(decode_hit(&[7, 0, 0, 0, 3, 1, 0]), None);
    }
}
