//! DoorCrusherExtension: an authored trigger box active during part of a closing animation.

use std::collections::BTreeSet;

use serde::Deserialize;
use sl_net::{ConnectionId, world::World};
use sl_physics::data::{ShapeData, box_overlaps_primitive};
use sl_physics::math::Affine;
use sl_proto::templates::BehaviourTemplate;

use super::{Doors, world_delta};
use crate::damage::KILL;
use crate::geometry::{Vec3, add, length, sqr_distance};
use crate::roles::{role, team, team_of};

#[derive(Deserialize)]
struct AuthoredCrusher {
    min: f32,
    max: f32,
    damage: f32,
    ignore_scps: bool,
    center: Vec3,
    size: Vec3,
}

pub(super) struct DoorCrusher {
    authored: AuthoredCrusher,
    center: Vec3,
    half: Vec3,
    rotation: [f32; 4],
    broad_radius: f32,
    touching: BTreeSet<(ConnectionId, u64)>,
}

pub(crate) struct PlayerCapsule {
    pub conn: ConnectionId,
    pub life: u64,
    pub role: i8,
    pub center: Vec3,
    pub radius: f32,
    pub height: f32,
}

impl DoorCrusher {
    fn damage(&self, role: i8) -> Option<f32> {
        if role == role::SCP_106 {
            return None;
        }
        if team_of(role) == team::SCPS {
            (!self.authored.ignore_scps).then_some(self.authored.damage)
        } else {
            Some(KILL)
        }
    }

    fn overlaps(&self, player: &PlayerCapsule) -> bool {
        if !player.center.iter().all(|v| v.is_finite())
            || !player.radius.is_finite()
            || player.radius <= 0.0
            || !player.height.is_finite()
            || player.height <= 0.0
        {
            return false;
        }
        let reach = self.broad_radius + (player.height * 0.5).max(player.radius);
        if sqr_distance(self.center, player.center) > reach * reach {
            return false;
        }
        box_overlaps_primitive(
            &ShapeData::Capsule {
                center: [0.0; 3],
                radius: player.radius,
                height: player.height,
                direction: 1,
            },
            &Affine::translation(player.center),
            self.center,
            self.half,
            self.rotation,
        )
    }
}

impl Doors {
    pub(super) fn register_crusher(
        &mut self,
        key: (u32, usize),
        behaviour: &BehaviourTemplate,
        position: Vec3,
        rotation: [f32; 4],
        scale: Vec3,
    ) {
        // Only the owning root identity publishes this component. Older exports have no metadata.
        if !behaviour.enabled || behaviour.path.contains('/') {
            return;
        }
        let Some(settings) = behaviour.settings.get("crusher") else {
            return;
        };
        let Ok(authored) = serde_json::from_value::<AuthoredCrusher>(settings.clone()) else {
            return;
        };
        if !(0.0 <= authored.min && authored.min < authored.max && authored.max <= 1.0)
            || !authored.damage.is_finite()
            || authored.damage < 0.0
            || !authored.center.iter().all(|v| v.is_finite())
            || !authored.size.iter().all(|v| v.is_finite() && *v > 0.0)
            || !scale.iter().all(|v| v.is_finite() && *v != 0.0)
        {
            return;
        }
        let center = add(position, world_delta(rotation, scale, authored.center));
        let half = std::array::from_fn(|i| (scale[i] * authored.size[i]).abs() * 0.5);
        let broad_radius = length(half);
        if !broad_radius.is_finite() || broad_radius == 0.0 || !center.iter().all(|v| v.is_finite())
        {
            return;
        }
        self.crushers.insert(
            key,
            DoorCrusher {
                authored,
                center,
                half,
                rotation,
                broad_radius,
                touching: BTreeSet::new(),
            },
        );
    }

    pub(crate) fn has_crushers(&self) -> bool {
        !self.crushers.is_empty()
    }

    pub(crate) fn crusher_entries(
        &mut self,
        world: &World,
        players: &[PlayerCapsule],
    ) -> Vec<(ConnectionId, f32)> {
        let mut entered = Vec::new();
        for (key, crusher) in &mut self.crushers {
            let door = &self.doors[key];
            let exact = door.exact_state(door.destroyed);
            if players.is_empty()
                || world.get(key.0).is_none()
                || door.target
                || door.is_being_pried
                || !(exact > crusher.authored.min && exact < crusher.authored.max)
            {
                crusher.touching.clear();
                continue;
            }
            let mut touching = BTreeSet::new();
            for player in players {
                if let Some(amount) = crusher.damage(player.role)
                    && crusher.overlaps(player)
                {
                    let handle = (player.conn, player.life);
                    if touching.insert(handle) && !crusher.touching.contains(&handle) {
                        entered.push((player.conn, amount));
                    }
                }
            }
            crusher.touching = touching;
        }
        entered
    }
}
