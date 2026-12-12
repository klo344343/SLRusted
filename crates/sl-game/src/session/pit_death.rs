use mirror_proto::{NetworkWriter, RemoteCall, function_hash};
use sl_net::server::RELIABLE;
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer};

use super::{Session, admin::admin_flag};
use crate::damage::{DamageHandler, KILL, translation};
use crate::effects::Effect;
use crate::players::Players;

/// `PitDeath.MinAliveDuration` uses the role's wall-clock age.
const MIN_ALIVE_DURATION: f64 = 1.0;
/// `PitDeath.FallbackMaxDelay` uses scaled simulation time.
const FALLBACK_MAX_DELAY: f64 = 1.2;

impl Session {
    /// `PitKiller.OnTriggerEnter` and `PitDeath.OnEffectUpdate` for the committed FPC capsule.
    /// Returns true if the landing is handled by PitDeath.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn update_pit_death(
        &mut self,
        conn: ConnectionId,
        contacts: Vec<usize>,
        active_time: f64,
        grounded: bool,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let new_contacts: Vec<_> = contacts
            .iter()
            .copied()
            .filter(|id| {
                !self
                    .pit_contacts
                    .get(&conn)
                    .is_some_and(|previous| previous.contains(id))
            })
            .collect();
        let entered = if contacts.is_empty() {
            self.pit_contacts.remove(&conn);
            false
        } else {
            let previous = self.pit_contacts.entry(conn).or_default();
            let entered = contacts.iter().any(|id| !previous.contains(id));
            *previous = contacts;
            entered
        };
        if active_time < MIN_ALIVE_DURATION
            || self.has_admin_flag(conn, admin_flag::NOCLIP)
            || self.has_admin_flag(conn, admin_flag::GOD_MODE)
        {
            if self.effects.intensity(conn, Effect::PitDeath) != 0 {
                self.effects.disable(conn, Effect::PitDeath, players, world);
            }
            return false;
        }
        let simulation_now = self.simulation_now;
        if entered && !self.effects.active(conn, Effect::PitDeath, simulation_now) {
            if let Some((net_id, component_index)) = self.physics.as_ref().and_then(|physics| {
                (0..physics.instances().len() + physics.dynamic_count())
                    .filter_map(|index| physics.instance(index))
                    .find(|instance| {
                        instance
                            .pit_killer
                            .is_some_and(|id| new_contacts.contains(&id))
                            && self.elevators.squish_component(instance.group).is_some()
                    })
                    .and_then(|instance| self.elevators.squish_component(instance.group))
            }) && let Some(role) = self.roles.get(&conn)
            {
                let mut payload = NetworkWriter::new();
                payload.write_vector3(role.position);
                world.send_rpc(server, RemoteCall {
                    net_id,
                    component_index,
                    function_hash: function_hash("System.Void Interactables.Interobjects.ElevatorSquish::PlaySquishSound(UnityEngine.Vector3)"),
                    payload: payload.into_bytes(),
                }, true, RELIABLE, now);
            }
            self.effects.enable_until_disabled(
                conn,
                Effect::PitDeath,
                simulation_now,
                players,
                world,
            );
        }
        let Some(elapsed) = self.effects.pit_death_elapsed(conn, simulation_now) else {
            return false;
        };
        if grounded || elapsed > FALLBACK_MAX_DELAY {
            self.deal_damage(
                conn,
                DamageHandler::universal(KILL, translation::CRUSHED),
                None,
                players,
                world,
                server,
                now,
            );
            return true;
        }
        false
    }
}
