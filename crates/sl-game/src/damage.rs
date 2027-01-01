//! Damage and death (`PlayerStats.DealDamage`, `StandardDamageHandler.ApplyDamage`,
//! `KillPlayer`): the handlers of SCP attacks and firearms with their hitbox multipliers, friendly
//! fire and armor, what the victim's death screen says, the ragdoll left behind
//! (`RagdollManager.ServerSpawnRagdoll`) and the attacker's hitmarker.

use std::collections::HashMap;

use mirror_proto::NetworkWriter;
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer};
use sl_proto::{ObjectTemplate, Templates};

use crate::fpc::write_player_id;
use crate::geometry::{add, multiply, scale, sub, yaw_rotation};
use crate::objects::instantiate;
use crate::roles::{is_human, role};
use crate::spawnpoints::{HumanRoleData, RagdollPrefabData, base_role};
use crate::waypoints::{RelativePosition, Waypoints};

pub const HITMARKER: &str = "Hitmarker+HitmarkerMessage";
pub const DAMAGE_INDICATOR: &str =
    "InventorySystem.Items.Firearms.BasicMessages.DamageIndicatorMessage";

/// `DamageHandlers.DefinedConstructors` indices.
const RECONTAINMENT_DAMAGE_HANDLER: u8 = 0;
const FIREARM_DAMAGE_HANDLER: u8 = 1;
const WARHEAD_DAMAGE_HANDLER: u8 = 2;
const UNIVERSAL_DAMAGE_HANDLER: u8 = 3;
const SCP_DAMAGE_HANDLER: u8 = 4;
const SCP096_DAMAGE_HANDLER: u8 = 5;
const SCP049_DAMAGE_HANDLER: u8 = 6;
const MICRO_HID_DAMAGE_HANDLER: u8 = 7;
const EXPLOSION_DAMAGE_HANDLER: u8 = 9;
const SCP018_DAMAGE_HANDLER: u8 = 10;
const DISRUPTOR_DAMAGE_HANDLER: u8 = 11;
const JAILBIRD_DAMAGE_HANDLER: u8 = 12;
const SNOWBALL_DAMAGE_HANDLER: u8 = 17;
const SCP939_DAMAGE_HANDLER: u8 = 13;
const SCP3114_DAMAGE_HANDLER: u8 = 14;
const SCP1507_DAMAGE_HANDLER: u8 = 15;
const SCP956_DAMAGE_HANDLER: u8 = 16;
const CUSTOM_REASON_FIREARM_DAMAGE_HANDLER: u8 = 18;
const SCP1509_DAMAGE_HANDLER: u8 = 20;
/// `DamageHandlers.DefinedConstructors`: `GrayCandyDamageHandler` is index 21.
const GRAY_CANDY_DAMAGE_HANDLER: u8 = 21;
const MARSHMALLOW_DAMAGE_HANDLER: u8 = 22;
/// `DamageHandlers.DefinedConstructors`: `Scp953DamageHandler` is index 23.
const SCP953_DAMAGE_HANDLER: u8 = 23;
/// `SpectatorSpawnReason.KilledByPlayer`.
const KILLED_BY_PLAYER: u8 = 1;
/// `SpectatorSpawnReason.Other`.
const SPAWN_REASON_OTHER: u8 = 2;
/// `HitmarkerType.Regular`.
const HITMARKER_REGULAR: i32 = 1;
/// `StandardDamageHandler.KillValue`.
pub const KILL: f32 = -1.0;

/// `ExplosionType`.
pub mod explosion_type {
    pub const GRENADE: u8 = 0;
    pub const SCP018: u8 = 1;
    pub const PINK_CANDY: u8 = 2;
    pub const COLA: u8 = 3;
    pub const DISRUPTOR: u8 = 4;
    pub const JAILBIRD: u8 = 5;
    pub const CUSTOM: u8 = 6;
}

/// `DisruptorActionModule.FiringState`.
pub mod disruptor_firing_state {
    pub const NONE: u8 = 0;
    pub const FIRING_RAPID: u8 = 1;
    pub const FIRING_SINGLE: u8 = 2;
}

/// `Scp049DamageHandler.AttackType`.
pub mod scp049_attack {
    pub const INSTAKILL: u8 = 0;
    pub const CARDIAC_ARREST: u8 = 1;
    pub const SCP049_2: u8 = 2;
}

/// `Scp096DamageHandler.AttackType`.
pub mod scp096_attack {
    pub const GATE_KILL: u8 = 0;
    pub const SLAP_LEFT: u8 = 1;
    pub const SLAP_RIGHT: u8 = 2;
    pub const CHARGE: u8 = 3;
}

/// `Scp953DamageType` (`Scp953DamageHandler`).
pub mod scp953_damage {
    pub const NONE: u8 = 0;
    pub const SLASH: u8 = 1;
    pub const POUNCE: u8 = 2;
    pub const GRAPPLED: u8 = 3;
}

/// `Scp939DamageType`.
pub mod scp939_damage {
    pub const NONE: u8 = 0;
    pub const CLAW: u8 = 14;
    pub const LUNGE_TARGET: u8 = 15;
    pub const LUNGE_SECONDARY: u8 = 16;
}

/// `Scp3114DamageHandler.HandlerType`.
pub mod scp3114_handler {
    pub const SLAP: u8 = 0;
    pub const STRANGULATION: u8 = 1;
    pub const SKIN_STEAL: u8 = 2;
}

/// `MicroHidFiringMode`.
pub mod micro_hid_firing_mode {
    pub const PRIMARY_FIRE: u8 = 0;
    pub const CHARGE_FIRE: u8 = 1;
    pub const BROKEN_FIRE: u8 = 2;
}

/// `DeathTranslations` ids.
pub mod translation {
    pub const UNKNOWN: u8 = 3;
    pub const ASPHYXIATED: u8 = 4;
    pub const FALLDOWN: u8 = 6;
    pub const POCKET_DECAY: u8 = 7;
    pub const BLEEDING: u8 = 5;
    pub const DECONTAMINATION: u8 = 8;
    pub const POISONED: u8 = 9;
    pub const SCP207: u8 = 10;
    pub const SEVERED_HANDS: u8 = 11;
    pub const MICRO_HID: u8 = 12;
    pub const EXPLOSION: u8 = 14;
    pub const SCP173: u8 = 16;
    pub const SCP096: u8 = 15;
    pub const BULLET_WOUNDS: u8 = 19;
    /// `DeathTranslations.Crushed` (the `PitDeath` kill handler).
    pub const CRUSHED: u8 = 20;
    pub const HYPOTHERMIA: u8 = 23;
    pub const SCP3114_SLAP: u8 = 26;
    pub const SCP1507_PECK: u8 = 29;
    pub const SCP127_BULLETS: u8 = 30;
    pub const SCP1344: u8 = 28;
    pub const SCP1509: u8 = 31;
    /// `DeathTranslations.Recontained` (the recontainer's kill handler).
    pub const RECONTAINED: u8 = 0;
    /// `DeathTranslations.Tesla`.
    pub const TESLA: u8 = 13;
    /// `DeathTranslations.FriendlyFireDetector` (the teamkill detector's kill).
    pub const FRIENDLY_FIRE: u8 = 22;
}

/// `HitboxType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hitbox {
    Body = 0,
    Limb = 1,
    Headshot = 2,
}

impl Hitbox {
    /// From a `HitboxType` value (unknown ones count as the body).
    pub fn from_type(kind: u8) -> Self {
        match kind {
            1 => Hitbox::Limb,
            2 => Hitbox::Headshot,
            _ => Hitbox::Body,
        }
    }

    /// `FirearmDamageHandler.HitboxDamageMultipliers`.
    fn multiplier(self) -> f32 {
        match self {
            Hitbox::Headshot => 2.0,
            Hitbox::Limb => 0.7,
            Hitbox::Body => 1.0,
        }
    }
}

/// Who attacked: the `Footprint` of an `AttackerDamageHandler`.
#[derive(Clone, Debug, PartialEq)]
pub struct Attacker {
    pub net_id: u32,
    pub player_id: i32,
    pub nickname: String,
    pub role: i8,
    /// `Footprint.Unit`, captured when the attacker footprint is created.
    pub unit_name_id: u8,
}

/// The kind of `AttackerDamageHandler` / `StandardDamageHandler`.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// `RecontainmentDamageHandler`: attacker footprint, no additional handler data.
    Recontained,
    /// `WarheadDamageHandler`, without attacker or additional handler data.
    Warhead,
    /// `UniversalDamageHandler` with its `DeathTranslation.Id` and its non-serialized
    /// `CassieDeathAnnouncement` override; it has no attacker.
    Universal {
        translation: u8,
        cassie: Option<CassieDeathOverride>,
    },
    /// `ScpDamageHandler` with its `DeathTranslation.Id`.
    Scp { translation: u8 },
    /// `Scp049DamageHandler` with its `AttackType`.
    Scp049 { attack_type: u8 },
    /// `Scp096DamageHandler` with its `AttackType` (the ragdoll velocity is set by the attack).
    Scp096 { attack_type: u8 },
    /// SCP-939 death animation data: a world-yaw code for the direct lunge or a
    /// relative hit position for a secondary lunge.
    Scp939 {
        damage_type: u8,
        hit_position: RelativePosition,
        rotation_code: u8,
    },
    /// `Scp953DamageHandler` with its `Scp953DamageType` and, for `Pounce`, the hit
    /// position (`_hitPos`, a `RelativePosition` on the wire).
    Scp953 {
        damage_type: u8,
        hit_position: RelativePosition,
    },
    /// `GrayCandyDamageHandler`: the metal candy's area damage. It carries an attacker but
    /// no translation id (empty death-screen text).
    GrayCandy,
    /// `ExplosionDamageHandler`.
    Explosion { force: [f32; 3], explosion_type: u8 },
    /// `FirearmDamageHandler`.
    Firearm {
        weapon: i32,
        ammo: i32,
        hitbox: Hitbox,
        /// The shooter's camera forward, x and z times 127.
        direction: [i8; 2],
        /// `EffectivePenetration`.
        penetration: f32,
        /// `_useHumanHitboxes` (`false` for buckshot pellets).
        use_hitbox_multipliers: bool,
    },
    /// `CustomReasonFirearmDamageHandler` (`GunSCP127` with `DeathTranslations.Scp127Bullets`).
    CustomReasonFirearm {
        translation: u8,
        weapon: i32,
        ammo: i32,
        hitbox: Hitbox,
        direction: [i8; 2],
        penetration: f32,
        use_hitbox_multipliers: bool,
    },
    /// `MicroHidDamageHandler`.
    MicroHid { firing_mode: u8, disintegrate: bool },
    /// `Scp018DamageHandler`.
    Scp018 {
        impact_velocity: [f32; 3],
        /// `Scp018Projectile.IgnoreFriendlyFire` (`true` after `_friendlyFireTime` elapses).
        ignore_ff: bool,
    },
    /// `DisruptorDamageHandler`.
    Disruptor {
        firing_state: u8,
        fly_direction: [f32; 3],
    },
    /// `JailbirdDamageHandler`.
    Jailbird { move_direction: [f32; 3] },
    /// `SnowballDamageHandler`: direct health damage plus a 15 m/s horizontal, 2 m/s upward
    /// push along `_moveDirection`.
    Snowball { move_direction: [f32; 3] },
    /// `Scp1509DamageHandler`.
    Scp1509 { move_direction: [f32; 3] },
    /// `Scp1507DamageHandler` (the flamingo peck): no additional data beyond the attacker.
    Scp1507,
    /// `MarshmallowDamageHandler`: full friendly fire, no detector report, death text from
    /// `DeathTranslations.MarshmallowMan` (not serialized by this handler).
    Marshmallow,
    /// `Scp956DamageHandler`: an instant kill whose `StartVelocity` is `(direction * 3 + up) * 9`;
    /// the death scatters 20 candy pickups (one pink at 10%).
    Scp956 { direction: [f32; 3] },
    /// `Scp3114DamageHandler`. `replaced` is the handler a `SkinSteal` wraps
    /// (`new Scp3114DamageHandler(ragdoll, isStarting: false)`); it is serialized after
    /// the subtype and the starting flag.
    Scp3114 {
        subtype: u8,
        starting_ragdoll: bool,
        replaced: Option<Box<DamageHandler>>,
    },
}

/// `Vector3Extensions.NormalizeIgnoreY`.
fn normalize_ignore_y(v: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[2] * v[2]).sqrt();
    if len > 1e-5 {
        [v[0] / len, 0.0, v[2] / len]
    } else {
        [0.0; 3]
    }
}

/// A damage handler on its way to `DealDamage`.
#[derive(Clone, Debug, PartialEq)]
pub struct DamageHandler {
    /// `AttackerDamageHandler.Attacker`; `None` for handlers without one (`Kind::Universal`).
    pub attacker: Option<Attacker>,
    /// `KILL` kills outright.
    pub damage: f32,
    pub kind: Kind,
}

/// `CassieAnnouncement` overrides of the death handlers (`DamageHandlerBase.CassieDeathAnnouncement`).
pub mod cassie_death {
    /// `DamageHandlerBase.CassieAnnouncement.Default`.
    pub const DEFAULT_ANNOUNCEMENT: &str =
        "SUCCESSFULLY TERMINATED . TERMINATION CAUSE UNSPECIFIED";
    /// `WarheadDamageHandler.CassieDeathAnnouncement`.
    pub const WARHEAD_ANNOUNCEMENT: &str = "SUCCESSFULLY TERMINATED BY ALPHA WARHEAD";
    /// `MarshmallowDamageHandler.CassieDeathAnnouncement.Announcement`.
    pub const MARSHMALLOW_ANNOUNCEMENT: &str = "TERMINATED BY MARSHMALLOW MAN";
    /// `TeslaGateController.ServerReceiveMessage` passes this line to `UniversalDamageHandler`.
    /// It is not serialized in the handler's additional data.
    pub const TESLA_ANNOUNCEMENT: &str = "SUCCESSFULLY TERMINATED BY AUTOMATIC SECURITY SYSTEM";
    /// `Decontaminating.OnTick` passes this announcement to its `UniversalDamageHandler`.
    pub const DECONTAMINATION_ANNOUNCEMENT: &str = "LOST IN DECONTAMINATION SEQUENCE";
}

/// A death handler's `CassieAnnouncement`, kept out of the wire payload as in the original.
#[derive(Clone, Debug, PartialEq)]
pub struct CassieDeathOverride {
    pub announcement: &'static str,
    pub subtitle: u8,
}

impl DamageHandler {
    /// `AttackerDamageHandler.CassieDeathAnnouncement` for the teams whose lines do not
    /// depend on a unit name. Other teams require their own footprint data or rules.
    pub fn cassie_human_attacker(&self) -> Option<(&'static str, u8)> {
        if !self.has_cassie_attacker_handler() {
            return None;
        }
        let attacker = self.attacker.as_ref()?;
        use crate::{
            roles::{team, team_of},
            subtitles::ty,
        };
        match team_of(attacker.role) {
            team::CLASS_D => Some((
                "CONTAINEDSUCCESSFULLY BY CLASSD PERSONNEL",
                ty::CONTAINED_BY_CLASS_D,
            )),
            team::SCIENTISTS => Some((
                "CONTAINEDSUCCESSFULLY BY SCIENCE PERSONNEL",
                ty::CONTAINED_BY_SCIENTIST,
            )),
            team::CHAOS_INSURGENCY => Some((
                "CONTAINEDSUCCESSFULLY BY CHAOSINSURGENCY",
                ty::CONTAINED_BY_CHAOS,
            )),
            _ => None,
        }
    }

    pub(crate) fn has_cassie_attacker_handler(&self) -> bool {
        matches!(
            self.kind,
            Kind::Firearm { .. }
                | Kind::CustomReasonFirearm { .. }
                | Kind::Explosion { .. }
                | Kind::Recontained
                | Kind::GrayCandy
                | Kind::MicroHid { .. }
                | Kind::Scp018 { .. }
                | Kind::Disruptor { .. }
                | Kind::Jailbird { .. }
                | Kind::Snowball { .. }
                | Kind::Scp1509 { .. }
                | Kind::Scp939 { .. }
                | Kind::Scp953 { .. }
                | Kind::Scp1507
        )
    }

    /// `AttackerDamageHandler.IgnoreFriendlyFireDetector`: the SCP-1509, Marshmallow and
    /// SCP-018 handlers never count towards the detector.
    pub fn ignores_friendly_fire_detector(&self) -> bool {
        matches!(
            self.kind,
            Kind::Scp1509 { .. } | Kind::Scp018 { .. } | Kind::Marshmallow
        )
    }

    /// `Scp079Recontainer.TryKill079`: with an attacker the dedicated handler deals -1 damage;
    /// without one the game uses `UniversalDamageHandler(-1f, DeathTranslations.Recontained)`.
    pub fn recontainment(attacker: Option<Attacker>) -> Self {
        match attacker {
            Some(attacker) => Self {
                attacker: Some(attacker),
                damage: -1.0,
                kind: Kind::Recontained,
            },
            None => Self {
                attacker: None,
                damage: -1.0,
                kind: Kind::Universal {
                    translation: translation::RECONTAINED,
                    cassie: None,
                },
            },
        }
    }

    /// `new ScpDamageHandler(hub, translation)`: an instant kill.
    pub fn scp_kill(attacker: Attacker, translation: u8) -> Self {
        Self {
            attacker: Some(attacker),
            damage: KILL,
            kind: Kind::Scp { translation },
        }
    }

    /// `new Scp049DamageHandler(hub, damage, attackType)`.
    pub fn scp049(attacker: Attacker, damage: f32, attack_type: u8) -> Self {
        Self {
            attacker: Some(attacker),
            damage,
            kind: Kind::Scp049 { attack_type },
        }
    }

    /// `new Scp096DamageHandler(role, damage, attackType)`.
    pub fn scp096(attacker: Attacker, damage: f32, attack_type: u8) -> Self {
        Self {
            attacker: Some(attacker),
            damage,
            kind: Kind::Scp096 { attack_type },
        }
    }

    pub fn scp939(
        attacker: Attacker,
        damage: f32,
        damage_type: u8,
        hit_position: RelativePosition,
        world_yaw: f32,
    ) -> Self {
        // PB2 quantizes the current horizontal angle before the ragdoll is created.
        let rotation_code = (255.0 * (world_yaw.rem_euclid(360.0) / 360.0)) as u8;
        Self {
            attacker: Some(attacker),
            damage,
            kind: Kind::Scp939 {
                damage_type,
                hit_position,
                rotation_code,
            },
        }
    }

    /// `new Scp953DamageHandler(role, damage, type)`. The hit position is only carried by
    /// `Pounce` (`_hitPos = new RelativePosition(scp953.FpcModule.Position)`).
    pub fn scp953(
        attacker: Attacker,
        damage: f32,
        damage_type: u8,
        hit_position: RelativePosition,
    ) -> Self {
        Self {
            attacker: Some(attacker),
            damage,
            kind: Kind::Scp953 {
                damage_type,
                hit_position,
            },
        }
    }

    /// Stable plugin-facing (kind tag, translation) pair. Tags follow the
    /// `Kind` declaration order. Translation is the death translation for
    /// Universal/Scp/CustomReasonFirearm kinds and `UNKNOWN` otherwise
    /// (never the Recontained sentinel 0).
    pub fn plugin_tag(&self) -> (u8, u8) {
        let unknown = translation::UNKNOWN;
        match self.kind {
            Kind::Recontained => (0, translation::RECONTAINED),
            Kind::Warhead => (1, unknown),
            Kind::Universal { translation, .. } => (2, translation),
            Kind::Scp { translation } => (3, translation),
            Kind::Scp049 { .. } => (4, unknown),
            Kind::Scp096 { .. } => (5, unknown),
            Kind::Scp939 { .. } => (6, unknown),
            Kind::Scp953 { .. } => (7, unknown),
            Kind::GrayCandy => (8, unknown),
            Kind::Explosion { .. } => (9, unknown),
            Kind::Firearm { .. } => (10, unknown),
            Kind::CustomReasonFirearm { translation, .. } => (11, translation),
            Kind::MicroHid { .. } => (12, unknown),
            Kind::Scp018 { .. } => (13, unknown),
            Kind::Disruptor { .. } => (14, unknown),
            Kind::Jailbird { .. } => (15, unknown),
            Kind::Snowball { .. } => (16, unknown),
            Kind::Scp1509 { .. } => (17, unknown),
            Kind::Scp1507 => (18, unknown),
            Kind::Marshmallow => (19, unknown),
            Kind::Scp956 { .. } => (20, unknown),
            Kind::Scp3114 { .. } => (21, unknown),
        }
    }

    /// `new UniversalDamageHandler(damage, translation)`.
    pub fn universal(damage: f32, translation: u8) -> Self {
        Self {
            attacker: None,
            damage,
            kind: Kind::Universal {
                translation,
                cassie: None,
            },
        }
    }

    /// `new UniversalDamageHandler(damage, translation, cassieAnnouncement)`.
    pub fn universal_with_cassie(
        damage: f32,
        translation: u8,
        cassie: CassieDeathOverride,
    ) -> Self {
        Self {
            attacker: None,
            damage,
            kind: Kind::Universal {
                translation,
                cassie: Some(cassie),
            },
        }
    }

    /// `new Scp3114DamageHandler(attacker, damage, attackType)`.
    pub fn scp3114(attacker: Attacker, damage: f32, subtype: u8) -> Self {
        Self {
            attacker: Some(attacker),
            damage,
            kind: Kind::Scp3114 {
                subtype,
                starting_ragdoll: false,
                replaced: None,
            },
        }
    }

    /// `new Scp3114DamageHandler(ragdoll, isStarting)`: the handler a ragdoll is given
    /// when SCP-3114 starts with it (`Slap` + starting) or steals its skin (`SkinSteal`
    /// wrapping the previous handler, inheriting its starting flag).
    pub fn scp3114_ragdoll(previous: &DamageHandler, is_starting: bool) -> Self {
        let (subtype, starting_ragdoll, replaced) = if is_starting {
            (scp3114_handler::SLAP, true, None)
        } else {
            let starting = matches!(
                previous.kind,
                Kind::Scp3114 {
                    starting_ragdoll: true,
                    ..
                }
            );
            (
                scp3114_handler::SKIN_STEAL,
                starting,
                Some(Box::new(previous.clone())),
            )
        };
        Self {
            attacker: None,
            damage: 0.0,
            kind: Kind::Scp3114 {
                subtype,
                starting_ragdoll,
                replaced,
            },
        }
    }

    /// Whether this handler marks a ragdoll whose skin was already stolen
    /// (`Scp3114Disguise.AnyValidateBegin` refuses those).
    pub fn is_skin_steal(&self) -> bool {
        matches!(
            self.kind,
            Kind::Scp3114 {
                subtype: scp3114_handler::SKIN_STEAL,
                ..
            }
        )
    }

    /// Whether this handler marks one of SCP-3114's starting ragdolls.
    pub fn is_starting_ragdoll(&self) -> bool {
        matches!(
            self.kind,
            Kind::Scp3114 {
                starting_ragdoll: true,
                ..
            }
        )
    }

    /// `StandardDamageHandler.Hitbox` as left by `FirearmDamageHandler.ProcessDamage`: a
    /// firearm that does not use hitboxes strikes a human body, every other handler has the
    /// default (`HitboxType.Body`).
    pub fn hitbox(&self, human_victim: bool) -> Hitbox {
        match &self.kind {
            Kind::Firearm {
                hitbox,
                use_hitbox_multipliers,
                ..
            }
            | Kind::CustomReasonFirearm {
                hitbox,
                use_hitbox_multipliers,
                ..
            } => {
                if !*use_hitbox_multipliers && human_victim {
                    Hitbox::Body
                } else {
                    *hitbox
                }
            }
            _ => Hitbox::Body,
        }
    }

    pub fn attacker_role(&self) -> Option<i8> {
        self.attacker.as_ref().map(|a| a.role)
    }

    /// The spectator's private spawn data: `AttackerDamageHandler.WriteDeathScreen` names the
    /// attacker, `DamageHandlerBase.WriteDeathScreen` carries the handler itself.
    pub fn write_death_screen(&self, w: &mut NetworkWriter, velocity: [f32; 3]) {
        match &self.attacker {
            Some(attacker) => {
                w.write_u8(KILLED_BY_PLAYER)
                    .write_u32(attacker.net_id)
                    .write_string(Some(&attacker.nickname));
                // `Scp049DamageHandler.WriteDeathScreen` names SCP-049 for a zombie's kill too.
                let role = if matches!(self.kind, Kind::Scp049 { .. }) {
                    role::SCP_049
                } else {
                    attacker.role
                };
                w.write_i8(role);
            }
            None => {
                w.write_u8(SPAWN_REASON_OTHER).write_u32(0);
                self.write_handler(w, velocity);
            }
        }
    }

    /// `Scp939DamageHandler.ProcessRagdoll`: LungeSecondary throws the ragdoll away from the hit
    /// position (y 3.5, normalized to 5.5). Direct lunge animation is per-rigid-body
    /// on the client; it is not represented by a single starting velocity.
    pub fn scp939_velocity(
        &self,
        ragdoll_position: [f32; 3],
        waypoints: &Waypoints,
    ) -> Option<[f32; 3]> {
        let Kind::Scp939 {
            damage_type,
            hit_position,
            ..
        } = self.kind
        else {
            return None;
        };
        if damage_type != scp939_damage::LUNGE_SECONDARY {
            return None;
        }
        let mut v = sub(ragdoll_position, waypoints.world(&hit_position));
        v[1] = 3.5;
        Some(scale(crate::geometry::normalized(v), 5.5))
    }

    /// `Scp096DamageHandler.ApplyDamage` sets the ragdoll's start velocity by attack type.
    /// `attacker_forward`/`attacker_right` are the attacker's camera directions.
    pub fn scp096_velocity(
        &self,
        victim_position: [f32; 3],
        attacker_position: [f32; 3],
        attacker_forward: [f32; 3],
        attacker_right: [f32; 3],
        random: f32,
    ) -> Option<[f32; 3]> {
        let Kind::Scp096 { attack_type } = self.kind else {
            return None;
        };
        let normalized = crate::geometry::normalized(sub(victim_position, attacker_position));
        Some(match attack_type {
            scp096_attack::CHARGE => {
                let mut v = scale(normalized, 8.0);
                v[1] = 3.5;
                v
            }
            scp096_attack::SLAP_LEFT | scp096_attack::SLAP_RIGHT => {
                let mut right = attacker_right;
                if attack_type == scp096_attack::SLAP_LEFT {
                    right = scale(right, -1.0);
                }
                let v = add(add(right, attacker_forward), [0.0, 1.0, 0.0]);
                scale(v, (random + 1.5) * 3.0)
            }
            scp096_attack::GATE_KILL => {
                let mut v = scale(normalized, 2.0);
                v[1] = -10.0;
                v
            }
            _ => return None,
        })
    }

    /// `WriteDamageHandler`: the id, then `StandardDamageHandler` (the victim's velocity in
    /// cm/s), `AttackerDamageHandler` (the attacker) and the handler's own data.
    /// Note `CustomReasonFirearmDamageHandler.WriteAdditionalData` writes its `translation` byte
    /// BEFORE calling `base.WriteAdditionalData`!
    pub fn write_handler(&self, w: &mut NetworkWriter, velocity: [f32; 3]) {
        w.write_u8(match self.kind {
            Kind::Recontained => RECONTAINMENT_DAMAGE_HANDLER,
            Kind::Warhead => WARHEAD_DAMAGE_HANDLER,
            Kind::Universal { .. } => UNIVERSAL_DAMAGE_HANDLER,
            Kind::Scp { .. } => SCP_DAMAGE_HANDLER,
            Kind::Scp096 { .. } => SCP096_DAMAGE_HANDLER,
            Kind::Scp049 { .. } => SCP049_DAMAGE_HANDLER,
            Kind::Firearm { .. } => FIREARM_DAMAGE_HANDLER,
            Kind::CustomReasonFirearm { .. } => CUSTOM_REASON_FIREARM_DAMAGE_HANDLER,
            Kind::MicroHid { .. } => MICRO_HID_DAMAGE_HANDLER,
            Kind::Explosion { .. } => EXPLOSION_DAMAGE_HANDLER,
            Kind::Scp018 { .. } => SCP018_DAMAGE_HANDLER,
            Kind::Disruptor { .. } => DISRUPTOR_DAMAGE_HANDLER,
            Kind::Jailbird { .. } => JAILBIRD_DAMAGE_HANDLER,
            Kind::Snowball { .. } => SNOWBALL_DAMAGE_HANDLER,
            Kind::Scp939 { .. } => SCP939_DAMAGE_HANDLER,
            Kind::Scp953 { .. } => SCP953_DAMAGE_HANDLER,
            Kind::Scp1509 { .. } => SCP1509_DAMAGE_HANDLER,
            Kind::GrayCandy => GRAY_CANDY_DAMAGE_HANDLER,
            Kind::Scp3114 { .. } => SCP3114_DAMAGE_HANDLER,
            Kind::Scp1507 => SCP1507_DAMAGE_HANDLER,
            Kind::Marshmallow => MARSHMALLOW_DAMAGE_HANDLER,
            Kind::Scp956 { .. } => SCP956_DAMAGE_HANDLER,
        });
        if let Kind::CustomReasonFirearm { translation, .. } = self.kind {
            w.write_u8(translation);
        }
        let v = match self.kind {
            Kind::Explosion { force, .. } => {
                let base = [velocity[0], velocity[1].max(0.0), velocity[2]];
                add(base, scale(force, 1.3))
            }
            Kind::Scp018 {
                impact_velocity, ..
            } => scale(impact_velocity, 0.5),
            Kind::Disruptor {
                firing_state: disruptor_firing_state::FIRING_RAPID,
                fly_direction,
            } => {
                let mut v = scale(normalize_ignore_y(fly_direction), 15.0);
                v[1] = 2.0;
                v
            }
            Kind::Jailbird { move_direction } => {
                let dir = add(
                    scale(normalize_ignore_y(move_direction), 0.1),
                    [0.0, 0.02, 0.0],
                );
                scale(dir, self.damage.max(0.0))
            }
            // `SnowballDamageHandler.ApplyDamage` adds to the victim's own velocity.
            Kind::Snowball { move_direction } => {
                let base = [velocity[0], velocity[1].max(0.0), velocity[2]];
                add(
                    base,
                    add(
                        scale(normalize_ignore_y(move_direction), 15.0),
                        [0.0, 2.0, 0.0],
                    ),
                )
            }
            Kind::Scp1509 { move_direction } => {
                let base = [velocity[0], velocity[1].max(0.0), velocity[2]];
                let dir = add(
                    scale(normalize_ignore_y(move_direction), 0.05),
                    [0.0, 0.02, 0.0],
                );
                add(base, scale(dir, self.damage.max(0.0) * 0.5))
            }
            // Scp956DamageHandler.WriteAdditionalData replaces StartVelocity outright.
            Kind::Scp956 { direction } => scale(add(scale(direction, 3.0), [0.0, 1.0, 0.0]), 9.0),
            _ => [velocity[0], velocity[1].max(0.0), velocity[2]],
        };
        for c in v {
            w.write_i16((c * 100.0).round_ties_even().clamp(-32768.0, 32767.0) as i16);
        }
        match &self.attacker {
            Some(attacker) => write_player_id(w, attacker.player_id),
            // Scp3114DamageHandler is an AttackerDamageHandler: its ragdoll constructors
            // leave Attacker = default(Footprint), which still writes player id 0.
            None if matches!(self.kind, Kind::Scp3114 { .. }) => write_player_id(w, 0),
            None => {}
        }
        match &self.kind {
            // `RecontainmentDamageHandler` inherits `AttackerDamageHandler.WriteAdditionalData`.
            Kind::Recontained
            | Kind::Warhead
            | Kind::Explosion { .. }
            | Kind::Scp018 { .. }
            | Kind::Jailbird { .. }
            | Kind::Snowball { .. }
            | Kind::Scp1509 { .. }
            | Kind::GrayCandy
            | Kind::Scp1507
            | Kind::Marshmallow
            | Kind::Scp956 { .. } => {}
            Kind::Scp { translation } | Kind::Universal { translation, .. } => {
                w.write_u8(*translation);
            }
            // Scp049DamageHandler calls ScpDamageHandler's base writer, whose default
            // translation id precedes the attack type.
            Kind::Scp049 { attack_type } => {
                w.write_u8(0).write_u8(*attack_type);
            }
            // Scp096DamageHandler does not override WriteAdditionalData: the base
            // ScpDamageHandler writes its translation id (0 for the attack constructors);
            // the attack type is not serialized.
            Kind::Scp096 { .. } => {
                w.write_u8(0);
            }
            // Scp953DamageHandler.WriteAdditionalData: the damage type, and the hit
            // position (a RelativePosition) for Pounce.
            Kind::Scp953 {
                damage_type,
                hit_position,
            } => {
                w.write_u8(*damage_type);
                if *damage_type == scp953_damage::POUNCE {
                    hit_position.write(w);
                }
            }
            Kind::Scp939 {
                damage_type,
                hit_position,
                rotation_code,
            } => {
                w.write_u8(*damage_type);
                match *damage_type {
                    scp939_damage::LUNGE_TARGET => {
                        w.write_u8(*rotation_code);
                    }
                    scp939_damage::LUNGE_SECONDARY => hit_position.write(w),
                    _ => {}
                }
            }
            Kind::MicroHid {
                firing_mode,
                disintegrate,
            } => {
                w.write_u8(*firing_mode).write_bool(*disintegrate);
            }
            Kind::Disruptor { firing_state, .. } => {
                w.write_u8(*firing_state);
            }
            Kind::Firearm {
                weapon,
                ammo,
                hitbox,
                direction,
                ..
            }
            | Kind::CustomReasonFirearm {
                weapon,
                ammo,
                hitbox,
                direction,
                ..
            } => {
                w.write_i8(*weapon as i8)
                    .write_i8(*ammo as i8)
                    .write_u8(*hitbox as u8)
                    .write_i8(direction[0])
                    .write_i8(direction[1]);
            }
            Kind::Scp3114 {
                subtype,
                starting_ragdoll,
                replaced,
            } => {
                w.write_u8(*subtype).write_bool(*starting_ragdoll);
                if *subtype == scp3114_handler::SKIN_STEAL {
                    // WriteDamageHandler of the wrapped handler; the game always has one
                    // (a ragdoll's previous Info.Handler). Velocity is zero: the ragdoll
                    // ctor does not carry the victim's velocity into the wrapper.
                    match replaced {
                        Some(inner) => inner.write_handler(w, [0.0; 3]),
                        None => DamageHandler::universal(0.0, translation::UNKNOWN)
                            .write_handler(w, [0.0; 3]),
                    }
                }
            }
        }
    }
}

/// The health-like stats of a living player.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Health {
    pub health: f32,
    pub max_health: f32,
    pub hume_shield: f32,
    pub ahp: Ahp,
}

/// `AhpStat`: artificial health, made of processes that each absorb a share of damage and decay.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ahp {
    /// Ordered by efficacy, highest first.
    processes: Vec<AhpProcess>,
    /// Optional `AhpStat.MaxValue` override (e.g. `25.0` for `Scp1509Resurrected`).
    pub(crate) max_override: Option<f32>,
    /// The value last sent to clients.
    pub sent: u16,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct AhpProcess {
    amount: f32,
    limit: f32,
    decay: f32,
    efficacy: f32,
    sustain: f32,
    /// `AhpProcess.Persistant`: kept even while its amount is 0 (the anti-cola's growing
    /// process starts at 0).
    persistant: bool,
    rainbow: bool,
}

impl Ahp {
    /// `AhpStat.DefaultMax`: the max value after a role change.
    pub const DEFAULT_MAX: f32 = 75.0;

    fn base_max(&self) -> f32 {
        self.max_override.unwrap_or(Self::DEFAULT_MAX)
    }

    pub(crate) fn max(&self) -> f32 {
        self.processes
            .iter()
            .fold(self.base_max(), |m, p| m.max(p.limit))
    }

    /// `CurValue`.
    pub fn value(&self) -> f32 {
        self.processes
            .iter()
            // AhpStat accumulates from positive zero. Rust float sum uses
            // negative zero for an empty iterator, observable in Remote Admin.
            .fold(0.0_f32, |total, p| total + p.amount)
            .clamp(0.0, self.max())
    }

    /// `ServerAddProcess(amount)`: up to the max, decaying 1.2 per second, absorbing 70%.
    pub fn add(&mut self, amount: f32) {
        self.add_process(amount, Self::DEFAULT_MAX, 1.2, 0.7, 0.0, false);
    }

    /// `AhpProcess.CurrentAmount += amount` as `MarshmallowItem.ServerAttack` does on an evil
    /// kill: a plain property write with no clamp to the process limit.
    pub(crate) fn add_direct(&mut self, index: usize, amount: f32) {
        if let Some(process) = self.processes.get_mut(index) {
            process.amount += amount;
        }
    }

    /// Test hook exposing the raw `CurrentAmount` before `ServerUpdateProcesses` clamps it.
    pub(crate) fn process_amount_for_test(&self, index: usize) -> Option<f32> {
        self.processes.get(index).map(|p| p.amount)
    }

    /// `AntiScp207.OnTick`: the persistent cola process grows at the heal rate only while
    /// the health is full (`grow`); the game holds its decay at 0 while healing the health.
    pub(crate) fn update_cola(&mut self, heal_rate: f32, grow: bool) {
        match self
            .processes
            .iter_mut()
            .find(|p| p.persistant && p.decay <= 0.0)
        {
            Some(p) => p.decay = if grow { -heal_rate } else { 0.0 },
            None if grow => {
                self.add_process(0.0, Self::DEFAULT_MAX, -heal_rate, 0.7, 0.0, true);
            }
            None => {}
        }
    }

    /// `AntiScp207.Disabled`: its process decays at 1 per second again and goes.
    pub(crate) fn stop_cola(&mut self) {
        if let Some(p) = self
            .processes
            .iter_mut()
            .find(|p| p.persistant && p.decay <= 0.0)
        {
            p.decay = 1.0;
        }
    }

    pub(crate) fn add_process(
        &mut self,
        mut amount: f32,
        limit: f32,
        decay: f32,
        efficacy: f32,
        sustain: f32,
        persistant: bool,
    ) -> usize {
        let total: f32 = self.processes.iter().map(|p| p.amount).sum();
        let over = total + amount - self.processes.iter().fold(limit, |m, p| m.max(p.limit));
        if over > 0.0 {
            amount = (amount - over).max(0.0);
        }
        let process = AhpProcess {
            amount,
            limit,
            decay,
            efficacy,
            sustain,
            persistant,
            rainbow: false,
        };
        let at = self
            .processes
            .iter()
            .position(|p| efficacy >= p.efficacy)
            .unwrap_or(self.processes.len());
        self.processes.insert(at, process);
        at
    }

    /// `CandyRainbow._previousProcess`, which is replaced by the next rainbow candy.
    pub(crate) fn take_rainbow(&mut self) -> f32 {
        self.processes
            .iter()
            .position(|p| p.rainbow)
            .map_or(0.0, |index| self.processes.remove(index).amount)
    }

    pub(crate) fn add_rainbow(&mut self, amount: f32) {
        let index = self.add_process(amount, Self::DEFAULT_MAX, 1.2, 0.7, 10.0, false);
        self.processes[index].rainbow = true;
    }

    /// `AhpStat.ServerKillAllProcesses`.
    pub(crate) fn kill_all_processes(&mut self) {
        self.processes.clear();
    }

    /// `ServerProcessDamage`: the damage left for the hume shield and health.
    pub fn absorb(&mut self, mut damage: f32) -> f32 {
        if damage <= 0.0 {
            return damage;
        }
        for p in &mut self.processes {
            let absorbed = damage * p.efficacy;
            if absorbed >= p.amount {
                damage -= p.amount;
                p.amount = 0.0;
                continue;
            }
            p.amount -= absorbed;
            return damage - absorbed;
        }
        damage
    }

    /// `ServerUpdateProcesses`: sustain, then decay; spent processes go.
    pub fn update(&mut self, dt: f32) {
        for p in &mut self.processes {
            if p.sustain > 0.0 {
                p.sustain -= dt;
            } else {
                p.amount = (p.amount - p.decay * dt).clamp(0.0, p.limit);
            }
        }
        self.processes
            .retain(|p| p.amount > 0.0 || p.sustain > 0.0 || p.persistant);
    }

    pub fn is_active(&self) -> bool {
        !self.processes.is_empty()
    }

    /// The synced value (`CeilToInt`, clamped to a ushort).
    pub fn synced(&self) -> u16 {
        self.value().ceil().clamp(0.0, 65535.0) as u16
    }
}

/// What `DealDamage` needs to know about the victim.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Victim {
    /// Victim's `RoleTypeId`.
    pub role: i8,
    /// The attacker hit themselves.
    pub is_attacker: bool,
    /// `HitboxIdentity.IsEnemy(attacker role, victim role)`.
    pub enemy: bool,
    /// `IArmoredRole.GetArmorEfficacy`: SCP armor (any hitbox), else the worn body armor's
    /// helmet and vest.
    pub role_armor: Option<i32>,
    pub body_armor: Option<(i32, i32)>,
    /// The product of the victim's `IDamageModifierEffect`s (`DamageReduction`,
    /// `BodyshotReduction`), applied after armor like `StandardDamageHandler.ProcessDamage`.
    pub damage_multiplier: f32,
}

impl Victim {
    fn armor_efficacy(&self, hitbox: Hitbox) -> Option<i32> {
        if let Some(a) = self.role_armor {
            return Some(a);
        }
        let (helmet, vest) = self.body_armor?;
        Some(match hitbox {
            Hitbox::Headshot => helmet,
            Hitbox::Body => vest,
            Hitbox::Limb => 0,
        })
    }
}

/// `DamageHandlerBase.HandlerOutput`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    Nothing,
    /// Health damage dealt (`DealtHealthDamage`) and what the hume shield took.
    Damaged {
        health: f32,
        hume_shield: f32,
    },
    Death,
}

/// `BodyArmorUtils.ProcessDamage`.
pub(crate) fn armored(efficacy: i32, damage: f32, penetration_percent: i32) -> f32 {
    let e = efficacy as f32 / 100.0;
    let p = penetration_percent as f32 / 100.0;
    damage * (1.0 - e * (1.0 - p))
}

fn attacker_process_damage(
    damage: &mut f32,
    has_attacker: bool,
    allow_self: bool,
    force_full_ff: bool,
    victim: &Victim,
    ff_multiplier: f32,
) {
    if !has_attacker {
        return;
    }
    if victim.is_attacker || force_full_ff {
        if !allow_self && !force_full_ff {
            *damage = 0.0;
        }
    } else if !victim.enemy {
        *damage *= ff_multiplier;
    }
}

fn absorb_standard(damage: f32, stats: &mut Health) -> (f32, f32) {
    let before = stats.health;
    let remaining = stats.ahp.absorb(damage);
    let absorbed_hume = stats.hume_shield.min(remaining);
    let left = stats.hume_shield - remaining;
    if left < 0.0 {
        stats.health += left;
    }
    stats.hume_shield = left.max(0.0);
    (before - stats.health, absorbed_hume)
}

/// `StandardDamageHandler.ApplyDamage` with the handler's `ProcessDamage`. `ff_multiplier` is
/// `friendly_fire_multiplier` when friendly fire is on, else 0. The handler's damage is updated
/// to what was applied.
pub fn apply_damage(
    handler: &mut DamageHandler,
    stats: &mut Health,
    victim: &Victim,
    ff_multiplier: f32,
) -> Outcome {
    apply_damage_scoped(handler, stats, victim, ff_multiplier, None)
}

/// Session-only hook. Non-committing previews deliberately stay on the pure path.
pub(crate) fn apply_damage_scoped(
    handler: &mut DamageHandler,
    stats: &mut Health,
    victim: &Victim,
    ff_multiplier: f32,
    patches: Option<&sl_plugin_api::damage_patch::DamagePatches>,
) -> Outcome {
    if handler.damage == KILL {
        stats.ahp = Ahp {
            max_override: stats.ahp.max_override,
            ..Ahp::default()
        };
        stats.health = 0.0;
        return Outcome::Death;
    }

    // JailbirdDamageHandler.ApplyDamage: ProcessDamage first, then Scp0492 4x, then direct HP.
    if let Kind::Jailbird { .. } = handler.kind {
        attacker_process_damage(
            &mut handler.damage,
            handler.attacker.is_some(),
            false,
            false,
            victim,
            ff_multiplier,
        );
        if handler.damage <= 0.0 {
            return Outcome::Nothing;
        }
        if victim.role == role::SCP_049_2 {
            handler.damage *= 4.0;
        }
        let dealt = stats.health.min(handler.damage).max(0.0);
        stats.health -= handler.damage;
        return if stats.health <= 0.0 {
            Outcome::Death
        } else {
            Outcome::Damaged {
                health: dealt,
                hume_shield: 0.0,
            }
        };
    }

    // SnowballDamageHandler.ApplyDamage: ProcessDamage, then direct HP (no AHP/hume shield).
    // `AllowSelfDamage` is true: a snowball that passes the self-delay check hurts its thrower.
    if let Kind::Snowball { .. } = handler.kind {
        attacker_process_damage(
            &mut handler.damage,
            handler.attacker.is_some(),
            true,
            false,
            victim,
            ff_multiplier,
        );
        if handler.damage <= 0.0 {
            return Outcome::Nothing;
        }
        let dealt = stats.health.min(handler.damage).max(0.0);
        stats.health -= handler.damage;
        return if stats.health <= 0.0 {
            Outcome::Death
        } else {
            Outcome::Damaged {
                health: dealt,
                hume_shield: 0.0,
            }
        };
    }

    // DisruptorDamageHandler.ApplyDamage: Scp0492 2x, then FiringRapid vs FiringSingle (50% direct HP).
    if let Kind::Disruptor { firing_state, .. } = handler.kind {
        if victim.role == role::SCP_049_2 {
            handler.damage *= 2.0;
        }
        match firing_state {
            disruptor_firing_state::FIRING_RAPID => {
                attacker_process_damage(
                    &mut handler.damage,
                    handler.attacker.is_some(),
                    true,
                    false,
                    victim,
                    ff_multiplier,
                );
                if handler.damage <= 0.0 {
                    return Outcome::Nothing;
                }
                let (health, hume_shield) = absorb_standard(handler.damage, stats);
                return if stats.health <= 0.0 {
                    Outcome::Death
                } else {
                    Outcome::Damaged {
                        health,
                        hume_shield,
                    }
                };
            }
            disruptor_firing_state::FIRING_SINGLE => {
                let full = handler.damage;
                let mut first = full * 0.5;
                attacker_process_damage(
                    &mut first,
                    handler.attacker.is_some(),
                    true,
                    false,
                    victim,
                    ff_multiplier,
                );
                handler.damage = first;
                let mut total_health = 0.0;
                let mut total_hume = 0.0;
                let mut first_outcome = Outcome::Nothing;
                if first > 0.0 {
                    let (health, hume_shield) = absorb_standard(first, stats);
                    if stats.health <= 0.0 {
                        return Outcome::Death;
                    }
                    total_health += health;
                    total_hume += hume_shield;
                    first_outcome = Outcome::Damaged {
                        health: total_health,
                        hume_shield: total_hume,
                    };
                }
                let mut second = full * 0.5;
                attacker_process_damage(
                    &mut second,
                    handler.attacker.is_some(),
                    true,
                    false,
                    victim,
                    ff_multiplier,
                );
                handler.damage = second;
                if second <= 0.0 {
                    return first_outcome;
                }
                total_health += stats.health.min(second).max(0.0);
                stats.health -= second;
                return if stats.health <= 0.0 {
                    Outcome::Death
                } else {
                    Outcome::Damaged {
                        health: total_health,
                        hume_shield: total_hume,
                    }
                };
            }
            _ => return Outcome::Nothing,
        }
    }

    // Scp939DamageHandler.ProcessDamage: the claw penetrates human body armor at 75%.
    if let Kind::Scp939 {
        damage_type: scp939_damage::CLAW,
        ..
    } = handler.kind
        && is_human(victim.role)
        && handler.damage > 0.0
        && let Some(efficacy) = victim.armor_efficacy(Hitbox::Body)
    {
        let shielded = stats.hume_shield.clamp(0.0, handler.damage);
        let base = (handler.damage - shielded).max(0.0);
        handler.damage = armored(efficacy, base, 75) + shielded;
    }

    // Scp953DamageHandler.ProcessDamage: slash takes full human body armor (100%).
    if let Kind::Scp953 {
        damage_type: scp953_damage::SLASH,
        ..
    } = handler.kind
        && is_human(victim.role)
        && handler.damage > 0.0
        && let Some(efficacy) = victim.armor_efficacy(Hitbox::Body)
    {
        handler.damage = armored(efficacy, handler.damage, 100);
    }

    // Scp1509DamageHandler.ApplyDamage: zombie/flamingo 2x before base.ApplyDamage.
    if matches!(handler.kind, Kind::Scp1509 { .. })
        && matches!(
            victim.role,
            role::SCP_049_2 | role::ALPHA_FLAMINGO | role::FLAMINGO | role::ZOMBIE_FLAMINGO
        )
    {
        handler.damage *= 2.0;
    }

    // FirearmDamageHandler.ProcessDamage: human body-override when !use_hitbox_multipliers, else multiplier.
    match &mut handler.kind {
        Kind::Firearm {
            hitbox,
            use_hitbox_multipliers,
            ..
        }
        | Kind::CustomReasonFirearm {
            hitbox,
            use_hitbox_multipliers,
            ..
        } => {
            if !*use_hitbox_multipliers && is_human(victim.role) {
                *hitbox = Hitbox::Body;
            }
            if *use_hitbox_multipliers {
                handler.damage *= hitbox.multiplier();
            }
        }
        _ => {}
    }

    let (allow_self, force_full_ff) = match handler.kind {
        Kind::Explosion { .. } => (true, false),
        Kind::MicroHid { disintegrate, .. } => (disintegrate, false),
        Kind::Scp018 { ignore_ff, .. } => (true, ignore_ff),
        // MarshmallowDamageHandler.ForceFullFriendlyFire: every hit is treated as a fully
        // friendly one, including self-hits. The sphere still filters the targets.
        Kind::Marshmallow => (true, true),
        _ => (false, false),
    };
    attacker_process_damage(
        &mut handler.damage,
        handler.attacker.is_some(),
        allow_self,
        force_full_ff,
        victim,
        ff_multiplier,
    );

    // Armor, with the hume shield's share taken out first.
    match &handler.kind {
        Kind::Firearm {
            hitbox,
            penetration,
            ..
        }
        | Kind::CustomReasonFirearm {
            hitbox,
            penetration,
            ..
        } if handler.damage != 0.0 => {
            if let Some(efficacy) = victim.armor_efficacy(*hitbox) {
                let shielded = stats.hume_shield.clamp(0.0, handler.damage);
                let base = (handler.damage - shielded).max(0.0);
                let percent = (penetration * 100.0).round_ties_even() as i32;
                handler.damage = armored(efficacy, base, percent) + shielded;
            }
        }
        _ => {}
    }
    // Only the ordinary positive post-armor scalar is extensible. All special
    // returns above, immunity checks, health commit and notifications stay native.
    let scale = sl_plugin_api::damage_patch::DamageArguments {
        amount: handler.damage,
        multiplier: victim.damage_multiplier,
    };
    handler.damage = match patches {
        Some(patches) => patches.evaluate(scale),
        None => scale.original(),
    };
    if handler.damage <= 0.0 {
        return Outcome::Nothing;
    }
    let (health, hume_shield) = absorb_standard(handler.damage, stats);
    if stats.health <= 0.0 {
        Outcome::Death
    } else {
        Outcome::Damaged {
            health,
            hume_shield,
        }
    }
}

/// `Hitmarker.HitmarkerMessage` for `SendHitmarkerDirectly(hub, size)`.
pub fn write_hitmarker(w: &mut NetworkWriter, size: f32) {
    let size = size.clamp(0.0, 2.55);
    w.write_u8((size / 2.55 * 255.0).round_ties_even() as u8)
        .write_bool(true)
        .write_i32(HITMARKER_REGULAR);
}

/// The player a ragdoll is made of, as it was when it died.
#[derive(Clone, Debug, PartialEq)]
pub struct DeadPlayer {
    pub conn: ConnectionId,
    pub player_id: i32,
    pub role: i8,
    pub nickname: String,
    /// `transform.position`.
    pub position: [f32; 3],
    pub yaw: f32,
    pub velocity: [f32; 3],
}

/// A spawned ragdoll's `RagdollData`, as the server keeps it for the abilities that read corpses
/// (`Scp049ResurrectAbility`, `ZombieConsumeAbility`).
#[derive(Clone, Debug, PartialEq)]
pub struct RagdollRecord {
    pub net_id: u32,
    /// `Info.OwnerHub`'s connection; `None` once the player left.
    pub owner: Option<ConnectionId>,
    pub owner_player_id: i32,
    pub role: i8,
    pub position: [f32; 3],
    pub creation_time: f64,
    /// `Info.Handler is AttackerDamageHandler`.
    pub attacker_handler: bool,
    /// The owner died as a zombie (`Scp049ResurrectAbility.DeadZombies`).
    pub dead_zombie: bool,
    /// A zombie consumed this corpse (`ZombieConsumeAbility.ConsumedRagdolls`).
    pub consumed: bool,
}

/// What the server keeps of a spawned ragdoll (`RagdollManager.AllRagdolls` plus the
/// `RagdollData` it was spawned with). SCP-3114's disguise reads and rewrites these.
#[derive(Clone, Debug)]
pub struct RagdollInfo {
    pub role: i8,
    pub nickname: String,
    /// The serialized `RagdollData` handler; rewritten by the bones conversion.
    pub handler: DamageHandler,
    /// World position of the ragdoll root (`Info.StartRelativePosition.Position`).
    pub position: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
    pub creation_time: f64,
    pub serial: u16,
    /// `Info.OwnerHub`'s recyclable player id (0 for the starting ragdolls).
    pub owner_player_id: i32,
    /// `HumanRole.UnitNameId` at death (`Scp3114Disguise._prevUnitIds`).
    pub unit_name_id: u8,
    /// `Scp3114Ragdoll.Network_disguiseRole`, set on creation for SCP-3114's own ragdoll.
    pub disguise_role: Option<i8>,
}

struct TrackedRagdoll {
    info: RagdollInfo,
    start_relative: RelativePosition,
    start_relative_rotation: [f32; 4],
    flamingo_revival: Option<FlamingoRevival>,
}

/// `Scp1507Ragdoll` tracks the latest eligible vocalization, not just the death time.
struct FlamingoRevival {
    progress: f32,
    last_reset: f64,
    already_revived: bool,
    /// Behaviour index and stock SyncVar indices for progress, prior revival, and timestamp.
    wire: Option<(usize, [usize; 3])>,
}

impl FlamingoRevival {
    fn vocalize(&mut self, now: f64, alpha: bool, distance_squared: f32) -> bool {
        if self.already_revived
            || now - self.last_reset > 12.0
            || !distance_squared.is_finite()
            || distance_squared > 15.0
        {
            return false;
        }
        let increment = 1.0 / 12.0;
        self.last_reset = now;
        self.progress += if alpha { increment * 2.0 } else { increment };
        true
    }

    fn sync(&self, object: &mut sl_net::world::NetObject) {
        let Some((component, [progress, already_revived, last_reset])) = self.wire else {
            return;
        };
        let Some(component) = object.components.get_mut(component) else {
            return;
        };
        let state = component.state_mut();
        state
            .sync_vars
            .set(progress, self.progress.to_le_bytes().to_vec());
        state
            .sync_vars
            .set(already_revived, vec![self.already_revived as u8]);
        state
            .sync_vars
            .set(last_reset, self.last_reset.to_le_bytes().to_vec());
    }
}

/// Ragdoll prefabs by role.
#[derive(Default)]
pub struct Ragdolls {
    by_role: HashMap<i8, (ObjectTemplate, RagdollPrefabData)>,
    /// `RagdollSerialGenerator`.
    last_serial: u16,
    /// Spawned ragdolls by net id.
    alive: HashMap<u32, TrackedRagdoll>,
}

impl Ragdolls {
    pub fn new(roles: &[HumanRoleData], templates: &Templates) -> Self {
        let mut by_role = HashMap::new();
        for r in roles {
            let Some(data) = base_role(roles, r.role).and_then(|b| b.ragdoll.clone()) else {
                continue;
            };
            if let Some(t) = templates.prefabs.values().find(|t| t.object == data.object) {
                by_role.insert(r.role as i8, (t.clone(), data));
            }
        }
        Self {
            by_role,
            last_serial: 0,
            alive: HashMap::new(),
        }
    }

    fn next_serial(&mut self) -> u16 {
        self.last_serial = if self.last_serial == u16::MAX {
            1
        } else {
            self.last_serial + 1
        };
        self.last_serial
    }

    /// The prefab of a role's ragdoll, when extracted.
    pub fn prefab(&self, role: i8) -> Option<&(ObjectTemplate, RagdollPrefabData)> {
        self.by_role.get(&role)
    }

    pub fn info(&self, net_id: u32) -> Option<&RagdollInfo> {
        self.alive.get(&net_id).map(|ragdoll| &ragdoll.info)
    }

    pub fn infos(&self) -> impl Iterator<Item = (u32, &RagdollInfo)> {
        self.alive.iter().map(|(&id, ragdoll)| (id, &ragdoll.info))
    }

    /// `RagdollManager.OnRemovedRagdoll`: forget a destroyed ragdoll.
    pub fn forget(&mut self, net_id: u32) -> bool {
        self.alive.remove(&net_id).is_some()
    }

    /// `ServerSpawnRagdoll`: the prefab with `RagdollData` set, spawned for everyone.
    pub fn spawn(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        waypoints: &Waypoints,
        dead: &DeadPlayer,
        kill: &DamageHandler,
        now: f64,
    ) -> Option<u32> {
        self.spawn_with_unit_name(world, server, waypoints, dead, kill, now, 0, None, false)
    }

    /// `ServerSpawnRagdoll` with the owner's `UnitNameId` and, for SCP-3114's own ragdoll,
    /// the `Network_disguiseRole` SyncVar (`Scp3114Ragdoll.ServerOnRagdollCreated`).
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_with_unit_name(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        waypoints: &Waypoints,
        dead: &DeadPlayer,
        kill: &DamageHandler,
        now: f64,
        unit_name_id: u8,
        disguise_role: Option<i8>,
        flamingo_already_revived: bool,
    ) -> Option<u32> {
        let data = self.by_role.get(&dead.role)?.1.clone();
        let position = add(dead.position, data.local_position);
        let rotation = multiply(yaw_rotation(dead.yaw), data.local_rotation);
        self.spawn_at_with_revival(
            world,
            server,
            waypoints,
            SpawnRagdoll {
                role: dead.role,
                nickname: &dead.nickname,
                handler: kill,
                velocity: dead.velocity,
                position,
                rotation,
                scale: data.local_scale,
                owner_player_id: dead.player_id,
                unit_name_id,
                disguise_role,
            },
            now,
            flamingo_already_revived,
        )
    }

    /// `RagdollManager.ServerCreateRagdoll`: a ragdoll of `role` at an explicit world pose
    /// (the starting ragdolls of `Scp3114InitialRagdollSpawner`).
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_at(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        waypoints: &Waypoints,
        spawn: SpawnRagdoll<'_>,
        now: f64,
    ) -> Option<u32> {
        self.spawn_at_with_revival(world, server, waypoints, spawn, now, false)
    }

    fn spawn_at_with_revival(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        waypoints: &Waypoints,
        spawn: SpawnRagdoll<'_>,
        now: f64,
        flamingo_already_revived: bool,
    ) -> Option<u32> {
        let (template, data) = self.by_role.get(&spawn.role)?.clone();
        let serial = self.next_serial();
        let relative = waypoints.relative(spawn.position);
        if relative.out_of_range {
            return None;
        }
        let scale = if spawn.scale == [0.0; 3] {
            data.local_scale
        } else {
            spawn.scale
        };
        let relative_rotation = waypoints.relative_rotation(relative.waypoint, spawn.rotation);
        let bytes = ragdoll_data(
            &relative,
            relative_rotation,
            scale,
            spawn.role,
            spawn.nickname,
            spawn.handler,
            spawn.velocity,
            now,
            serial,
            spawn.owner_player_id,
        );
        let mut object = instantiate(&template);
        // OnSyncDataChanged places the ragdoll before it is spawned.
        object.position = waypoints.world(&relative);
        object.rotation = spawn.rotation;
        object.scale = scale;
        let state = object.components.first_mut()?.state_mut();
        state.sync_vars.set(0, bytes);
        // Scp3114Ragdoll._disguiseRole (the second SyncVar, after Info).
        if let Some(disguise) = spawn.disguise_role
            && let Some(index) = template
                .behaviours
                .first()
                .and_then(|b| b.sync_var_index("_disguiseRole"))
        {
            object.components[0]
                .state_mut()
                .sync_vars
                .set(index, vec![disguise as u8]);
        }
        let flamingo_revival = template
            .behaviour_index("PlayerRoles.PlayableScps.Scp1507.Scp1507Ragdoll")
            .map(|component| {
                let wire = (|| {
                    let behaviour = template.behaviours.get(component)?;
                    Some((
                        component,
                        [
                            behaviour.sync_var_index("_revivalProgress")?,
                            behaviour.sync_var_index("_hasAlreadyRevived")?,
                            behaviour.sync_var_index("_lastResetTime")?,
                        ],
                    ))
                })();
                FlamingoRevival {
                    progress: 0.0,
                    last_reset: now,
                    already_revived: flamingo_already_revived,
                    wire,
                }
            });
        if let Some(revival) = &flamingo_revival {
            revival.sync(&mut object);
        }
        let net_id = world.spawn(server, object, None, now);
        self.alive.insert(
            net_id,
            TrackedRagdoll {
                info: RagdollInfo {
                    role: spawn.role,
                    nickname: spawn.nickname.to_owned(),
                    handler: spawn.handler.clone(),
                    position: spawn.position,
                    rotation: spawn.rotation,
                    scale,
                    creation_time: now,
                    serial,
                    owner_player_id: spawn.owner_player_id,
                    unit_name_id: spawn.unit_name_id,
                    disguise_role: spawn.disguise_role,
                },
                start_relative: relative,
                start_relative_rotation: relative_rotation,
                flamingo_revival,
            },
        );
        Some(net_id)
    }

    /// Return whether a valid vocalization reached full progress. The server has
    /// the moving waypoint's start pose, not the client's linked ragdoll bones.
    pub fn vocalize_flamingo(
        &mut self,
        net_id: u32,
        now: f64,
        alpha: bool,
        vocalizer: [f32; 3],
        waypoints: &Waypoints,
        world: &mut World,
    ) -> bool {
        let Some(ragdoll) = self.alive.get_mut(&net_id) else {
            return false;
        };
        let Some(state) = ragdoll.flamingo_revival.as_mut() else {
            return false;
        };
        let Some(object) = world.get_mut(net_id) else {
            return false;
        };
        let distance_squared =
            crate::geometry::sqr_distance(vocalizer, waypoints.world(&ragdoll.start_relative));
        if !state.vocalize(now, alpha, distance_squared) {
            return false;
        }
        state.sync(object);
        state.progress >= 1.0
    }

    /// `Scp3114RagdollToBonesConverter.ServerConvertNew`: rewrite `NetworkInfo` with the
    /// SkinSteal handler wrapping the previous one, keeping role, pose, nickname and
    /// creation time. The SyncVar goes to every observer; late joiners get it on spawn.
    pub fn convert_to_bones(
        &mut self,
        world: &mut World,
        _waypoints: &Waypoints,
        net_id: u32,
    ) -> Option<()> {
        let ragdoll = self.alive.get_mut(&net_id)?;
        let info = &mut ragdoll.info;
        let wrapped = DamageHandler::scp3114_ragdoll(&info.handler, false);
        info.handler = wrapped;
        // The native converter reuses StartRelativePosition and StartRelativeRotation.
        // Resolving the old world pose again would move the start frame when the cabin moves.
        let bytes = ragdoll_data(
            &ragdoll.start_relative,
            ragdoll.start_relative_rotation,
            info.scale,
            info.role,
            &info.nickname,
            &info.handler,
            [0.0; 3],
            info.creation_time,
            info.serial,
            info.owner_player_id,
        );
        let object = world.get_mut(net_id)?;
        object
            .components
            .first_mut()?
            .state_mut()
            .sync_vars
            .set(0, bytes);
        Some(())
    }
}

/// The inputs of `Ragdolls::spawn_at` (`RagdollData` plus the server-side extras).
pub struct SpawnRagdoll<'a> {
    pub role: i8,
    pub nickname: &'a str,
    pub handler: &'a DamageHandler,
    /// The victim's velocity, serialized into the handler (`StartVelocity`).
    pub velocity: [f32; 3],
    pub position: [f32; 3],
    pub rotation: [f32; 4],
    /// `[0.0; 3]` takes the prefab's scale (`RagdollManager.GetDefaultScale`).
    pub scale: [f32; 3],
    pub owner_player_id: i32,
    pub unit_name_id: u8,
    pub disguise_role: Option<i8>,
}

/// `RagdollDataReaderWriter.WriteRagdollData`.
#[allow(clippy::too_many_arguments)]
fn ragdoll_data(
    relative: &crate::waypoints::RelativePosition,
    rotation: [f32; 4],
    scale: [f32; 3],
    role: i8,
    nickname: &str,
    handler: &DamageHandler,
    velocity: [f32; 3],
    creation_time: f64,
    serial: u16,
    owner_player_id: i32,
) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_u8(role as u8).write_string(Some(nickname));
    handler.write_handler(&mut w, velocity);
    relative.write(&mut w);
    // LowPrecisionQuaternion in the start waypoint's frame (world axes for NetIdWaypoints).
    crate::geometry::write_low_precision_quaternion(&mut w, rotation);
    w.write_vector3(scale)
        .write_f64(creation_time)
        .write_u16(serial);
    write_player_id(&mut w, owner_player_id);
    w.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flamingo_revival_renews_the_window_and_rejects_revived_lives() {
        let mut revival = FlamingoRevival {
            progress: 0.0,
            last_reset: 0.0,
            already_revived: false,
            wire: None,
        };
        assert!(!revival.vocalize(1.0, true, 15.01));
        assert_eq!(revival.last_reset, 0.0);
        for now in [5.0, 10.0, 15.0, 20.0, 25.0, 30.0] {
            assert!(revival.vocalize(now, true, 15.0));
            assert_eq!(revival.last_reset, now);
        }
        assert!(revival.progress >= 1.0);
        assert!(!revival.vocalize(42.01, true, 1.0));
        assert_eq!(revival.last_reset, 30.0);
        revival.already_revived = true;
        assert!(!revival.vocalize(31.0, true, 1.0));
        assert_eq!(revival.last_reset, 30.0);
    }

    #[test]
    fn ragdoll_wire_pose_preserves_the_original_movable_anchor_through_bones_conversion() {
        use mirror_proto::NetworkReader;
        use mirror_proto::component::{ComponentState, SyncVars};
        use sl_proto::templates::BehaviourTemplate;

        let mut world = World::new();
        let mut server = MirrorServer::new(sl_net::ServerConfig::default());
        let mut waypoints = Waypoints::from_net_ids(vec![(5, [0.0; 3])]);
        waypoints.set_movable(1, [10.0, 0.0, 0.0], yaw_rotation(90.0), [0.0; 3], [5.0; 3]);
        let mut ragdolls = Ragdolls::default();
        ragdolls.by_role.insert(
            role::CLASS_D,
            (
                ObjectTemplate {
                    scene_id: 0,
                    asset_id: 1,
                    server_only: false,
                    object: "Ragdoll".into(),
                    local_scale: [1.0; 3],
                    local_position: [0.0; 3],
                    local_rotation: yaw_rotation(0.0),
                    net_id_waypoint: false,
                    colliders: vec![],
                    behaviours: vec![BehaviourTemplate {
                        script: "BasicRagdoll".into(),
                        path: "Ragdoll".into(),
                        enabled: true,
                        state: ComponentState::new(SyncVars::new(vec![1], vec![vec![]]), 0),
                        custom_serialize: None,
                        unset: vec![],
                        sync_vars: vec![("Info".into(), "RagdollData".into())],
                        effects: vec![],
                        settings: HashMap::new(),
                        door: None,
                        blast: None,
                        elevator: None,
                        airlock: None,
                        decontamination: vec![],
                    }],
                },
                RagdollPrefabData {
                    script: "BasicRagdoll".into(),
                    object: "Ragdoll".into(),
                    local_position: [0.0; 3],
                    local_rotation: yaw_rotation(0.0),
                    local_scale: [1.0; 3],
                },
            ),
        );
        let dead = DeadPlayer {
            conn: 1,
            player_id: 1,
            role: role::CLASS_D,
            nickname: "D".into(),
            position: [10.0, 0.0, 1.0],
            yaw: 110.0,
            velocity: [0.0; 3],
        };
        let id = ragdolls
            .spawn(
                &mut world,
                &mut server,
                &waypoints,
                &dead,
                &DamageHandler::universal(100.0, 0),
                1.0,
            )
            .unwrap();

        let read_pose = |world: &World, ragdolls: &Ragdolls| {
            let swap = world.get(id).unwrap().components[0]
                .state()
                .sync_vars
                .get(0);
            let mut prefix = NetworkWriter::new();
            let info = ragdolls.info(id).unwrap();
            prefix
                .write_u8(dead.role as u8)
                .write_string(Some(&dead.nickname));
            info.handler.write_handler(&mut prefix, dead.velocity);
            assert!(swap.starts_with(prefix.as_bytes()));
            let mut wire = NetworkReader::new(&swap[prefix.as_bytes().len()..]);
            let relative = RelativePosition::read(&mut wire).unwrap();
            let rotation = crate::geometry::read_low_precision_quaternion(&mut wire).unwrap();
            (relative, rotation)
        };
        let (relative, rotation) = read_pose(&world, &ragdolls);
        assert_eq!(relative, waypoints.relative(dead.position));
        assert_eq!(relative.waypoint, 1);
        assert!((crate::geometry::yaw_of(rotation) - 20.0).abs() < 0.5);
        assert!(
            (waypoints.world_yaw(relative.waypoint, crate::geometry::yaw_of(rotation)) - 110.0)
                .abs()
                < 0.5
        );
        assert_eq!(world.get(id).unwrap().rotation, yaw_rotation(dead.yaw));

        waypoints.set_movable(
            1,
            [10.0, 30.0, 0.0],
            yaw_rotation(180.0),
            [0.0; 3],
            [5.0; 3],
        );
        assert_ne!(waypoints.relative(dead.position).waypoint, 1);
        ragdolls
            .convert_to_bones(&mut world, &waypoints, id)
            .unwrap();
        assert_eq!(read_pose(&world, &ragdolls), (relative, rotation));
    }

    #[test]
    fn scp049_handler_includes_base_translation_before_subtype() {
        let handler = DamageHandler::scp049(
            Attacker {
                net_id: 9,
                player_id: 2,
                nickname: String::new(),
                role: role::SCP_049,
                unit_name_id: 0,
            },
            1.0,
            scp049_attack::SCP049_2,
        );
        let mut writer = NetworkWriter::new();
        handler.write_handler(&mut writer, [0.0; 3]);
        assert_eq!(
            writer.as_bytes(),
            &[
                SCP049_DAMAGE_HANDLER,
                0,
                0,
                0,
                0,
                0,
                0,
                2,
                0,
                scp049_attack::SCP049_2
            ]
        );
    }

    #[test]
    fn cassie_human_attacker_uses_the_vanilla_team_lines() {
        let mut handler = DamageHandler {
            attacker: Some(Attacker {
                net_id: 1,
                player_id: 1,
                nickname: String::new(),
                role: crate::roles::role::CLASS_D,
                unit_name_id: 0,
            }),
            damage: 1.0,
            kind: Kind::Explosion {
                force: [0.0; 3],
                explosion_type: 0,
            },
        };
        for (role, expected, subtitle) in [
            (
                crate::roles::role::CLASS_D,
                "CONTAINEDSUCCESSFULLY BY CLASSD PERSONNEL",
                crate::subtitles::ty::CONTAINED_BY_CLASS_D,
            ),
            (
                crate::roles::role::SCIENTIST,
                "CONTAINEDSUCCESSFULLY BY SCIENCE PERSONNEL",
                crate::subtitles::ty::CONTAINED_BY_SCIENTIST,
            ),
            (
                crate::roles::role::CHAOS_CONSCRIPT,
                "CONTAINEDSUCCESSFULLY BY CHAOSINSURGENCY",
                crate::subtitles::ty::CONTAINED_BY_CHAOS,
            ),
        ] {
            handler.attacker.as_mut().unwrap().role = role;
            assert_eq!(handler.cassie_human_attacker(), Some((expected, subtitle)));
        }
        handler.attacker.as_mut().unwrap().role = crate::roles::role::CLASS_D;
        handler.kind = Kind::MicroHid {
            firing_mode: micro_hid_firing_mode::PRIMARY_FIRE,
            disintegrate: false,
        };
        assert_eq!(
            handler.cassie_human_attacker(),
            Some((
                "CONTAINEDSUCCESSFULLY BY CLASSD PERSONNEL",
                crate::subtitles::ty::CONTAINED_BY_CLASS_D
            ))
        );
        handler.kind = Kind::Scp049 {
            attack_type: scp049_attack::INSTAKILL,
        };
        assert_eq!(handler.cassie_human_attacker(), None);
        handler.attacker.as_mut().unwrap().role = crate::roles::role::NTF_PRIVATE;
        assert_eq!(handler.cassie_human_attacker(), None);
    }

    #[test]
    fn warhead_death_screen_uses_its_own_handler_without_translation_or_attacker() {
        let handler = DamageHandler {
            attacker: None,
            damage: KILL,
            kind: Kind::Warhead,
        };
        let mut w = NetworkWriter::new();
        handler.write_death_screen(&mut w, [1.0, -2.0, 0.5]);
        assert_eq!(
            w.as_bytes(),
            &[
                SPAWN_REASON_OTHER,
                0,
                0,
                0,
                0,
                WARHEAD_DAMAGE_HANDLER,
                100,
                0,
                0,
                0,
                50,
                0
            ]
        );
    }

    #[test]
    fn scp3114_handler_serializes_subtype_starting_and_the_wrapped_handler() {
        let attacker = Attacker {
            net_id: 9,
            player_id: 2,
            nickname: "bones".into(),
            role: role::SCP_3114,
            unit_name_id: 0,
        };
        // Slap: id 14, velocity, attacker, subtype 0, starting false.
        let slap = DamageHandler::scp3114(attacker.clone(), 20.0, scp3114_handler::SLAP);
        let mut w = NetworkWriter::new();
        slap.write_handler(&mut w, [0.0; 3]);
        assert_eq!(
            w.as_bytes(),
            &[SCP3114_DAMAGE_HANDLER, 0, 0, 0, 0, 0, 0, 2, 0, 0]
        );
        // The starting ragdoll handler: Slap + starting, no attacker (player id 0).
        let starting = DamageHandler::scp3114_ragdoll(&slap, true);
        let mut w = NetworkWriter::new();
        starting.write_handler(&mut w, [0.0; 3]);
        assert_eq!(
            w.as_bytes(),
            &[SCP3114_DAMAGE_HANDLER, 0, 0, 0, 0, 0, 0, 0, 0, 1]
        );
        // SkinSteal wraps the previous handler and inherits its starting flag.
        let stolen = DamageHandler::scp3114_ragdoll(&starting, false);
        assert!(stolen.is_skin_steal());
        let mut w = NetworkWriter::new();
        stolen.write_handler(&mut w, [0.0; 3]);
        let mut expected = vec![SCP3114_DAMAGE_HANDLER, 0, 0, 0, 0, 0, 0, 0];
        expected.extend([scp3114_handler::SKIN_STEAL, 1]);
        expected.extend([SCP3114_DAMAGE_HANDLER, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!(w.as_bytes(), expected);
        // A normal death handler wrapped keeps its own bytes.
        let firearm = shot(Hitbox::Body, 30.0);
        let wrapped = DamageHandler::scp3114_ragdoll(&firearm, false);
        assert!(!matches!(
            wrapped.kind,
            Kind::Scp3114 {
                starting_ragdoll: true,
                ..
            }
        ));
        let mut w = NetworkWriter::new();
        wrapped.write_handler(&mut w, [0.0; 3]);
        let mut expected = vec![SCP3114_DAMAGE_HANDLER, 0, 0, 0, 0, 0, 0, 0];
        expected.extend([scp3114_handler::SKIN_STEAL, 0]);
        let mut inner = NetworkWriter::new();
        firearm.write_handler(&mut inner, [0.0; 3]);
        expected.extend(inner.as_bytes());
        assert_eq!(w.as_bytes(), expected);
    }

    #[test]
    fn death_screen_and_handler() {
        let kill = DamageHandler::scp_kill(
            Attacker {
                net_id: 9,
                player_id: 2,
                nickname: "a".into(),
                role: 0,
                unit_name_id: 0,
            },
            translation::SCP173,
        );
        let mut w = NetworkWriter::new();
        kill.write_death_screen(&mut w, [0.0; 3]);
        assert_eq!(w.as_bytes(), &[1, 9, 0, 0, 0, 2, 0, b'a', 0]);
        let mut w = NetworkWriter::new();
        kill.write_handler(&mut w, [1.0, -3.0, 0.005]);
        assert_eq!(w.as_bytes(), &[4, 100, 0, 0, 0, 0, 0, 2, 16]);
        let mut w = NetworkWriter::new();
        write_hitmarker(&mut w, 1.0);
        assert_eq!(w.as_bytes(), &[100, 1, 1, 0, 0, 0]);
    }

    #[test]
    fn marshmallow_handler_uses_constructor_22_and_writes_no_extra_data() {
        let handler = DamageHandler {
            attacker: Some(Attacker {
                net_id: 9,
                player_id: 2,
                nickname: "m".into(),
                role: role::CLASS_D,
                unit_name_id: 0,
            }),
            damage: 90.0,
            kind: Kind::Marshmallow,
        };
        assert!(handler.ignores_friendly_fire_detector());
        let mut w = NetworkWriter::new();
        handler.write_handler(&mut w, [0.0; 3]);
        // Id 22, three i16 velocity bytes, RecyclablePlayerId 2; no handler-specific bytes.
        assert_eq!(
            w.as_bytes(),
            &[MARSHMALLOW_DAMAGE_HANDLER, 0, 0, 0, 0, 0, 0, 2]
        );
    }

    #[test]
    fn recontainment_handler_is_id_zero_with_only_the_attacker() {
        let handler = DamageHandler::recontainment(Some(Attacker {
            net_id: 9,
            player_id: 2,
            nickname: "glass breaker".into(),
            role: role::CLASS_D,
            unit_name_id: 0,
        }));
        assert_eq!(handler.damage, -1.0);
        let mut w = NetworkWriter::new();
        handler.write_handler(&mut w, [0.0; 3]);
        assert_eq!(
            w.as_bytes(),
            &[RECONTAINMENT_DAMAGE_HANDLER, 0, 0, 0, 0, 0, 0, 2]
        );
        // Without a footprint the game switches to UniversalDamageHandler(-1, Recontained).
        let universal = DamageHandler::recontainment(None);
        let mut w = NetworkWriter::new();
        universal.write_handler(&mut w, [0.0; 3]);
        assert_eq!(
            w.as_bytes(),
            &[
                UNIVERSAL_DAMAGE_HANDLER,
                0,
                0,
                0,
                0,
                0,
                0,
                translation::RECONTAINED
            ]
        );
    }

    #[test]
    fn scp939_lunge_secondary_writes_the_hit_position_as_a_relative_position() {
        // Scp939DamageHandler.WriteAdditionalData: the type byte, then _hitPos as a
        // RelativePosition (waypoint + 3 x i16), NOT a Vector3. A 12-byte Vector3 here
        // desyncs every reader of the ragdoll (BasicRagdoll.Start -> ReadRagdollData).
        let handler = DamageHandler::scp939(
            Attacker {
                net_id: 9,
                player_id: 2,
                nickname: "dog".into(),
                role: role::SCP_939,
                unit_name_id: 0,
            },
            30.0,
            scp939_damage::LUNGE_SECONDARY,
            RelativePosition {
                waypoint: 32,
                x: 256,
                y: 512,
                z: -128,
                out_of_range: false,
            },
            90.0,
        );
        let mut w = NetworkWriter::new();
        handler.write_handler(&mut w, [0.0; 3]);
        // Id 13, velocity (3 x i16 = 0), attacker id 2, type 16, waypoint 32, x/y/z.
        assert_eq!(
            w.as_bytes(),
            &[13, 0, 0, 0, 0, 0, 0, 2, 16, 32, 0, 1, 0, 2, 128, 255]
        );
        // The client reads it back exactly (ReadRagdollData's ReadAdditionalData path).
        let mut r = mirror_proto::NetworkReader::new(w.as_bytes());
        assert_eq!(r.read_u8().unwrap(), SCP939_DAMAGE_HANDLER);
        r.read_i16().unwrap();
        r.read_i16().unwrap();
        r.read_i16().unwrap();
        assert_eq!(crate::fpc::read_player_id(&mut r).unwrap(), 2);
        assert_eq!(r.read_u8().unwrap(), scp939_damage::LUNGE_SECONDARY);
        let hit = RelativePosition::read(&mut r).unwrap();
        assert_eq!(hit.waypoint, 32);
        assert_eq!((hit.x, hit.y, hit.z), (256, 512, -128));
        assert_eq!(
            r.remaining(),
            0,
            "no unread bytes: the ragdoll reader stays aligned"
        );
        // The claw carries no extra animation data.
        let damage_type = scp939_damage::CLAW;
        let handler = DamageHandler::scp939(
            Attacker {
                net_id: 9,
                player_id: 2,
                nickname: "dog".into(),
                role: role::SCP_939,
                unit_name_id: 0,
            },
            40.0,
            damage_type,
            RelativePosition::NONE,
            90.0,
        );
        let mut w = NetworkWriter::new();
        handler.write_handler(&mut w, [0.0; 3]);
        assert_eq!(w.as_bytes(), &[13, 0, 0, 0, 0, 0, 0, 2, damage_type]);
    }

    #[test]
    fn scp939_pb2_direct_lunge_preserves_world_yaw_animation_data() {
        for (yaw, expected) in [
            (0.0, 0),
            (90.0, 63),
            (180.0, 127),
            (270.0, 191),
            (360.0, 0),
            (-90.0, 191),
            (450.0, 63),
        ] {
            let handler = DamageHandler::scp939(
                Attacker {
                    net_id: 9,
                    player_id: 2,
                    nickname: "dog".into(),
                    role: role::SCP_939,
                    unit_name_id: 0,
                },
                40.0,
                scp939_damage::LUNGE_TARGET,
                RelativePosition::NONE,
                yaw,
            );
            let mut w = NetworkWriter::new();
            handler.write_handler(&mut w, [0.0; 3]);
            let mut reader = mirror_proto::NetworkReader::new(w.as_bytes());
            assert_eq!(reader.read_u8().unwrap(), SCP939_DAMAGE_HANDLER);
            for _ in 0..3 {
                reader.read_i16().unwrap();
            }
            assert_eq!(crate::fpc::read_player_id(&mut reader).unwrap(), 2);
            assert_eq!(reader.read_u8().unwrap(), scp939_damage::LUNGE_TARGET);
            assert_eq!(reader.read_u8().unwrap(), expected);
            assert_eq!(reader.remaining(), 0);
        }
    }

    #[test]
    fn scp939_lunge_secondary_velocity_points_away_from_the_hit() {
        let waypoints = Waypoints::from_net_ids(vec![(100, [10.0, 0.0, 0.0])]);
        let handler = DamageHandler::scp939(
            Attacker {
                net_id: 9,
                player_id: 2,
                nickname: "dog".into(),
                role: role::SCP_939,
                unit_name_id: 0,
            },
            30.0,
            scp939_damage::LUNGE_SECONDARY,
            waypoints.relative([10.0, 0.0, 0.0]),
            0.0,
        );
        // The ragdoll at (10, 0, 5): away from the hit on +z, y forced to 3.5, length 5.5.
        let v = handler
            .scp939_velocity([10.0, 0.0, 5.0], &waypoints)
            .expect("secondary velocity");
        assert!(v[0].abs() < 1e-4);
        assert!((v[1] - 3.5 / (3.5f32.hypot(5.0)) * 5.5).abs() < 1e-3);
        assert!(v[2] > 0.0);
        assert!((crate::geometry::length(v) - 5.5).abs() < 1e-3);
    }

    #[test]
    fn damage_modifier_effects_scale_the_handler_after_armor() {
        let enemy = Victim {
            role: role::CLASS_D,
            is_attacker: false,
            enemy: true,
            role_armor: None,
            body_armor: None,
            damage_multiplier: 1.0,
        };
        let mut hp = Health {
            health: 100.0,
            max_health: 100.0,
            ..Default::default()
        };
        let reduced = Victim {
            damage_multiplier: 0.9,
            ..enemy
        };
        let mut h = shot(Hitbox::Body, 20.0);
        apply_damage(&mut h, &mut hp, &reduced, 0.0);
        assert!((h.damage - 18.0).abs() < 1e-4);
        // The vest first, then the modifier (the caller passes 1.0 for a headshot because
        // `BodyshotReduction` does not cover it).
        let armoured = Victim {
            body_armor: Some((50, 50)),
            damage_multiplier: 0.9,
            ..enemy
        };
        let mut hp = Health {
            health: 100.0,
            max_health: 100.0,
            ..Default::default()
        };
        let mut h = shot(Hitbox::Body, 20.0);
        apply_damage(&mut h, &mut hp, &armoured, 0.0);
        assert!((h.damage - armored(50, 20.0, 45) * 0.9).abs() < 1e-4);
    }

    #[test]
    fn tesla_cassie_override_is_server_side_only() {
        use crate::subtitles::ty;

        let tesla = DamageHandler::universal_with_cassie(
            200.0,
            translation::TESLA,
            CassieDeathOverride {
                announcement: cassie_death::TESLA_ANNOUNCEMENT,
                subtitle: ty::TERMINATED_BY_SECURITY_SYSTEM,
            },
        );
        let mut w = NetworkWriter::new();
        tesla.write_handler(&mut w, [0.0, 0.0, 0.0]);
        assert_eq!(w.as_bytes(), &[3, 0, 0, 0, 0, 0, 0, 13]);
        assert_eq!(
            tesla.kind,
            Kind::Universal {
                translation: translation::TESLA,
                cassie: Some(CassieDeathOverride {
                    announcement: cassie_death::TESLA_ANNOUNCEMENT,
                    subtitle: ty::TERMINATED_BY_SECURITY_SYSTEM,
                }),
            }
        );
    }

    #[test]
    fn universal_handler_has_no_attacker() {
        let melt = DamageHandler::universal(10.0, translation::DECONTAMINATION);
        let mut w = NetworkWriter::new();
        melt.write_handler(&mut w, [0.0, 1.0, 0.0]);
        // Id, the velocity in cm/s, the translation; no attacker footprint.
        assert_eq!(w.as_bytes(), &[3, 0, 0, 100, 0, 0, 0, 8]);
        // SpectatorSpawnReason.Other, no killer net id, then the handler.
        let mut w = NetworkWriter::new();
        melt.write_death_screen(&mut w, [0.0; 3]);
        assert_eq!(w.as_bytes(), &[2, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 8]);
        // Not an attacker's handler: no friendly fire scaling.
        let mut hp = Health {
            health: 100.0,
            max_health: 100.0,
            ..Default::default()
        };
        let mut melt = melt;
        let anyone = Victim {
            role: role::CLASS_D,
            is_attacker: false,
            enemy: false,
            role_armor: None,
            body_armor: Some((50, 50)),
            damage_multiplier: 1.0,
        };
        assert_eq!(
            apply_damage(&mut melt, &mut hp, &anyone, 0.0),
            Outcome::Damaged {
                health: 10.0,
                hume_shield: 0.0
            }
        );
    }

    fn shot(hitbox: Hitbox, damage: f32) -> DamageHandler {
        DamageHandler {
            attacker: Some(Attacker {
                net_id: 9,
                player_id: 2,
                nickname: "a".into(),
                role: 15,
                unit_name_id: 0,
            }),
            damage,
            kind: Kind::Firearm {
                weapon: 23,
                ammo: 29,
                hitbox,
                direction: [0, 127],
                penetration: 0.45,
                use_hitbox_multipliers: true,
            },
        }
    }

    #[test]
    fn firearm_damage() {
        let enemy = Victim {
            role: role::CLASS_D,
            is_attacker: false,
            enemy: true,
            role_armor: None,
            body_armor: None,
            damage_multiplier: 1.0,
        };
        let mut hp = Health {
            health: 100.0,
            max_health: 100.0,
            hume_shield: 0.0,
            ..Default::default()
        };
        // A headshot doubles.
        let mut h = shot(Hitbox::Headshot, 20.0);
        assert_eq!(
            apply_damage(&mut h, &mut hp, &enemy, 0.0),
            Outcome::Damaged {
                health: 40.0,
                hume_shield: 0.0
            }
        );
        // A vest of 30 with 45% penetration: 20 * (1 - 0.3 * 0.55).
        let vested = Victim {
            body_armor: Some((50, 30)),
            ..enemy
        };
        let mut h = shot(Hitbox::Body, 20.0);
        apply_damage(&mut h, &mut hp, &vested, 0.0);
        assert!((h.damage - 16.7).abs() < 1e-4);
        // Friendly fire is off by default.
        let friend = Victim {
            enemy: false,
            ..enemy
        };
        assert_eq!(
            apply_damage(&mut shot(Hitbox::Body, 20.0), &mut hp, &friend, 0.0),
            Outcome::Nothing
        );
        // SCP-173: the hume shield first, armor 100 lets the penetration through.
        let mut scp = Health {
            health: 4500.0,
            max_health: 4500.0,
            hume_shield: 10.0,
            ..Default::default()
        };
        let armored_scp = Victim {
            role: role::SCP_173,
            role_armor: Some(100),
            ..enemy
        };
        let mut h = shot(Hitbox::Body, 30.0);
        let out = apply_damage(&mut h, &mut scp, &armored_scp, 0.0);
        // 10 to the shield, 20 * 0.45 = 9 to health.
        assert_eq!(scp.hume_shield, 0.0);
        assert!((scp.health - 4491.0).abs() < 1e-3, "{out:?} {scp:?}");
        // Out of health.
        let mut low = Health {
            health: 10.0,
            max_health: 100.0,
            hume_shield: 0.0,
            ..Default::default()
        };
        assert_eq!(
            apply_damage(&mut shot(Hitbox::Body, 20.0), &mut low, &enemy, 0.0),
            Outcome::Death
        );
        // AHP takes 70% of the damage until it runs out, before the hume shield.
        let mut covered = Health {
            health: 100.0,
            max_health: 100.0,
            ..Default::default()
        };
        covered.ahp.add(40.0);
        assert_eq!(
            apply_damage(&mut shot(Hitbox::Body, 20.0), &mut covered, &enemy, 0.0),
            Outcome::Damaged {
                health: 6.0,
                hume_shield: 0.0
            }
        );
        assert!((covered.ahp.value() - 26.0).abs() < 1e-4);
        covered.ahp.update(10.0);
        assert!((covered.ahp.value() - 14.0).abs() < 1e-4);
        covered.ahp.update(20.0);
        assert!(!covered.ahp.is_active());
        let mut w = NetworkWriter::new();
        shot(Hitbox::Headshot, 1.0).write_handler(&mut w, [0.0; 3]);
        assert_eq!(w.as_bytes(), &[1, 0, 0, 0, 0, 0, 0, 2, 23, 29, 2, 0, 127]);
    }

    #[test]
    fn custom_reason_firearm_and_special_weapon_handlers() {
        let attacker = Attacker {
            net_id: 9,
            player_id: 2,
            nickname: "a".into(),
            role: role::FACILITY_GUARD,
            unit_name_id: 0,
        };
        let scp127 = DamageHandler {
            attacker: Some(attacker.clone()),
            damage: 25.0,
            kind: Kind::CustomReasonFirearm {
                translation: translation::SCP127_BULLETS,
                weapon: 62,
                ammo: -1,
                hitbox: Hitbox::Headshot,
                direction: [0, 127],
                penetration: 0.65,
                use_hitbox_multipliers: true,
            },
        };
        let mut w = NetworkWriter::new();
        scp127.write_handler(&mut w, [0.0; 3]);
        // CustomReasonFirearmDamageHandler writes _translationId BEFORE StartVelocity!
        assert_eq!(
            w.as_bytes(),
            &[
                18,
                translation::SCP127_BULLETS,
                0,
                0,
                0,
                0,
                0,
                0,
                2,
                62,
                255,
                2,
                0,
                127
            ]
        );
        let zombie = Victim {
            role: role::SCP_049_2,
            is_attacker: false,
            enemy: true,
            role_armor: None,
            body_armor: None,
            damage_multiplier: 1.0,
        };
        let mut stats = Health {
            health: 400.0,
            max_health: 400.0,
            hume_shield: 100.0,
            ..Default::default()
        };
        stats.ahp.add(75.0);
        // Jailbird: 4x against zombie (50 -> 200) and bypasses AHP + HumeShield completely!
        let mut jb = DamageHandler {
            attacker: Some(attacker.clone()),
            damage: 50.0,
            kind: Kind::Jailbird {
                move_direction: [0.0, 0.0, 1.0],
            },
        };
        assert_eq!(
            apply_damage(&mut jb, &mut stats, &zombie, 0.0),
            Outcome::Damaged {
                health: 200.0,
                hume_shield: 0.0
            }
        );
        assert_eq!(stats.health, 200.0);
        assert_eq!(stats.hume_shield, 100.0);
        assert!((stats.ahp.value() - 75.0).abs() < 1e-4);

        // Disruptor single-fire: 2x against zombie (100 -> 200), half (100) via AHP/Hume, half (100) direct HP.
        let mut dis = DamageHandler {
            attacker: Some(attacker),
            damage: 100.0,
            kind: Kind::Disruptor {
                firing_state: disruptor_firing_state::FIRING_SINGLE,
                fly_direction: [0.0, 0.0, 1.0],
            },
        };
        stats.ahp = Ahp::default();
        let out = apply_damage(&mut dis, &mut stats, &zombie, 0.0);
        assert_eq!(
            out,
            Outcome::Damaged {
                health: 100.0,
                hume_shield: 100.0
            }
        );
        assert_eq!(stats.hume_shield, 0.0);
        assert_eq!(stats.health, 100.0);
    }
}

#[test]
fn pb2_empty_ahp_is_positive_zero() {
    assert_eq!(Ahp::default().value().to_bits(), 0.0_f32.to_bits());
}
