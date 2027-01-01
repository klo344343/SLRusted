use sl_net::{MirrorServer, world::World};

use super::Session;
use crate::damage::{DamageHandler, translation};
use crate::doors::{Doors, crusher::PlayerCapsule};
use crate::players::Players;

impl Session {
    /// Apply DoorCrusherExtension's trigger-enter damage to the committed FPC capsule.
    pub fn update_door_crushers(
        &mut self,
        doors: &mut Doors,
        enabled: bool,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if !doors.has_crushers() {
            return;
        }
        let capsules = if enabled {
            self.order
                .iter()
                .filter_map(|&conn| {
                    let role = self.roles.get(&conn).filter(|role| role.is_alive())?;
                    let (center, radius, height) = self.player_hazard_capsule(conn, role)?;
                    Some(PlayerCapsule {
                        conn,
                        life: self.plugin_player_incarnation(conn),
                        role: role.role,
                        center,
                        radius,
                        height,
                    })
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        for (conn, amount) in doors.crusher_entries(world, &capsules) {
            self.deal_damage(
                conn,
                DamageHandler::universal(amount, translation::CRUSHED),
                None,
                players,
                world,
                server,
                now,
            );
        }
    }
}
