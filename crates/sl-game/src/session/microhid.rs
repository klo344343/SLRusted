//! `Session` integration for `MicroHIDItem`: the per-tick cycle update, beam damage
//! (`PrimaryFireModeModule.ServerFire` / `ChargeFireModeModule.ServerFire`), forced door
//! opening and the overcharge explosion (`ChargeFireModeModule.ServerExplode`).

use mirror_proto::{NetworkWriter, pack};
use sl_net::server::RELIABLE;
use sl_net::world::HOST_CONNECTION;
use sl_net::{ConnectionId, MirrorServer, world::World};

use super::{Log, Session};
use crate::damage::{DamageHandler, Kind, micro_hid_firing_mode, write_hitmarker};
use crate::geometry::{add, normalize_quaternion, ray_capsule, scale, sub};
use crate::microhid::{self, HidEvent, OWNER_BACKTRACK, OWNER_FORECAST, VICTIM_BACKTRACK, mode};
use crate::players::Players;

/// `Hitmarker.SendHitmarkerDirectly`: both the player and destructible paths send the same
/// unconditional message to the shooter.
fn send_hitmarker(server: &mut MirrorServer, owner: ConnectionId, id: u16, now: f64) {
    let mut w = NetworkWriter::new();
    write_hitmarker(&mut w, 1.0);
    server.send_packed(owner, &pack(id, w.as_bytes()), RELIABLE, now);
}

impl Session {
    pub(crate) fn update_microhid(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        dt: f32,
    ) -> Vec<Log> {
        let mut logs = Vec::new();
        let instances = {
            let Some(inv) = &mut self.inventories else {
                return logs;
            };
            let serials: Vec<u16> = inv.microhids.instances.keys().copied().collect();
            let mut instances = Vec::new();
            for serial in serials {
                // `BacktrackerModule.BacktrackAll` restores the claimed poses around the beam
                // and every death that happens in that callback.
                let backtrack = inv.microhids.get(serial).and_then(|inst| {
                    inst.fresh_backtrack(now)
                        .filter(|bt| self.waypoints.has(bt.owner_position.waypoint))
                        .cloned()
                });
                let (effects, hid_events) = inv.microhids.update(serial, dt, now);
                // The owner is whoever holds the serial (the beam needs their camera).
                let owner = inv.owner_of(serial).unwrap_or(HOST_CONNECTION);
                inv.push_effects(owner, serial, crate::inventory::item::MICRO_HID, effects);
                instances.push((owner, backtrack, hid_events));
            }
            instances
        };
        let mut events = Vec::new();
        for (owner, backtrack, hid_events) in instances {
            let restored: Vec<(ConnectionId, [f32; 3])> = backtrack
                .as_ref()
                .map(|bt| {
                    bt.targets
                        .iter()
                        .filter_map(|(id, rel)| {
                            let conn = self.order.iter().copied().find(|&conn| {
                                conn != HOST_CONNECTION
                                    && players.get(conn).is_some_and(|p| p.player_id == *id)
                            })?;
                            let claimed = self.waypoints.world(rel);
                            let position = self
                                .recent_bounds(
                                    conn,
                                    self.roles.get(&conn)?.position,
                                    VICTIM_BACKTRACK,
                                    now,
                                )
                                .closest_point(claimed);
                            Some((conn, position))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let originals: Vec<(ConnectionId, [f32; 3])> = restored
                .iter()
                .filter_map(|(conn, position)| {
                    let r = self.roles.get_mut(conn)?;
                    let original = r.position;
                    r.position = *position;
                    Some((*conn, original))
                })
                .collect();
            let camera = backtrack.as_ref().and_then(|bt| {
                let state = self.roles.get(&owner)?;
                let claimed = self.waypoints.world(&bt.owner_position);
                let mut bounds = self.recent_bounds(owner, state.position, OWNER_BACKTRACK, now);
                let velocity = self.velocity(owner);
                bounds.encapsulate(add(state.position, scale(velocity, OWNER_FORECAST)));
                let position = bounds.closest_point(claimed);
                let rotation = normalize_quaternion(bt.owner_rotation);
                Some(crate::geometry::Camera {
                    position: add(position, [0.0, self.camera_height(owner, state.role), 0.0]),
                    yaw: crate::geometry::yaw_of(rotation),
                    pitch: crate::geometry::pitch_of(rotation),
                })
            });
            for event in hid_events {
                events.push((owner, event, camera, originals.clone()));
            }
        }
        for (owner, event, camera, originals) in events {
            match event {
                HidEvent::Fire {
                    serial,
                    mode: firing_mode,
                    damage,
                } => {
                    logs.extend(self.microhid_beam(
                        owner,
                        serial,
                        firing_mode,
                        damage,
                        players,
                        world,
                        server,
                        now,
                        camera,
                    ));
                }
                HidEvent::Explode { serial } => {
                    logs.extend(self.microhid_explode(owner, serial, players, world, server, now));
                }
                HidEvent::WindDown { serial, readiness } => {
                    // `HidStoppedReward.OnPhaseChanged`: only the hub whose current item is the
                    // Micro-HID counts (`InventoryExtensions.TryGetHubHoldingSerial`).
                    let holder = self.inventories.as_ref().and_then(|inv| {
                        self.order.iter().copied().find(|&conn| {
                            inv.current(conn).is_some_and(|(s, kind)| {
                                s == serial && kind == crate::inventory::item::MICRO_HID
                            })
                        })
                    });
                    if let Some(holder) = holder {
                        // `CycleController.OnPhaseChanged` checks `_microDamageCooldown`.
                        self.scp079_hid_stopped(holder, readiness, now, true);
                    }
                }
            }
            // `BacktrackAll` restores every temporarily moved hub after the callback.
            for (conn, position) in originals {
                if let Some(r) = self.roles.get_mut(&conn) {
                    r.position = position;
                }
            }
        }
        logs
    }

    /// `PrimaryFireModeModule.ServerFire` / `ChargeFireModeModule.ServerFire`: a sphere cast
    /// along the owner's camera; the nearest player takes the frame damage, doors in the
    /// charge beam force open. `BrokenFireModeModule` is a 30° cone instead.
    #[allow(clippy::too_many_arguments)]
    fn microhid_beam(
        &mut self,
        owner: ConnectionId,
        _serial: u16,
        firing_mode: u8,
        damage: f32,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        camera: Option<crate::geometry::Camera>,
    ) -> Vec<Log> {
        let mut logs = Vec::new();
        let Some(state) = self.roles.get(&owner).copied().filter(|r| r.is_alive()) else {
            return logs;
        };
        let Some(attacker) = self.attacker(owner, players) else {
            return logs;
        };
        let params = microhid::mode_params(firing_mode);
        let cam = camera.unwrap_or_else(|| self.camera(owner, &state));
        let forward = cam.forward();
        // `MicroHidDamageHandler(FiringModeControllerModule, damage)` does not set
        // `Disintegrate`; only the overcharge constructor with a `MicroHIDItem` does.
        let handler_kind = Kind::MicroHid {
            firing_mode,
            disintegrate: false,
        };
        if firing_mode == mode::BROKEN_FIRE {
            // `BrokenFireModeModule.ServerFire`: OverlapSphere at 4 m, a 30° half-angle cone.
            let candidates: Vec<ConnectionId> = self
                .order
                .iter()
                .copied()
                .filter(|&conn| {
                    conn != HOST_CONNECTION
                        && conn != owner
                        && self.roles.get(&conn).is_some_and(|r| {
                            r.is_alive()
                                && microhid::in_broken_cone(sub(r.position, cam.position), forward)
                        })
                })
                .collect();
            for conn in candidates {
                let handler = DamageHandler {
                    attacker: Some(attacker.clone()),
                    damage,
                    kind: handler_kind.clone(),
                };
                let (outcome, applied) =
                    self.deal_damage(conn, handler, Some(owner), players, world, server, now);
                if outcome != crate::damage::Outcome::Nothing {
                    logs.push(format!(
                        "connection {owner} fried connection {conn} with the Micro-HID ({applied:.1} damage)"
                    ));
                }
            }
            return logs;
        }
        // `HitregUtils.Raycast`: `DetectionMask` is Hitbox, Glass and Door. Windows are the
        // `IDestructible` on that mask; doors are handled separately by
        // `HandlePotentialDoor`, and hitboxes by the player loop below.
        let destructibles: Vec<u32> = if let Some(p) = &self.physics {
            let detection = p.layers().mask(&["Glass"]);
            let attack = p.layers().mask(&["Default", "Door", "Glass"]);
            p.sphere_cast_all(
                cam.position,
                params.thickness,
                forward,
                params.firing_range,
                detection,
            )
            .into_iter()
            .filter_map(|h| {
                if h.group == 0 || !self.windows.handles(h.group) {
                    return None;
                }
                let center = self.windows.windows.get(&h.group)?.position;
                let delta = sub(center, cam.position);
                let distance = crate::geometry::length(delta);
                let blocked = distance > f32::EPSILON
                    && p.raycast(
                        cam.position,
                        crate::geometry::normalized(delta),
                        distance,
                        attack,
                    )
                    .is_some_and(|blocker| blocker.group != h.group);
                (!blocked).then_some(h.group)
            })
            .collect()
        } else {
            Vec::new()
        };
        for net_id in destructibles {
            // `ServerDealDamage` uses the same frame damage for every detected destructible and
            // sends a direct hitmarker for every non-`HitboxIdentity` that accepts the damage.
            if self.windows.apply_damage_by(
                net_id,
                damage,
                false,
                Some(owner),
                &self.schema,
                world,
                self.physics.as_mut(),
            ) {
                send_hitmarker(server, owner, self.network.hitmarker_id, now);
            }
        }
        // The beam: a sphere cast along the camera; the nearest player hit takes the damage.
        let walls = self
            .physics
            .as_ref()
            .map(|p| p.layers().mask(&["Default", "Glass", "CCTV", "Door"]));
        let wall = match (&self.physics, walls) {
            (Some(p), Some(mask)) => p
                .sphere_cast(
                    cam.position,
                    params.thickness,
                    forward,
                    params.firing_range,
                    mask,
                )
                .map_or(params.firing_range, |h| h.distance),
            _ => params.firing_range,
        };
        let mut hits: Vec<(f32, ConnectionId)> = Vec::new();
        for &conn in &self.order {
            if conn == HOST_CONNECTION || conn == owner {
                continue;
            }
            let Some(r) = self.roles.get(&conn).filter(|r| r.is_alive()) else {
                continue;
            };
            let stats = self.spawnpoints.stats(r.role as i32);
            let (radius, height) = stats.map_or((0.36, 1.8), |s| (s.radius, s.height));
            if let Some(d) = ray_capsule(
                cam.position,
                forward,
                wall,
                r.position,
                height / 2.0,
                radius + params.thickness,
            ) {
                hits.push((d, conn));
            }
        }
        // `PrimaryFireModeModule.ServerFire` damages only the nearest hit; the charge beam
        // calls `ServerDealDamage` on every detected destructible.
        if firing_mode != mode::CHARGE_FIRE {
            hits.sort_by(|a, b| a.0.total_cmp(&b.0));
            hits.truncate(1);
        }
        for (_, victim) in hits {
            let handler = DamageHandler {
                attacker: Some(attacker.clone()),
                damage,
                kind: handler_kind.clone(),
            };
            let (outcome, applied) =
                self.deal_damage(victim, handler, Some(owner), players, world, server, now);
            if outcome != crate::damage::Outcome::Nothing {
                // `HitregUtils.ServerDealDamage`: `SendHitmarkerConditionally(1f, ...)` for a
                // `HitboxIdentity` (the player hit here).
                send_hitmarker(server, owner, self.network.hitmarker_id, now);
                logs.push(format!(
                    "connection {owner} fried connection {victim} with the Micro-HID ({applied:.1} damage)"
                ));
            }
        }
        // `ChargeFireModeModule.HandlePotentialDoor`: force breakable doors open.
        if firing_mode == mode::CHARGE_FIRE
            && let Some(p) = &self.physics
        {
            let mask = p.layers().mask(&["Door"]);
            let hits = p.sphere_cast_all(
                cam.position,
                params.thickness,
                forward,
                params.firing_range,
                mask,
            );
            for h in hits {
                if h.group != 0 && self.door_targets.contains_key(&h.group) {
                    self.pending_door_ops
                        .push(crate::doors::DoorOp::ForceOpenBreakable { net_id: h.group });
                }
            }
        }
        logs
    }

    /// `ChargeFireModeModule.ServerExplode`: 350 door damage in 10 m with line of sight,
    /// the room lights flicker for 1 s and the owner takes 125 disintegrating damage.
    #[allow(clippy::too_many_arguments)]
    /// `MicroHidDamageHandler(float, MicroHIDItem)`: the overcharge constructor sets
    /// `Disintegrate = true` but never assigns `FiringMode`, so the serialized byte stays
    /// `PrimaryFire (0)` even though the explosion belongs to the charge mode.
    fn overcharge_damage_kind() -> Kind {
        Kind::MicroHid {
            firing_mode: micro_hid_firing_mode::PRIMARY_FIRE,
            disintegrate: true,
        }
    }

    fn microhid_explode(
        &mut self,
        owner: ConnectionId,
        serial: u16,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        let mut logs = Vec::new();
        let Some(state) = self.roles.get(&owner).copied().filter(|r| r.is_alive()) else {
            return logs;
        };
        let center = state.position;
        // `CheckIntercolLineOfSight`: doors in range take 350 grenade-type damage only
        // when the line to them is clear (or the first thing hit is the door itself).
        let attack_mask = self
            .physics
            .as_ref()
            .map(|p| p.layers().mask(&["Default", "Glass", "CCTV", "Door"]));
        let doors: Vec<u32> = self
            .door_targets
            .iter()
            .filter(|(id, pos)| {
                if crate::geometry::sqr_distance(**pos, center)
                    > microhid::EXPLOSION_RADIUS * microhid::EXPLOSION_RADIUS
                {
                    return false;
                }
                match (&self.physics, attack_mask) {
                    (Some(p), Some(mask)) => p
                        .raycast(
                            center,
                            crate::geometry::normalized(crate::geometry::sub(**pos, center)),
                            crate::geometry::length(crate::geometry::sub(**pos, center)),
                            mask,
                        )
                        .is_none_or(|h| h.group == **id),
                    _ => true,
                }
            })
            .map(|(id, _)| *id)
            .collect();
        for net_id in doors {
            self.pending_door_ops
                .push(crate::doors::DoorOp::DamageByNetId {
                    net_id,
                    damage: microhid::EXPLOSION_DOOR_DAMAGE,
                    damage_type: crate::doors::damage_type::GRENADE,
                });
        }
        // The room lights flicker.
        if let Some(room) = self.current_room(owner) {
            self.facility.flicker_room_lights(
                &self.schema,
                world,
                room,
                microhid::EXPLOSION_BLACKOUT,
                microhid::EXPLOSION_BLACKOUT,
            );
        }
        // The owner takes 125 disintegrating damage.
        if let Some(attacker) = self.attacker(owner, players) {
            let handler = DamageHandler {
                attacker: Some(attacker),
                damage: microhid::MicroHids::explosion_player_damage(),
                kind: Self::overcharge_damage_kind(),
            };
            let (outcome, _) =
                self.deal_damage(owner, handler, Some(owner), players, world, server, now);
            if outcome != crate::damage::Outcome::Nothing {
                logs.push(format!(
                    "connection {owner} overcharged the Micro-HID (serial {serial})"
                ));
            }
        }
        logs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `MicroHidDamageHandler.WriteAdditionalData` writes `FiringMode` before `Disintegrate`.
    #[test]
    fn overcharge_handler_keeps_the_primary_firing_mode_byte() {
        assert_eq!(
            Session::overcharge_damage_kind(),
            Kind::MicroHid {
                firing_mode: micro_hid_firing_mode::PRIMARY_FIRE,
                disintegrate: true,
            }
        );
    }
}
