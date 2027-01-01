//! SCP-3114 (`Scp3114Role` and its subroutines): the stolen identity and disguise
//! (`Scp3114Identity`, `Scp3114Disguise`, `Scp3114Reveal`), the slap and strangle attacks
//! (`Scp3114Slap`, `Scp3114Strangle`, `CustomPlayerEffects.Strangled`), the dance
//! (`Scp3114Dance`), the ragdoll-to-bones conversion and the voice lines.
//!
//! Ability traffic is `SubroutineMessage` (see `crate::subroutines`); the payloads here
//! mirror each subroutine's `ClientWriteCmd` / `ServerWriteRpc`. Line of sight and the
//! slap's detection sphere are checked against the collision world (`sl-physics`); player
//! hitboxes are upright capsules. The fake model, HUD and chase audio are client visuals
//! driven by the synced identity / strangle / dance state and are not server state.
//!
//! The session adapter (`session::scp3114`) resolves ragdolls, deals the damage the
//! actions describe and reports the slap's outcome back through [`Scp3114::finish_slap`].

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};
use rand::Rng;
use sl_net::ConnectionId;

use crate::damage::{Attacker, DamageHandler, scp3114_handler};
use crate::fpc::{read_player_id, write_player_id};
use crate::geometry::{Camera, Vec3, add, length, normalized, scale, sqr_distance, sub};
use crate::scp173::{Context, Recipients, Viewer};
use crate::spawnpoints::{HumanRoleData, base_role};
use crate::subroutines::{AbilityCooldown, TolerantAbilityCooldown};
use crate::waypoints::Waypoints;

pub const ROLE: i8 = crate::roles::role::SCP_3114;

/// `Scp3114Identity.DisguiseStatus`. The server only ever holds `None` or `Active`;
/// `Equipping` is a client-side state derived from the disguise progress RPC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum DisguiseStatus {
    None = 0,
    Equipping = 1,
    Active = 2,
}

/// `Scp3114Strangle.RpcType`.
pub mod strangle_rpc {
    pub const TARGET_RESYNC: u8 = 0;
    pub const TARGET_KILLED: u8 = 1;
    pub const ATTACK_INTERRUPTED: u8 = 2;
    pub const ATTACK_CANCELLED: u8 = 3;
    pub const OUT_OF_RANGE: u8 = 4;
    pub const STRANGLE_TIMER: u8 = 5;
}

/// `Scp3114StrangleAudio.RpcType`.
mod audio_rpc {
    pub const CHOKE_SYNC: u8 = 0;
    pub const KILL: u8 = 1;
}

#[cfg(test)]
pub(crate) const TEST_CHOKE_SYNC: u8 = audio_rpc::CHOKE_SYNC;

#[cfg(test)]
pub(crate) const TEST_CHOKE_KILL: u8 = audio_rpc::KILL;

/// `AttackResult` flags.
pub mod attack_result {
    pub const NONE: u8 = 0;
    pub const ATTACKED_OBJECT: u8 = 1;
    pub const ATTACKED_PLAYER: u8 = 2;
    pub const KILLED_PLAYER: u8 = 6;
}

/// `Scp3114HudTranslation` error codes sent by the disguise RPC.
mod hud_error {
    pub const PREVIOUSLY_USED: u8 = 4;
    pub const ALREADY_DISGUISED: u8 = 5;
    pub const NOT_HUMAN: u8 = 6;
}

/// `Scp3114Slap` constants.
const SLAP_DAMAGE: f32 = 20.0;
const SLAP_BASE_COOLDOWN: f64 = 0.5;
const SLAP_KILL_HUME_REWARD: f32 = 175.0;
/// `Scp3114Strangle.StrangleTimerOnDisguise`.
const STRANGLE_TIMER_ON_DISGUISE: f64 = 12.0;
/// `Scp3114Disguise.RangeSqr` / `Duration`.
const DISGUISE_RANGE_SQR: f32 = 3.5;
const DISGUISE_DURATION: f64 = 5.0;
/// `Scp3114Dance.MaxPositionDiffSqr`.
const DANCE_MAX_POSITION_DIFF_SQR: f32 = 2.5;
/// `Strangled` constants.
const STRANGLE_START_DAMAGE_RATE: f32 = 5.0;
const STRANGLE_DAMAGE_RATE_PER_SEC: f32 = 5.0;
const STRANGLE_LOS_TOLERANCE: f32 = 0.5;
/// `Scp3114StrangleAudio.MinSyncCooldownSeconds`.
const AUDIO_SYNC_COOLDOWN: f64 = 0.2;
/// `Scp3114StrangleAudio._killEventTimeSeconds` (the choke clip length the pitch tracks).
const AUDIO_KILL_EVENT_TIME: f64 = 30.0;

/// `Scp3114Strangle` serialized settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StrangleParams {
    pub acquisition_max_distance: f32,
    pub position_offset: f32,
    pub sqr_cutoff_horizontal: f32,
    pub abs_cutoff_vertical: f32,
    pub on_release_cooldown: f64,
    pub on_interrupted_cooldown: f64,
    pub on_kill_cooldown: f64,
    pub attacker_damage_immunity_time: f64,
}

/// One `Scp3114VoiceLines.VoiceLinesDefinition` (the clips themselves are client-side).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VoiceLine {
    pub label: u8,
    pub min_idle_time: f32,
    pub max_duration: f32,
    pub chance: f32,
}

/// `Scp3114VoiceLines.VoiceLinesName`.
pub mod voice_line {
    pub const KILL_SLAP: u8 = 0;
    pub const KILL_STRANGLE: u8 = 1;
    pub const SLAP: u8 = 2;
    pub const RANDOM_IDLE: u8 = 3;
    pub const REVEAL: u8 = 4;
    pub const EQUIP_START: u8 = 5;
    pub const START_STRANGLE: u8 = 6;
}

/// SCP-3114's prefab data: subroutine sync indices and serialized settings.
#[derive(Clone, Debug, PartialEq)]
pub struct Scp3114Params {
    pub identity: u8,
    /// `RagdollIndicatorsBase` subroutine index and serialized show delay.
    pub indicators: Option<(u8, f32)>,
    pub disguise: u8,
    pub slap: u8,
    pub strangle_index: u8,
    pub strangle_audio: u8,
    pub reveal: u8,
    pub ragdoll_converter: u8,
    pub dance: u8,
    pub voice_lines: u8,
    pub disguise_duration: f64,
    pub explosion_damage_multiplier: f32,
    pub disguised_hume_damage_multiplier: f32,
    pub disguised_health_damage_multiplier: f32,
    pub slap_detection_radius: f32,
    pub slap_detection_offset: f32,
    pub strangle: StrangleParams,
    pub dance_variants: u8,
    pub voice_lines_defs: Vec<VoiceLine>,
    pub idle_cycle_time: f32,
}

impl Scp3114Params {
    pub fn from_roles(roles: &[HumanRoleData]) -> Option<Self> {
        let data = base_role(roles, ROLE as i32)?;
        let index = |name: &str| {
            data.subroutines
                .iter()
                .position(|s| s.script.ends_with(name))
                .map(|i| i as u8 + 1)
        };
        let fields = |name: &str| {
            data.subroutines
                .iter()
                .find(|s| s.script.ends_with(name))
                .map(|s| &s.fields)
        };
        let float = |v: &serde_json::Value| v.as_f64().map(|f| f as f32);
        let identity = fields(".Scp3114Identity")?;
        let processor = fields(".Scp3114DamageProcessor")?;
        let slap = fields(".Scp3114Slap")?;
        let strangle = fields(".Scp3114Strangle")?;
        let dance = fields(".Scp3114Dance")?;
        let voice = fields(".Scp3114VoiceLines")?;
        let mut voice_lines_defs = Vec::new();
        for line in voice["_voiceLines"].as_array()? {
            voice_lines_defs.push(VoiceLine {
                label: line["Label"].as_u64()? as u8,
                min_idle_time: float(&line["MinIdleTime"])?,
                max_duration: float(&line["MaxDuration"])?,
                chance: float(&line["Chance"])?,
            });
        }
        Some(Self {
            identity: index(".Scp3114Identity")?,
            indicators: index(".Scp3114Indicators")
                .zip(fields(".Scp3114Indicators").and_then(|fields| float(&fields["_showDelay"]))),
            disguise: index(".Scp3114Disguise")?,
            slap: index(".Scp3114Slap")?,
            strangle_index: index(".Scp3114Strangle")?,
            strangle_audio: index(".Scp3114StrangleAudio")?,
            reveal: index(".Scp3114Reveal")?,
            ragdoll_converter: index(".Scp3114RagdollToBonesConverter")?,
            dance: index(".Scp3114Dance")?,
            voice_lines: index(".Scp3114VoiceLines")?,
            disguise_duration: identity["_disguiseDurationSeconds"].as_f64()?,
            explosion_damage_multiplier: float(&processor["_explosionDamageMultiplier"])?,
            disguised_hume_damage_multiplier: float(
                &processor["_disguisedHumeShieldDamageMultiplier"],
            )?,
            disguised_health_damage_multiplier: float(
                &processor["_disguisedBaseHealthDamageMultiplier"],
            )?,
            slap_detection_radius: float(&slap["_detectionRadius"])?,
            slap_detection_offset: float(&slap["_detectionOffset"])?,
            strangle: StrangleParams {
                acquisition_max_distance: float(&strangle["_targetAcquisitionMaxDistance"])?,
                position_offset: float(&strangle["_stranglePositionOffset"])?,
                sqr_cutoff_horizontal: float(&strangle["_strangleSqrCutoffHorizontal"])?,
                abs_cutoff_vertical: float(&strangle["_strangleAbsCutoffVertical"])?,
                on_release_cooldown: strangle["_onReleaseCooldown"].as_f64()?,
                on_interrupted_cooldown: strangle["_onInterruptedCooldown"].as_f64()?,
                on_kill_cooldown: strangle["_onKillCooldown"].as_f64()?,
                attacker_damage_immunity_time: strangle["_attackerDamageImmunityTime"].as_f64()?,
            },
            dance_variants: dance["_danceVariants"].as_u64()? as u8,
            voice_lines_defs,
            idle_cycle_time: float(&voice["_idleCycleTime"])?,
        })
    }
}

/// SCP-3114 itself as its abilities see it.
#[derive(Clone, Debug)]
pub struct Me {
    pub conn: ConnectionId,
    pub player_id: i32,
    pub net_id: u32,
    pub nickname: String,
    pub position: Vec3,
    pub camera: Camera,
    pub recent: crate::geometry::Bounds,
}

impl Me {
    fn attacker(&self) -> Attacker {
        Attacker {
            net_id: self.net_id,
            player_id: self.player_id,
            nickname: self.nickname.clone(),
            role: ROLE,
            unit_name_id: 0,
        }
    }
}

/// A ragdoll as the disguise reads it (`RagdollManager.AllRagdolls`).
#[derive(Clone, Copy, Debug)]
pub struct RagdollView {
    pub net_id: u32,
    /// `NetworkBehaviour.ComponentIndex` of the `BasicRagdoll` on the object.
    pub component: u8,
    pub role: i8,
    /// Its handler is a `SkinSteal` (already used).
    pub skin_stolen: bool,
    pub position: Vec3,
    pub unit_name_id: u8,
}

/// What the session does for SCP-3114.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Rpc {
        index: u8,
        payload: Vec<u8>,
        to: Recipients,
    },
    /// `PlayerStats.DealDamage` with a prepared handler (strangle tick).
    Damage {
        victim: ConnectionId,
        handler: DamageHandler,
    },
    /// A slap attack: the session damages the primary target and the destructible groups,
    /// then reports the outcome through [`Scp3114::finish_slap`].
    SlapAttack {
        primary: Option<ConnectionId>,
        object_groups: Vec<u32>,
    },
    /// The strangle lunge: move the server's copy toward the target (no override message;
    /// the client takes the attacker position from the strangle RPC).
    Move(Vec3),
    /// `Scp3114Inventory.OnStatusChanged`: `ServerDropEverything`.
    DropEverything,
    /// Enable / disable `Strangled` on the victim.
    Strangled { victim: ConnectionId, enabled: bool },
    /// `Strangled.ServerUpdate`: `ServerSelectItem(0)`.
    Holster(ConnectionId),
    /// `Scp3114Slap` kill reward: hume shield +175 (capped).
    HumeShieldReward(f32),
    /// `Scp3114RagdollToBonesConverter.ServerConvertNew`.
    ConvertRagdoll(u32),
}

/// The strangle hold (`Scp3114Strangle.StrangleTarget`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StrangleTarget {
    pub victim: ConnectionId,
    pub victim_player_id: i32,
    pub target_position: Vec3,
    pub attacker_position: Vec3,
}

/// The disguise progress (`RagdollAbilityBase._completionTime` and the ragdoll being used).
#[derive(Clone, Copy, Debug)]
struct Progress {
    net_id: u32,
    component: u8,
    completion: f64,
    position: Vec3,
    unit_name_id: u8,
}

/// The server-side state of one SCP-3114.
#[derive(Clone, Debug)]
pub struct Scp3114 {
    // Identity.
    pub status: DisguiseStatus,
    pub ragdoll: Option<(u32, u8)>,
    pub unit_name_id: u8,
    pub remaining_duration: AbilityCooldown,
    indicated_corpses: std::collections::BTreeSet<u32>,
    indicator_spectators: Vec<ConnectionId>,
    // Disguise progress.
    disguise_cooldown: AbilityCooldown,
    progress: Option<Progress>,
    error_code: u8,
    // Slap.
    slap_cooldown: TolerantAbilityCooldown,
    slap_triggered: bool,
    last_attack_result: u8,
    // Strangle.
    strangle: StrangleParams,
    strangle_cooldown: AbilityCooldown,
    pub strangle_timer: AbilityCooldown,
    pub target: Option<StrangleTarget>,
    strangle_since: f64,
    los_tolerance: f32,
    // Strangle audio.
    audio_sync_cooldown: AbilityCooldown,
    audio_choking: bool,
    audio_kill_time: f64,
    // Dance.
    pub dancing: bool,
    dance_id: u8,
    dance_start: Vec3,
    // Voice lines.
    voice_last_use: Vec<f64>,
    voice_index: Vec<u16>,
    voice_has_disguise: bool,
    idle_remaining: f32,
}

impl Scp3114 {
    /// `RagdollIndicatorsBase.Update` and `OnRoleChanged`: send at most one corpse delta
    /// per frame to the owner and spectators, with a full list for a new spectator.
    pub(crate) fn update_indicators(
        &mut self,
        p: &Scp3114Params,
        owner: ConnectionId,
        spectators: &[ConnectionId],
        eligible_corpses: &[(u32, f64)],
        now: f64,
    ) -> Vec<Action> {
        let Some((index, delay)) = p.indicators else {
            return Vec::new();
        };
        let mut actions = Vec::new();
        let added_spectators: Vec<_> = spectators
            .iter()
            .copied()
            .filter(|conn| !self.indicator_spectators.contains(conn))
            .collect();
        if !added_spectators.is_empty() {
            let mut writer = NetworkWriter::new();
            writer.write_u8(0); // FullResync
            for &id in &self.indicated_corpses {
                writer.write_u32(id);
            }
            actions.push(Action::Rpc {
                index,
                payload: writer.into_bytes(),
                to: Recipients::Only(added_spectators),
            });
        }
        self.indicator_spectators.clear();
        self.indicator_spectators.extend_from_slice(spectators);

        let mut recipients = spectators.to_vec();
        recipients.push(owner);
        let corpses = if self.disguised() {
            &[]
        } else {
            eligible_corpses
        };
        let next = if let Some((id, _)) = corpses.iter().find(|(id, created)| {
            now - created > f64::from(delay) && !self.indicated_corpses.contains(id)
        }) {
            self.indicated_corpses.insert(*id);
            Some((1, *id)) // Add
        } else if let Some(id) = self
            .indicated_corpses
            .iter()
            .copied()
            .find(|id| !corpses.iter().any(|(corpse_id, _)| corpse_id == id))
        {
            self.indicated_corpses.remove(&id);
            Some((2, id)) // Remove
        } else {
            None
        };
        if let Some((kind, id)) = next {
            let mut writer = NetworkWriter::new();
            writer.write_u8(kind).write_u32(id);
            actions.push(Action::Rpc {
                index,
                payload: writer.into_bytes(),
                to: Recipients::Only(recipients),
            });
        }
        actions
    }

    /// `SpawnObject` / `ResetObject`.
    pub fn spawn(p: &Scp3114Params, now: f64) -> Self {
        Self {
            status: DisguiseStatus::None,
            ragdoll: None,
            unit_name_id: 0,
            remaining_duration: AbilityCooldown::default(),
            indicated_corpses: Default::default(),
            indicator_spectators: Vec::new(),
            disguise_cooldown: AbilityCooldown::default(),
            progress: None,
            error_code: 0,
            slap_cooldown: TolerantAbilityCooldown::default(),
            slap_triggered: false,
            last_attack_result: attack_result::NONE,
            strangle: p.strangle,
            strangle_cooldown: AbilityCooldown::default(),
            strangle_timer: AbilityCooldown::default(),
            target: None,
            strangle_since: now,
            los_tolerance: STRANGLE_LOS_TOLERANCE,
            audio_sync_cooldown: AbilityCooldown::default(),
            audio_choking: false,
            audio_kill_time: 0.0,
            dancing: false,
            dance_id: 0,
            dance_start: [0.0; 3],
            voice_last_use: vec![0.0; p.voice_lines_defs.len()],
            voice_index: vec![0; p.voice_lines_defs.len()],
            voice_has_disguise: false,
            idle_remaining: p.idle_cycle_time,
        }
    }

    pub fn disguised(&self) -> bool {
        self.status == DisguiseStatus::Active
    }

    pub fn skeleton_idle(&self) -> bool {
        self.status == DisguiseStatus::None
    }

    pub fn identity_ragdoll(&self) -> Option<u32> {
        self.ragdoll.map(|(id, _)| id)
    }

    fn rpc(&self, index: u8, payload: Vec<u8>) -> Action {
        Action::Rpc {
            index,
            payload,
            to: Recipients::All,
        }
    }

    /// `Scp3114Identity.ServerWriteRpc`.
    pub fn identity_rpc(&self, p: &Scp3114Params) -> Action {
        let mut w = NetworkWriter::new();
        self.remaining_duration.write(&mut w);
        write_network_behaviour(&mut w, self.ragdoll);
        w.write_u8(self.unit_name_id).write_u8(self.status as u8);
        self.rpc(p.identity, w.into_bytes())
    }

    /// `Scp3114Identity.OnIdentityStatusChanged` + `Scp3114Inventory.OnStatusChanged` +
    /// `Scp3114VoiceLines.OnStatusChanged`. Only `Active`/`None` are set on the server.
    fn set_status(
        &mut self,
        p: &Scp3114Params,
        status: DisguiseStatus,
        now: f64,
        rng: &mut impl Rng,
        out: &mut Vec<Action>,
    ) {
        if self.status == status {
            return;
        }
        let was_disguised = self.disguised();
        self.status = status;
        if status == DisguiseStatus::Active {
            self.strangle_timer.clear_remaining(now);
            self.remaining_duration.trigger(p.disguise_duration, now);
            self.voice_has_disguise = true;
            self.idle_remaining = p.idle_cycle_time;
        } else {
            self.remaining_duration = AbilityCooldown::default();
            if self.voice_has_disguise {
                self.voice_has_disguise = false;
                self.play_voice_line(p, voice_line::REVEAL, now, rng, out);
            }
        }
        // Every status change drops the inventory and resends the identity.
        out.push(Action::DropEverything);
        out.push(self.identity_rpc(p));
        if was_disguised && status == DisguiseStatus::None {
            // Arm the existing post-disguise window at the owner transition,
            // before a later command in the same frame can attempt the hold.
            self.strangle_timer.trigger(STRANGLE_TIMER_ON_DISGUISE, now);
            let mut w = NetworkWriter::new();
            w.write_u8(strangle_rpc::STRANGLE_TIMER);
            self.strangle_timer.write(&mut w);
            out.push(self.rpc(p.strangle_index, w.into_bytes()));
        }
    }

    /// `Scp3114Disguise.ServerWriteRpc` (RagdollAbilityBase + Cooldown).
    fn disguise_rpc(
        &self,
        p: &Scp3114Params,
        completion: f64,
        ragdoll: Option<(u32, u8)>,
    ) -> Action {
        let mut w = NetworkWriter::new();
        write_network_behaviour(&mut w, ragdoll);
        w.write_f64(completion).write_u8(self.error_code);
        self.disguise_cooldown.write(&mut w);
        self.rpc(p.disguise, w.into_bytes())
    }

    /// `Scp3114Strangle.ServerWriteRpc` with the victim's player id.
    fn strangle_rpc(&self, p: &Scp3114Params, rpc_type: u8, waypoints: &Waypoints) -> Action {
        let mut w = NetworkWriter::new();
        w.write_u8(rpc_type);
        self.strangle_cooldown.write(&mut w);
        if let Some(target) = self.target {
            write_player_id(&mut w, target.victim_player_id);
            waypoints.relative(target.target_position).write(&mut w);
            waypoints.relative(target.attacker_position).write(&mut w);
        }
        self.rpc(p.strangle_index, w.into_bytes())
    }

    fn trigger_strangle_cooldown(&mut self, rpc_type: u8, now: f64) {
        match rpc_type {
            strangle_rpc::ATTACK_INTERRUPTED => self
                .strangle_cooldown
                .trigger(self.strangle.on_interrupted_cooldown, now),
            strangle_rpc::TARGET_KILLED => self
                .strangle_cooldown
                .trigger(self.strangle.on_kill_cooldown, now),
            strangle_rpc::ATTACK_CANCELLED => self
                .strangle_cooldown
                .trigger(self.strangle.on_release_cooldown, now),
            _ => {}
        }
    }

    /// Clear the strangle hold, disable the victim's `Strangled`, and send the RPC whose
    /// type sets the matching cooldown (`Scp3114Strangle` SyncTarget = null paths).
    fn end_strangle(
        &mut self,
        p: &Scp3114Params,
        rpc_type: u8,
        waypoints: &Waypoints,
        now: f64,
        out: &mut Vec<Action>,
    ) {
        if let Some(target) = self.target.take() {
            out.push(Action::Strangled {
                victim: target.victim,
                enabled: false,
            });
        }
        // TARGET_KILLED is deferred by Session. Keep the existing terminal RPC
        // first and carry its published audio stop in the same deferred action
        // batch; the preceding owner update must not emit an early duplicate.
        let stop_deferred_audio = rpc_type == strangle_rpc::TARGET_KILLED && self.audio_choking;
        if rpc_type == strangle_rpc::TARGET_KILLED {
            self.audio_choking = false;
        }
        self.trigger_strangle_cooldown(rpc_type, now);
        out.push(self.strangle_rpc(p, rpc_type, waypoints));
        if stop_deferred_audio {
            let mut w = NetworkWriter::new();
            w.write_u8(audio_rpc::CHOKE_SYNC).write_f64(0.0);
            out.push(self.rpc(p.strangle_audio, w.into_bytes()));
        }
    }

    /// `Scp3114VoiceLines.ServerPlayConditionally`.
    fn play_voice_line(
        &mut self,
        p: &Scp3114Params,
        label: u8,
        now: f64,
        rng: &mut impl Rng,
        out: &mut Vec<Action>,
    ) {
        let Some(idx) = p.voice_lines_defs.iter().position(|l| l.label == label) else {
            return;
        };
        // num = the smallest LastUseElapsedSeconds across every line.
        let num = p
            .voice_lines_defs
            .iter()
            .enumerate()
            .map(|(i, l)| (now - self.voice_last_use[i] - f64::from(l.max_duration)) as f32)
            .fold(f32::INFINITY, f32::min);
        let line = p.voice_lines_defs[idx];
        if line.min_idle_time > num || rng.r#gen::<f32>() > line.chance {
            return;
        }
        self.voice_last_use[idx] = now;
        self.voice_index[idx] = self.voice_index[idx].wrapping_add(1);
        let mut w = NetworkWriter::new();
        w.write_u8(label).write_u16(self.voice_index[idx]);
        out.push(self.rpc(p.voice_lines, w.into_bytes()));
    }

    /// A `SubroutineMessage` from SCP-3114's owner.
    #[allow(clippy::too_many_arguments)]
    pub fn on_command(
        &mut self,
        p: &Scp3114Params,
        ctx: &Context,
        index: u8,
        payload: &[u8],
        me: &Me,
        viewers: &[Viewer],
        ragdolls: &[RagdollView],
        rng: &mut impl Rng,
    ) -> Result<Vec<Action>, ReadError> {
        let mut r = NetworkReader::new(payload);
        let mut out = Vec::new();
        if index == p.disguise {
            self.on_disguise(p, ctx, &mut r, me, ragdolls, rng, &mut out)?;
        } else if index == p.slap {
            self.on_slap(p, ctx, &mut r, me, viewers, &mut out)?;
        } else if index == p.strangle_index {
            self.on_strangle(p, ctx, &mut r, me, viewers, rng, &mut out)?;
        } else if index == p.reveal {
            if self.disguised() {
                self.set_status(p, DisguiseStatus::None, ctx.now, rng, &mut out);
            }
        } else if index == p.dance {
            self.on_dance(p, &mut r, me, rng, &mut out)?;
        }
        Ok(out)
    }

    pub(crate) fn pending_disguise_ref(&self) -> Option<(u32, u8)> {
        self.progress
            .map(|progress| (progress.net_id, progress.component))
    }

    /// `Scp3114Disguise.OnProgressSet` triggers the equip duration as a cooldown
    /// when progress stops while equipping. Replicate it with the stop confirmation.
    pub(crate) fn cancel_disguise(&mut self, p: &Scp3114Params, now: f64, out: &mut Vec<Action>) {
        if let Some(progress) = self.progress.take() {
            self.error_code = 0;
            self.disguise_cooldown.trigger(DISGUISE_DURATION, now);
            out.push(self.disguise_rpc(p, 0.0, Some((progress.net_id, progress.component))));
        }
    }

    /// `Scp3114Disguise.ServerProcessCmd` (RagdollAbilityBase).
    #[allow(clippy::too_many_arguments)]
    fn on_disguise(
        &mut self,
        p: &Scp3114Params,
        ctx: &Context,
        r: &mut NetworkReader,
        me: &Me,
        ragdolls: &[RagdollView],
        rng: &mut impl Rng,
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        let net_id = r.read_u32()?;
        let component = if net_id != 0 {
            Some(r.read_u8()?)
        } else {
            None
        };
        let now = ctx.now;
        let Some(component) = component else {
            // Cancel.
            self.cancel_disguise(p, now, out);
            return Ok(());
        };
        if self.progress.is_some() || !self.disguise_cooldown.is_ready(now) {
            return Ok(());
        }
        // A NetworkBehaviour reference selects a specific component of a live
        // object, not just its net ID; reject a slot that is not the ragdoll.
        let Some(view) = ragdolls
            .iter()
            .find(|v| v.net_id == net_id && v.component == component)
        else {
            return Ok(());
        };
        if sqr_distance(me.position, view.position) > DISGUISE_RANGE_SQR {
            return Ok(());
        }
        // ServerValidateBegin.
        self.error_code = if !crate::roles::is_human(view.role) {
            hud_error::NOT_HUMAN
        } else if view.skin_stolen {
            hud_error::PREVIOUSLY_USED
        } else if self.disguised() {
            hud_error::ALREADY_DISGUISED
        } else {
            0
        };
        if self.error_code != 0 {
            out.push(self.disguise_rpc(p, 0.0, Some((net_id, component))));
            return Ok(());
        }
        self.progress = Some(Progress {
            net_id,
            component,
            completion: now + DISGUISE_DURATION,
            position: view.position,
            unit_name_id: view.unit_name_id,
        });
        self.play_voice_line(p, voice_line::EQUIP_START, now, rng, out);
        out.push(self.disguise_rpc(p, now + DISGUISE_DURATION, Some((net_id, component))));
        Ok(())
    }

    /// `Scp3114Slap.ServerProcessCmd` (ScpAttackAbilityBase). The triggered command swings;
    /// the attack command detects and hands the damage to the session.
    fn on_slap(
        &mut self,
        p: &Scp3114Params,
        ctx: &Context,
        r: &mut NetworkReader,
        me: &Me,
        viewers: &[Viewer],
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        let position = crate::waypoints::RelativePosition::read(r)?;
        let now = ctx.now;
        if position.waypoint == 0 {
            // AttackTriggered: the swing animation, empty RPC.
            self.slap_triggered = true;
            out.push(self.rpc(p.slap, Vec::new()));
            return Ok(());
        }
        if !self.slap_cooldown.tolerant_is_ready(now) {
            return Ok(());
        }
        // AbilityBlocked: strangle hold or any disguise state.
        if self.target.is_some() || !self.skeleton_idle() {
            return Ok(());
        }
        self.slap_triggered = false;
        let _rotation = [r.read_i8()?, r.read_i8()?, r.read_i8()?, r.read_i8()?];
        // The claimed target positions are read but the server re-detects from its own copy.
        let mut claimed = Vec::new();
        while r.remaining() > 0 {
            let id = read_player_id(r)?;
            let pos = crate::waypoints::RelativePosition::read(r)?;
            claimed.push((id, pos));
        }
        let _ = claimed;
        let (primary, object_groups) = self.detect_slap(p, ctx, me, viewers);
        out.push(Action::SlapAttack {
            primary,
            object_groups,
        });
        Ok(())
    }

    /// `ScpAttackAbilityBase.ServerPerformAttack` detection: the sphere on Hitbox|Glass for
    /// players and destructibles, then the primary target by `GetPrimaryTarget`.
    fn detect_slap(
        &self,
        p: &Scp3114Params,
        ctx: &Context,
        me: &Me,
        viewers: &[Viewer],
    ) -> (Option<ConnectionId>, Vec<u32>) {
        let origin = add(
            me.camera.position,
            scale(me.camera.forward(), p.slap_detection_offset),
        );
        let radius = p.slap_detection_radius;
        let mut object_groups = Vec::new();
        if let Some(c) = ctx.collisions {
            let mask = c.world.layers().mask(&["Glass", "Door"]);
            for overlap in c.world.overlap_sphere(origin, radius, mask) {
                if overlap.group != 0 && !object_groups.contains(&overlap.group) {
                    object_groups.push(overlap.group);
                }
            }
        }
        // Enemy players whose capsule the sphere touches, with line of sight.
        let mut detected: Vec<&Viewer> = Vec::new();
        for v in viewers {
            if !v.fpc || !crate::scp173::is_enemy_of_scps(v.team) {
                continue;
            }
            let center = add(v.position, [0.0, v.height / 2.0 - v.radius, 0.0]);
            let closest = closest_point_on_capsule(origin, v.position, v.height, v.radius);
            if sqr_distance(origin, closest) > radius * radius {
                continue;
            }
            if let Some(c) = ctx.collisions
                && c.world.linecast(me.camera.position, center, c.attack)
            {
                continue;
            }
            detected.push(v);
        }
        let primary = detected
            .iter()
            .max_by(|a, b| {
                let da = get_dot(&me.camera, a);
                let db = get_dot(&me.camera, b);
                da.total_cmp(&db).then_with(|| {
                    sqr_distance(me.camera.position, b.position)
                        .total_cmp(&sqr_distance(me.camera.position, a.position))
                })
            })
            .map(|v| v.conn);
        (primary, object_groups)
    }

    /// `Scp3114Slap` after the session dealt the damage: set the result, the cooldown, the
    /// RPC, the voice line and the kill's hume shield reward.
    pub fn finish_slap(
        &mut self,
        p: &Scp3114Params,
        flags: u8,
        now: f64,
        rng: &mut impl Rng,
    ) -> Vec<Action> {
        let mut out = Vec::new();
        self.last_attack_result = flags;
        self.slap_cooldown.trigger(SLAP_BASE_COOLDOWN, now);
        out.push(self.rpc(p.slap, vec![flags]));
        if flags & attack_result::ATTACKED_PLAYER != 0 {
            if flags & attack_result::KILLED_PLAYER == attack_result::KILLED_PLAYER {
                // `Scp3114Slap.DamagePlayers`: only the kill grants Hume Shield.
                out.push(Action::HumeShieldReward(SLAP_KILL_HUME_REWARD));
                self.play_voice_line(p, voice_line::KILL_SLAP, now, rng, &mut out);
            } else {
                self.play_voice_line(p, voice_line::SLAP, now, rng, &mut out);
            }
        }
        out
    }

    /// The slap damage handler (`Scp3114Slap.DamageHandler`).
    pub fn slap_handler(me: &Me) -> DamageHandler {
        DamageHandler::scp3114(me.attacker(), SLAP_DAMAGE, scp3114_handler::SLAP)
    }

    /// `Scp3114Strangle.ServerProcessCmd`.
    #[allow(clippy::too_many_arguments)]
    fn on_strangle(
        &mut self,
        p: &Scp3114Params,
        ctx: &Context,
        r: &mut NetworkReader,
        me: &Me,
        viewers: &[Viewer],
        rng: &mut impl Rng,
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        let now = ctx.now;
        let waypoints = ctx.waypoints;
        let had_target = self.target.is_some();
        let new_target = self.process_strangle_request(ctx, r, me, viewers)?;
        let has_new = new_target.is_some();
        if let Some(target) = new_target {
            self.target = Some(target);
            self.strangle_since = now;
            self.los_tolerance = STRANGLE_LOS_TOLERANCE;
            out.push(Action::Strangled {
                victim: target.victim,
                enabled: true,
            });
            out.push(Action::Move(target.attacker_position));
            self.play_voice_line(p, voice_line::START_STRANGLE, now, rng, out);
        } else if had_target {
            // Released or rejected while holding: disable the effect.
            if let Some(target) = self.target.take() {
                out.push(Action::Strangled {
                    victim: target.victim,
                    enabled: false,
                });
            }
        }
        let rpc_type = if !had_target && has_new {
            strangle_rpc::TARGET_RESYNC
        } else {
            strangle_rpc::ATTACK_CANCELLED
        };
        self.trigger_strangle_cooldown(rpc_type, now);
        out.push(self.strangle_rpc(p, rpc_type, waypoints));
        Ok(())
    }

    /// `Scp3114Strangle.ProcessAttackRequest`.
    fn process_strangle_request(
        &self,
        ctx: &Context,
        r: &mut NetworkReader,
        me: &Me,
        viewers: &[Viewer],
    ) -> Result<Option<StrangleTarget>, ReadError> {
        if r.remaining() == 0 {
            return Ok(None);
        }
        let now = ctx.now;
        if !self.strangle_cooldown.is_ready(now)
            || !self.slap_cooldown.cooldown.is_ready(now)
            // PB2 grants a 12-second attack window after shedding a disguise.
            || self.strangle_timer.is_ready(now)
            || self.target.is_some()
        {
            return Ok(None);
        }
        let target_id = read_player_id(r)?;
        let target_claim = crate::waypoints::RelativePosition::read(r)?;
        let attacker_claim = crate::waypoints::RelativePosition::read(r)?;
        let _ = (target_claim, attacker_claim);
        let Some(victim) = viewers
            .iter()
            .find(|v| v.player_id == target_id && target_id != 0 && v.fpc)
        else {
            return Ok(None);
        };
        if !crate::scp173::is_enemy_of_scps(victim.team) {
            return Ok(None);
        }
        let max = self.strangle.acquisition_max_distance;
        if sqr_distance(me.position, victim.position) > max * max {
            return Ok(None);
        }
        if let Some(c) = ctx.collisions
            && c.world
                .linecast(me.camera.position, victim.camera.position, c.attack)
        {
            return Ok(None);
        }
        // GetStranglePosition: lunge toward the target by the offset.
        let dir = normalized(sub(victim.position, me.position));
        let attacker_position = add(me.position, scale(dir, self.strangle.position_offset));
        Ok(Some(StrangleTarget {
            victim: victim.conn,
            victim_player_id: victim.player_id,
            target_position: victim.position,
            attacker_position,
        }))
    }

    /// `Scp3114Dance.ServerProcessCmd`.
    fn on_dance(
        &mut self,
        p: &Scp3114Params,
        r: &mut NetworkReader,
        me: &Me,
        rng: &mut impl Rng,
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        let start = r.read_bool()?;
        if start {
            if !self.skeleton_idle() {
                return Ok(());
            }
            self.dance_id = rng.r#gen_range(0..255);
            self.dancing = true;
            self.dance_start = me.position;
        } else {
            self.dancing = false;
        }
        let mut w = NetworkWriter::new();
        w.write_bool(self.dancing).write_u8(self.dance_id);
        out.push(self.rpc(p.dance, w.into_bytes()));
        Ok(())
    }

    /// The frame update (`Update` of the identity, disguise, strangle, audio, dance and
    /// voice line subroutines). `dt` is the frame delta for the strangle damage and timers.
    pub fn update(
        &mut self,
        p: &Scp3114Params,
        ctx: &Context,
        me: &Me,
        viewers: &[Viewer],
        dt: f32,
        rng: &mut impl Rng,
    ) -> Vec<Action> {
        let mut actions = self.update_gameplay(p, ctx, me, viewers, dt, rng);
        actions.extend(self.update_audio(p, ctx.now));
        actions
    }

    pub(crate) fn update_gameplay(
        &mut self,
        p: &Scp3114Params,
        ctx: &Context,
        me: &Me,
        viewers: &[Viewer],
        dt: f32,
        rng: &mut impl Rng,
    ) -> Vec<Action> {
        let now = ctx.now;
        let waypoints = ctx.waypoints;
        let mut out = Vec::new();

        // Identity: forced reveal when the duration runs out.
        if self.disguised() && self.remaining_duration.is_ready(now) {
            self.set_status(p, DisguiseStatus::None, now, rng, &mut out);
        }

        // Disguise progress.
        if let Some(progress) = self.progress {
            if sqr_distance(me.position, progress.position) > DISGUISE_RANGE_SQR {
                self.cancel_disguise(p, now, &mut out);
            } else if now >= progress.completion {
                self.progress = None;
                if self.disguise_cooldown.is_ready(now) {
                    self.ragdoll = Some((progress.net_id, progress.component));
                    self.unit_name_id = progress.unit_name_id;
                    self.set_status(p, DisguiseStatus::Active, now, rng, &mut out);
                    out.push(Action::ConvertRagdoll(progress.net_id));
                }
                out.push(self.disguise_rpc(p, 0.0, Some((progress.net_id, progress.component))));
            }
        }

        // Strangle: distance cutoff, line of sight, damage.
        if let Some(target) = self.target {
            let victim = viewers.iter().find(|v| v.conn == target.victim);
            let Some(victim) = victim else {
                // The victim is gone (handled by on_player_removed too); drop quietly.
                self.target = None;
                out.push(Action::Strangled {
                    victim: target.victim,
                    enabled: false,
                });
                return out;
            };
            let dy = (me.position[1] - victim.position[1]).abs();
            let dxz = sqr_distance_ignore_y(me.position, victim.position);
            if dy > self.strangle.abs_cutoff_vertical || dxz > self.strangle.sqr_cutoff_horizontal {
                self.end_strangle(p, strangle_rpc::OUT_OF_RANGE, waypoints, now, &mut out);
            } else {
                // Strangled.ServerUpdate: line of sight with a tolerance, then the damage.
                let blocked = ctx.collisions.is_some_and(|c| {
                    c.world
                        .linecast(victim.camera.position, me.camera.position, c.vision)
                });
                if blocked {
                    self.los_tolerance -= dt;
                } else {
                    self.los_tolerance = STRANGLE_LOS_TOLERANCE;
                }
                if self.los_tolerance < 0.0 {
                    self.end_strangle(p, strangle_rpc::OUT_OF_RANGE, waypoints, now, &mut out);
                } else {
                    out.push(Action::Holster(target.victim));
                    let elapsed = (now - self.strangle_since) as f32;
                    let rate = STRANGLE_START_DAMAGE_RATE + STRANGLE_DAMAGE_RATE_PER_SEC * elapsed;
                    let handler = DamageHandler::scp3114(
                        me.attacker(),
                        rate * dt,
                        scp3114_handler::STRANGULATION,
                    );
                    out.push(Action::Damage {
                        victim: target.victim,
                        handler,
                    });
                }
            }
        }

        // Dance: stop when the player moves too far from the start.
        if self.dancing
            && sqr_distance(me.position, self.dance_start) >= DANCE_MAX_POSITION_DIFF_SQR
        {
            self.dancing = false;
            let mut w = NetworkWriter::new();
            w.write_bool(false).write_u8(self.dance_id);
            out.push(self.rpc(p.dance, w.into_bytes()));
        }

        // Voice lines: idle cycle while undisguised.
        if !self.voice_has_disguise {
            self.idle_remaining -= dt;
            if self.idle_remaining <= 0.0 {
                self.idle_remaining = p.idle_cycle_time;
                self.play_voice_line(p, voice_line::RANDOM_IDLE, now, rng, &mut out);
            }
        }
        out
    }

    /// `Scp3114StrangleAudio.UpdateServer`.
    pub(crate) fn update_audio(&mut self, p: &Scp3114Params, now: f64) -> Option<Action> {
        if self.target.is_none() {
            if self.audio_choking {
                self.audio_choking = false;
                let mut w = NetworkWriter::new();
                w.write_u8(audio_rpc::CHOKE_SYNC).write_f64(0.0);
                return Some(self.rpc(p.strangle_audio, w.into_bytes()));
            }
            return None;
        }
        if !self.audio_sync_cooldown.is_ready(now) {
            return None;
        }
        self.audio_choking = true;
        // EstimatedTimeToKill is computed by the session from the victim's health; here we
        // send the choke sync with the estimated kill time the session set.
        let mut w = NetworkWriter::new();
        w.write_u8(audio_rpc::CHOKE_SYNC)
            .write_f64(self.audio_kill_time);
        self.audio_sync_cooldown.trigger(AUDIO_SYNC_COOLDOWN, now);
        let _ = AUDIO_KILL_EVENT_TIME;
        Some(self.rpc(p.strangle_audio, w.into_bytes()))
    }

    /// The session sets the estimated kill time for the choke audio (`EstimatedTimeToKill`).
    pub fn set_audio_kill_time(&mut self, kill_time: f64) {
        self.audio_kill_time = kill_time;
    }

    /// When the current hold began (`Strangled._startTime`), for the damage rate.
    pub fn strangle_since(&self) -> f64 {
        self.strangle_since
    }

    /// `Scp3114Strangle.OnThisPlayerDamaged`: the attacker taking damage interrupts the hold,
    /// unless the victim was strangled very recently (the immunity window).
    pub fn on_owner_damaged(
        &mut self,
        p: &Scp3114Params,
        ctx: &Context,
        now: f64,
        out: &mut Vec<Action>,
    ) {
        if self.target.is_none() {
            return;
        }
        let elapsed = now - self.strangle_since;
        if elapsed < self.strangle.attacker_damage_immunity_time {
            return;
        }
        self.end_strangle(p, strangle_rpc::ATTACK_INTERRUPTED, ctx.waypoints, now, out);
    }

    /// `Scp3114Strangle.OnPlayerRemoved` / `OnRoleChanged`: the target left or changed role.
    pub fn on_player_removed(
        &mut self,
        p: &Scp3114Params,
        ctx: &Context,
        conn: ConnectionId,
        now: f64,
        out: &mut Vec<Action>,
    ) {
        if self.target.is_some_and(|t| t.victim == conn) {
            self.end_strangle(p, strangle_rpc::TARGET_KILLED, ctx.waypoints, now, out);
        }
    }

    /// `Scp3114Strangle.ServerOnKill` + `Scp3114StrangleAudio` kill: the victim died to this
    /// SCP-3114's strangulation.
    pub fn on_strangle_kill(
        &mut self,
        p: &Scp3114Params,
        me: &Me,
        ctx: &Context,
        now: f64,
        rng: &mut impl Rng,
        out: &mut Vec<Action>,
    ) {
        self.play_voice_line(p, voice_line::KILL_STRANGLE, now, rng, out);
        let mut w = NetworkWriter::new();
        w.write_u8(audio_rpc::KILL);
        ctx.waypoints.relative(me.position).write(&mut w);
        out.push(self.rpc(p.strangle_audio, w.into_bytes()));
    }

    /// `Scp3114Identity.OnRagdollRemoved`: the identity's ragdoll was destroyed.
    pub fn on_ragdoll_removed(
        &mut self,
        p: &Scp3114Params,
        net_id: u32,
        now: f64,
        rng: &mut impl Rng,
        out: &mut Vec<Action>,
    ) {
        if self
            .pending_disguise_ref()
            .is_some_and(|(id, _)| id == net_id)
        {
            self.cancel_disguise(p, now, out);
        }
        if self.ragdoll.is_some_and(|(id, _)| id == net_id) && self.disguised() {
            self.set_status(p, DisguiseStatus::None, now, rng, out);
        }
    }

    /// `Scp3114DamageProcessor.ProcessDamageHandler`: explosion reduction, disguised firearm
    /// reduction, and hitbox multipliers disabled. Applied by the session before damage.
    pub fn process_damage(
        &self,
        p: &Scp3114Params,
        handler: &mut DamageHandler,
        hume_active: bool,
    ) {
        use crate::damage::Kind;
        match &mut handler.kind {
            Kind::Explosion { .. } => handler.damage *= p.explosion_damage_multiplier,
            Kind::Firearm { hitbox, .. } | Kind::CustomReasonFirearm { hitbox, .. } => {
                *hitbox = crate::damage::Hitbox::Body;
                if self.disguised() {
                    handler.damage *= if hume_active {
                        p.disguised_hume_damage_multiplier
                    } else {
                        p.disguised_health_damage_multiplier
                    };
                }
            }
            _ => {}
        }
    }
}

/// `Mirror.NetworkWriterExtensions.WriteNetworkBehaviour`: netId + component index, or 0.
fn write_network_behaviour(w: &mut NetworkWriter, value: Option<(u32, u8)>) {
    match value {
        Some((net_id, component)) => {
            w.write_u32(net_id).write_u8(component);
        }
        None => {
            w.write_u32(0);
        }
    }
}

/// `IFpcRole.GetDot`: the camera-local position shrunk by the capsule radius/height, z normalized.
fn get_dot(camera: &Camera, v: &Viewer) -> f32 {
    let mut local = camera.inverse_transform_point(v.position);
    let max_x = v.radius * 0.5;
    let max_y = v.height * 0.5;
    local[0] = crate::geometry::move_towards(local[0], 0.0, max_x);
    local[1] = crate::geometry::move_towards(local[1], 0.0, max_y);
    let n = length(local);
    if n > 1e-6 { local[2] / n } else { 0.0 }
}

fn sqr_distance_ignore_y(a: Vec3, b: Vec3) -> f32 {
    let dx = a[0] - b[0];
    let dz = a[2] - b[2];
    dx * dx + dz * dz
}

/// The closest point on an upright capsule to a query point (for the slap's overlap sphere).
fn closest_point_on_capsule(point: Vec3, center: Vec3, height: f32, radius: f32) -> Vec3 {
    let half_segment = (height / 2.0 - radius).max(0.0);
    let y = point[1].clamp(center[1] - half_segment, center[1] + half_segment);
    let axis_point = [center[0], y, center[2]];
    let d = sub(point, axis_point);
    let len = length(d);
    if len <= radius {
        point
    } else {
        add(axis_point, scale(d, radius / len))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn params() -> Scp3114Params {
        let json = serde_json::json!({
            "role": ROLE, "team": 0, "object": "Scp3114", "active": true,
            "subroutines": [
                {"script": "PlayerRoles.PlayableScps.Scp3114.Scp3114Identity",
                 "fields": {"_disguiseDurationSeconds": 150.0, "_warningTimeSeconds": 30.0}},
                {"script": "PlayerRoles.PlayableScps.Scp3114.Scp3114DamageProcessor",
                 "fields": {"_explosionDamageMultiplier": 0.8,
                            "_disguisedHumeShieldDamageMultiplier": 1.0,
                            "_disguisedBaseHealthDamageMultiplier": 1.0}},
                {"script": "PlayerRoles.PlayableScps.Scp3114.Scp3114Disguise", "fields": {}},
                {"script": "PlayerRoles.PlayableScps.Scp3114.Scp3114FakeModelManager", "fields": {}},
                {"script": "PlayerRoles.PlayableScps.Scp3114.Scp3114Inventory", "fields": {}},
                {"script": "PlayerRoles.PlayableScps.Scp3114.Scp3114Slap",
                 "fields": {"_detectionRadius": 1.0, "_detectionOffset": 0.8}},
                {"script": "PlayerRoles.PlayableScps.Scp3114.Scp3114Strangle",
                 "fields": {"_targetAcquisitionMaxDistance": 1.8, "_stranglePositionOffset": 1.0,
                            "_strangleSqrCutoffHorizontal": 6.0, "_strangleAbsCutoffVertical": 4.0,
                            "_onReleaseCooldown": 1.0, "_onInterruptedCooldown": 3.0,
                            "_onKillCooldown": 5.0, "_attackerDamageImmunityTime": 0.6}},
                {"script": "PlayerRoles.PlayableScps.Scp3114.Scp3114StrangleAudio", "fields": {}},
                {"script": "PlayerRoles.PlayableScps.Scp3114.Scp3114Reveal", "fields": {}},
                {"script": "PlayerRoles.PlayableScps.Scp3114.Scp3114History", "fields": {}},
                {"script": "PlayerRoles.PlayableScps.Scp3114.Scp3114Indicators", "fields": {"_showDelay": 0.16}},
                {"script": "PlayerRoles.PlayableScps.Scp3114.Scp3114RagdollToBonesConverter", "fields": {}},
                {"script": "PlayerRoles.PlayableScps.Scp3114.Scp3114Dance",
                 "fields": {"_danceVariants": 7}},
                {"script": "PlayerRoles.PlayableScps.Scp3114.Scp3114VoiceLines",
                 "fields": {"_idleCycleTime": 30.0, "_voiceLines": [
                    {"Label": 0, "MinIdleTime": 0.0, "MaxDuration": 2.0, "Chance": 1.0}]}},
                {"script": "PlayerRoles.PlayableScps.Scp3114.Scp3114ChaseThemeProvider", "fields": {}}
            ]
        });
        let roles: Vec<HumanRoleData> = serde_json::from_value(serde_json::json!([json])).unwrap();
        Scp3114Params::from_roles(&roles).expect("params")
    }

    #[test]
    fn params_parse_sync_indices_and_settings() {
        let p = params();
        assert_eq!(p.identity, 1);
        assert_eq!(p.disguise, 3);
        assert_eq!(p.slap, 6);
        assert_eq!(p.strangle_index, 7);
        assert_eq!(p.strangle_audio, 8);
        assert_eq!(p.reveal, 9);
        assert_eq!(p.indicators, Some((11, 0.16)));
        assert_eq!(p.ragdoll_converter, 12);
        assert_eq!(p.dance, 13);
        assert_eq!(p.voice_lines, 14);
        assert_eq!(p.disguise_duration, 150.0);
        assert_eq!(p.strangle.on_kill_cooldown, 5.0);
        assert_eq!(p.dance_variants, 7);
    }

    #[test]
    fn network_behaviour_encoding() {
        let mut w = NetworkWriter::new();
        write_network_behaviour(&mut w, None);
        assert_eq!(w.as_bytes(), &[0, 0, 0, 0]);
        let mut w = NetworkWriter::new();
        write_network_behaviour(&mut w, Some((300, 1)));
        assert_eq!(w.as_bytes(), &[44, 1, 0, 0, 1]);
    }

    #[test]
    fn disguise_requires_the_live_ragdoll_component_reference() {
        let p = params();
        let mut rng = rand::thread_rng();
        let waypoints = Waypoints::from_net_ids(Vec::new());
        let ctx = Context {
            waypoints: &waypoints,
            collisions: None,
            now: 1.0,
        };
        let me = Me {
            conn: 1,
            player_id: 1,
            net_id: 1,
            nickname: "owner".into(),
            position: [0.0; 3],
            camera: Camera {
                position: [0.0; 3],
                yaw: 0.0,
                pitch: 0.0,
            },
            recent: crate::geometry::Bounds::point([0.0; 3]),
        };
        for component in [0, 4] {
            let mut state = Scp3114::spawn(&p, 0.0);
            let ragdolls = [RagdollView {
                net_id: 42,
                component,
                role: crate::roles::role::CLASS_D,
                skin_stolen: false,
                position: [0.0; 3],
                unit_name_id: 1,
            }];
            let mut request = NetworkWriter::new();
            request.write_u32(42).write_u8(component + 1);
            let rejected = state
                .on_command(
                    &p,
                    &ctx,
                    p.disguise,
                    request.as_bytes(),
                    &me,
                    &[],
                    &ragdolls,
                    &mut rng,
                )
                .unwrap();
            assert!(state.progress.is_none());
            assert!(rejected.is_empty());

            let mut request = NetworkWriter::new();
            request.write_u32(42).write_u8(component);
            let accepted = state
                .on_command(
                    &p,
                    &ctx,
                    p.disguise,
                    request.as_bytes(),
                    &me,
                    &[],
                    &ragdolls,
                    &mut rng,
                )
                .unwrap();
            let progress = state.progress.as_ref().expect("valid corpse reference");
            assert_eq!((progress.net_id, progress.component), (42, component));
            assert!(accepted.iter().any(|action| matches!(
                action,
                Action::Rpc { index, .. } if *index == p.disguise
            )));
        }
    }

    #[test]
    fn pending_disguise_removal_cancels_once_only_for_its_corpse() {
        let p = params();
        let mut state = Scp3114::spawn(&p, 0.0);
        let mut rng = rand::thread_rng();
        let waypoints = Waypoints::from_net_ids(Vec::new());
        let ctx = Context {
            waypoints: &waypoints,
            collisions: None,
            now: 1.0,
        };
        let me = Me {
            conn: 1,
            player_id: 1,
            net_id: 1,
            nickname: "owner".into(),
            position: [0.0; 3],
            camera: Camera {
                position: [0.0; 3],
                yaw: 0.0,
                pitch: 0.0,
            },
            recent: crate::geometry::Bounds::point([0.0; 3]),
        };
        let ragdolls = [RagdollView {
            net_id: 42,
            component: 0,
            role: crate::roles::role::CLASS_D,
            skin_stolen: false,
            position: [0.0; 3],
            unit_name_id: 1,
        }];
        let mut request = NetworkWriter::new();
        request.write_u32(42).write_u8(0);
        state
            .on_command(
                &p,
                &ctx,
                p.disguise,
                request.as_bytes(),
                &me,
                &[],
                &ragdolls,
                &mut rng,
            )
            .unwrap();
        assert_eq!(state.pending_disguise_ref(), Some((42, 0)));
        let mut out = Vec::new();
        state.on_ragdoll_removed(&p, 43, 2.0, &mut rng, &mut out);
        assert_eq!(state.pending_disguise_ref(), Some((42, 0)));
        assert!(out.is_empty());

        state.on_ragdoll_removed(&p, 42, 2.0, &mut rng, &mut out);
        assert!(state.pending_disguise_ref().is_none());
        assert!(state.skeleton_idle());
        assert!(state.ragdoll.is_none());
        assert!(state.strangle_timer.is_ready(2.0));
        let [Action::Rpc { index, payload, .. }] = out.as_slice() else {
            panic!("one ordinary disguise cancellation RPC expected");
        };
        assert_eq!(*index, p.disguise);
        let mut reader = NetworkReader::new(payload);
        assert_eq!(reader.read_u32().unwrap(), 42);
        assert_eq!(reader.read_u8().unwrap(), 0);
        assert_eq!(reader.read_f64().unwrap(), 0.0);
        assert_eq!(reader.read_u8().unwrap(), 0);
        assert_eq!(reader.read_f64().unwrap(), 7.0);
        assert_eq!(reader.read_f64().unwrap(), 2.0);
        state.on_ragdoll_removed(&p, 42, 2.1, &mut rng, &mut out);
        assert_eq!(out.len(), 1);
        assert!(state.pending_disguise_ref().is_none());
    }

    #[test]
    fn damage_processor_models_native_standard_handler_body_hitbox() {
        use crate::damage::{Hitbox, Kind};
        let p = params();
        let scp = Scp3114::spawn(&p, 0.0);
        // Both actual mutable hitbox variants must be normalized. All other
        // modeled StandardDamageHandler variants already expose Body by design.
        for hitbox in [Hitbox::Headshot, Hitbox::Limb] {
            for kind in [
                Kind::Firearm {
                    weapon: 0,
                    ammo: 0,
                    hitbox,
                    direction: [0; 2],
                    penetration: 0.0,
                    use_hitbox_multipliers: true,
                },
                Kind::CustomReasonFirearm {
                    translation: 0,
                    weapon: 0,
                    ammo: 0,
                    hitbox,
                    direction: [0; 2],
                    penetration: 0.0,
                    use_hitbox_multipliers: true,
                },
            ] {
                let mut h = DamageHandler {
                    attacker: None,
                    damage: 20.0,
                    kind,
                };
                assert_eq!(h.hitbox(false), hitbox);
                scp.process_damage(&p, &mut h, true);
                assert_eq!(h.hitbox(false), Hitbox::Body);
                assert_eq!(h.hitbox(true), Hitbox::Body);
                assert_eq!(h.damage, 20.0);
            }
        }
        for kind in [
            Kind::Explosion {
                force: [0.; 3],
                explosion_type: 0,
            },
            Kind::Universal {
                translation: 0,
                cassie: None,
            },
            Kind::Scp049 { attack_type: 0 },
            Kind::Scp1507,
            Kind::Scp1509 {
                move_direction: [0.; 3],
            },
        ] {
            let expected = if matches!(kind, Kind::Explosion { .. }) {
                20.0 * p.explosion_damage_multiplier
            } else {
                20.0
            };
            let mut h = DamageHandler {
                attacker: None,
                damage: 20.0,
                kind,
            };
            assert_eq!(h.hitbox(false), Hitbox::Body);
            scp.process_damage(&p, &mut h, false);
            assert_eq!(h.hitbox(false), Hitbox::Body);
            assert_eq!(h.hitbox(true), Hitbox::Body);
            assert_eq!(h.damage, expected);
        }
    }

    #[test]
    fn slap_has_stock_damage_and_rewards_only_a_kill() {
        let p = params();
        let mut s = Scp3114::spawn(&p, 0.0);
        let mut rng = rand::thread_rng();
        let hit = s.finish_slap(&p, attack_result::ATTACKED_PLAYER, 1.0, &mut rng);
        assert!(!hit.iter().any(|a| matches!(a, Action::HumeShieldReward(_))));
        let kill = s.finish_slap(&p, attack_result::KILLED_PLAYER, 2.0, &mut rng);
        let rewards: Vec<_> = kill
            .iter()
            .filter_map(|a| match a {
                Action::HumeShieldReward(amount) => Some(*amount),
                _ => None,
            })
            .collect();
        assert_eq!(rewards, [175.0]);
        assert_eq!(SLAP_DAMAGE, 20.0);
    }

    #[test]
    fn reveal_arms_strangle_before_next_owner_update() {
        let p = params();
        let mut state = Scp3114::spawn(&p, 0.0);
        let mut rng = rand::thread_rng();
        let waypoints = Waypoints::from_net_ids(vec![(100, [0.0; 3])]);
        let context = |now| Context {
            waypoints: &waypoints,
            collisions: None,
            now,
        };
        let me = Me {
            conn: 1,
            player_id: 1,
            net_id: 1,
            nickname: "owner".into(),
            position: [0.0; 3],
            camera: Camera {
                position: [0.0; 3],
                yaw: 0.0,
                pitch: 0.0,
            },
            recent: crate::geometry::Bounds::point([0.0; 3]),
        };
        let victim_position = [0.0, 0.0, 1.0];
        let viewers = [Viewer {
            conn: 2,
            player_id: 2,
            team: i32::from(crate::roles::team::CLASS_D),
            fpc: true,
            position: victim_position,
            camera: Camera {
                position: victim_position,
                yaw: 180.0,
                pitch: 0.0,
            },
            x_screen_edge: 1.0,
            recent: crate::geometry::Bounds::point(victim_position),
            radius: 0.36,
            height: 1.8,
        }];
        let mut request = NetworkWriter::new();
        write_player_id(&mut request, viewers[0].player_id);
        crate::waypoints::RelativePosition::NONE.write(&mut request);
        crate::waypoints::RelativePosition::NONE.write(&mut request);
        let mut actions = Vec::new();
        state.set_status(&p, DisguiseStatus::Active, 2.0, &mut rng, &mut actions);
        state.update(&p, &context(3.0), &me, &viewers, 0.1, &mut rng);
        assert!(
            state
                .process_strangle_request(
                    &context(3.0),
                    &mut NetworkReader::new(request.as_bytes()),
                    &me,
                    &viewers,
                )
                .unwrap()
                .is_none(),
            "disguised state cannot use the post-reveal hold"
        );

        // The reveal and attack commands can both be consumed before the next
        // owner update. The documented post-disguise window starts at reveal.
        let reveal = state
            .on_command(
                &p,
                &context(4.0),
                p.reveal,
                &[],
                &me,
                &viewers,
                &[],
                &mut rng,
            )
            .unwrap();
        let timer = reveal
            .iter()
            .find_map(|action| match action {
                Action::Rpc { index, payload, .. }
                    if *index == p.strangle_index
                        && payload.first() == Some(&strangle_rpc::STRANGLE_TIMER) =>
                {
                    Some(payload)
                }
                _ => None,
            })
            .expect("reveal publishes its strangle window immediately");
        let mut reader = NetworkReader::new(timer);
        assert_eq!(reader.read_u8().unwrap(), strangle_rpc::STRANGLE_TIMER);
        assert_eq!(reader.read_f64().unwrap(), 4.0 + STRANGLE_TIMER_ON_DISGUISE);
        assert_eq!(reader.read_f64().unwrap(), 4.0);
        assert_eq!(reader.remaining(), 0);
        let attack = state
            .on_command(
                &p,
                &context(4.0),
                p.strangle_index,
                request.as_bytes(),
                &me,
                &viewers,
                &[],
                &mut rng,
            )
            .unwrap();
        assert!(attack.iter().any(|a| matches!(
            a,
            Action::Strangled {
                victim: 2,
                enabled: true
            }
        )));
        assert_eq!(state.target.unwrap().victim, 2);

        let after = state.update(&p, &context(4.1), &me, &viewers, 0.1, &mut rng);
        assert!(after.iter().any(|a| matches!(
            a, Action::Damage { victim: 2, handler } if handler.damage > 0.0
        )));
        assert!(!after.iter().any(|a| matches!(
            a, Action::Rpc { index, payload, .. }
                if *index == p.strangle_index
                    && payload.first() == Some(&strangle_rpc::STRANGLE_TIMER)
        )));
        assert_eq!(
            state.strangle_timer.next_use,
            4.0 + STRANGLE_TIMER_ON_DISGUISE
        );
    }

    #[test]
    fn strangle_owner_damage_immunity_then_interrupt_clears_hold() {
        use rand::{SeedableRng, rngs::StdRng};

        let p = params();
        let mut state = Scp3114::spawn(&p, 0.0);
        let mut rng = StdRng::seed_from_u64(3114);
        let waypoints = Waypoints::from_net_ids(vec![(100, [0.0; 3])]);
        let context = |now| Context {
            waypoints: &waypoints,
            collisions: None,
            now,
        };
        let me = Me {
            conn: 1,
            player_id: 1,
            net_id: 1,
            nickname: "owner".into(),
            position: [0.0; 3],
            camera: Camera {
                position: [0.0; 3],
                yaw: 0.0,
                pitch: 0.0,
            },
            recent: crate::geometry::Bounds::point([0.0; 3]),
        };
        let victim_position = [0.0, 0.0, 1.0];
        let viewers = [Viewer {
            conn: 2,
            player_id: 2,
            team: i32::from(crate::roles::team::CLASS_D),
            fpc: true,
            position: victim_position,
            camera: Camera {
                position: victim_position,
                yaw: 180.0,
                pitch: 0.0,
            },
            x_screen_edge: 1.0,
            recent: crate::geometry::Bounds::point(victim_position),
            radius: 0.36,
            height: 1.8,
        }];
        let mut request = NetworkWriter::new();
        write_player_id(&mut request, viewers[0].player_id);
        crate::waypoints::RelativePosition::NONE.write(&mut request);
        crate::waypoints::RelativePosition::NONE.write(&mut request);
        let started_at = 4.0;
        let mut actions = Vec::new();
        state.set_status(&p, DisguiseStatus::Active, 2.0, &mut rng, &mut actions);
        assert!(state.disguised());
        state.update(&p, &context(3.0), &me, &viewers, 0.125, &mut rng);
        state
            .on_command(
                &p,
                &context(started_at),
                p.reveal,
                &[],
                &me,
                &viewers,
                &[],
                &mut rng,
            )
            .unwrap();
        assert!(!state.disguised());
        // Acquire the hold through the real command path; no game-data fixture
        // or fabricated internal target is needed for this owner callback test.
        let attack = state
            .on_command(
                &p,
                &context(started_at),
                p.strangle_index,
                request.as_bytes(),
                &me,
                &viewers,
                &[],
                &mut rng,
            )
            .unwrap();
        assert!(attack.iter().any(|a| matches!(
            a,
            Action::Strangled {
                victim: 2,
                enabled: true
            }
        )));
        assert_eq!(state.target.unwrap().victim, 2);
        assert_eq!(state.strangle_since(), started_at);

        let before_interrupt = state.strangle_cooldown;
        let early = 4.25;
        let late = 4.75;
        assert_eq!(p.strangle.attacker_damage_immunity_time, 0.6);
        assert!(early - started_at < p.strangle.attacker_damage_immunity_time);
        assert!(late - started_at > p.strangle.attacker_damage_immunity_time);
        actions.clear();
        state.on_owner_damaged(&p, &context(early), early, &mut actions);
        assert!(
            actions.is_empty(),
            "damage inside immunity must not end the hold"
        );
        assert_eq!(state.target.unwrap().victim, 2);
        assert_eq!(state.strangle_cooldown, before_interrupt);
        let held = state.update(&p, &context(4.5), &me, &viewers, 0.125, &mut rng);
        assert!(held.iter().any(|a| matches!(
            a,
            Action::Damage { victim: 2, handler } if handler.damage > 0.0
        )));

        state.on_owner_damaged(&p, &context(late), late, &mut actions);
        assert_eq!(
            actions.len(),
            2,
            "one effect clear and one interruption RPC"
        );
        assert!(matches!(
            &actions[0],
            Action::Strangled {
                victim: 2,
                enabled: false
            }
        ));
        let Action::Rpc {
            index,
            payload,
            to: Recipients::All,
        } = &actions[1]
        else {
            panic!("expected a broadcast interruption RPC");
        };
        assert_eq!(*index, p.strangle_index);
        assert_eq!(p.strangle.on_interrupted_cooldown, 3.0);
        let ready_at = late + p.strangle.on_interrupted_cooldown;
        let mut reader = NetworkReader::new(payload);
        assert_eq!(reader.read_u8().unwrap(), strangle_rpc::ATTACK_INTERRUPTED);
        assert_eq!(reader.read_f64().unwrap(), ready_at);
        assert_eq!(reader.read_f64().unwrap(), late);
        assert_eq!(
            reader.remaining(),
            0,
            "interrupted hold must not retain a target"
        );
        assert!(state.target.is_none());
        assert_eq!(state.strangle_cooldown.next_use, ready_at);
        assert_eq!(state.strangle_cooldown.initial_time, late);
        assert!(!state.strangle_cooldown.is_ready(ready_at - 0.125));
        assert!(state.strangle_cooldown.is_ready(ready_at));

        let interrupted_cooldown = state.strangle_cooldown;
        actions.clear();
        state.on_owner_damaged(&p, &context(4.875), 4.875, &mut actions);
        assert!(
            actions.is_empty(),
            "a second callback must not resend interruption"
        );
        assert_eq!(state.strangle_cooldown, interrupted_cooldown);
        let after = state.update(&p, &context(5.0), &me, &viewers, 0.125, &mut rng);
        assert!(!after.iter().any(|a| matches!(
            a,
            Action::Damage { victim: 2, .. }
                | Action::Holster(2)
                | Action::Strangled { victim: 2, .. }
        )));
        assert!(state.target.is_none());
        assert_eq!(state.strangle_cooldown, interrupted_cooldown);
    }

    #[derive(Clone, Copy)]
    enum ChokeTerminal {
        Manual,
        OwnerDamage,
        Range,
    }

    /// The audio latch must survive hold termination until the existing owner
    /// update publishes its one zero-time CHOKE_SYNC. Manual release already
    /// follows that lifecycle; immediate interruption/range paths must do too.
    fn choke_audio_terminal(terminal: ChokeTerminal) {
        use rand::{SeedableRng, rngs::StdRng};

        let p = params();
        let mut state = Scp3114::spawn(&p, 0.0);
        let mut rng = StdRng::seed_from_u64(3114);
        let waypoints = Waypoints::from_net_ids(vec![(100, [0.0; 3])]);
        let context = |now| Context {
            waypoints: &waypoints,
            collisions: None,
            now,
        };
        let me = Me {
            conn: 1,
            player_id: 1,
            net_id: 1,
            nickname: "owner".into(),
            position: [0.0; 3],
            camera: Camera {
                position: [0.0; 3],
                yaw: 0.0,
                pitch: 0.0,
            },
            recent: crate::geometry::Bounds::point([0.0; 3]),
        };
        let victim_position = [0.0, 0.0, 1.0];
        let viewers = [Viewer {
            conn: 2,
            player_id: 2,
            team: i32::from(crate::roles::team::CLASS_D),
            fpc: true,
            position: victim_position,
            camera: Camera {
                position: victim_position,
                yaw: 180.0,
                pitch: 0.0,
            },
            x_screen_edge: 1.0,
            recent: crate::geometry::Bounds::point(victim_position),
            radius: 0.36,
            height: 1.8,
        }];
        let choke_syncs = |actions: &[Action]| -> Vec<f64> {
            actions
                .iter()
                .filter_map(|action| match action {
                    Action::Rpc {
                        index,
                        payload,
                        to: Recipients::All,
                    } if *index == p.strangle_audio
                        && payload.first() == Some(&audio_rpc::CHOKE_SYNC) =>
                    {
                        let mut reader = NetworkReader::new(payload);
                        assert_eq!(reader.read_u8().unwrap(), audio_rpc::CHOKE_SYNC);
                        let kill_time = reader.read_f64().unwrap();
                        assert_eq!(reader.remaining(), 0);
                        Some(kill_time)
                    }
                    _ => None,
                })
                .collect()
        };
        let mut request = NetworkWriter::new();
        write_player_id(&mut request, viewers[0].player_id);
        crate::waypoints::RelativePosition::NONE.write(&mut request);
        crate::waypoints::RelativePosition::NONE.write(&mut request);
        let mut actions = Vec::new();
        state.set_status(&p, DisguiseStatus::Active, 2.0, &mut rng, &mut actions);
        state
            .on_command(
                &p,
                &context(4.0),
                p.reveal,
                &[],
                &me,
                &viewers,
                &[],
                &mut rng,
            )
            .unwrap();
        let attack = state
            .on_command(
                &p,
                &context(4.0),
                p.strangle_index,
                request.as_bytes(),
                &me,
                &viewers,
                &[],
                &mut rng,
            )
            .unwrap();
        assert!(attack.iter().any(|a| matches!(
            a,
            Action::Strangled {
                victim: 2,
                enabled: true
            }
        )));
        assert_eq!(state.target.unwrap().victim, 2);
        assert!(choke_syncs(&attack).is_empty());

        // Ordinary Session supplies an estimated kill time before the owner
        // update. Use an explicit positive fixture value, not stock data.
        state.set_audio_kill_time(8.0);
        let held = state.update(&p, &context(4.125), &me, &viewers, 0.125, &mut rng);
        assert!(held.iter().any(|a| matches!(
            a, Action::Damage { victim: 2, handler } if handler.damage > 0.0
        )));
        assert_eq!(choke_syncs(&held), vec![8.0]);
        assert!(state.audio_choking);

        let (terminal_at, terminal_rpc) = match terminal {
            ChokeTerminal::Manual => (4.25, strangle_rpc::ATTACK_CANCELLED),
            ChokeTerminal::OwnerDamage => (4.75, strangle_rpc::ATTACK_INTERRUPTED),
            ChokeTerminal::Range => (4.25, strangle_rpc::OUT_OF_RANGE),
        };
        actions.clear();
        match terminal {
            ChokeTerminal::Manual => {
                actions = state
                    .on_command(
                        &p,
                        &context(terminal_at),
                        p.strangle_index,
                        &[],
                        &me,
                        &viewers,
                        &[],
                        &mut rng,
                    )
                    .unwrap();
            }
            ChokeTerminal::OwnerDamage => {
                state.on_owner_damaged(&p, &context(4.25), 4.25, &mut actions);
                assert!(actions.is_empty());
                assert_eq!(state.target.unwrap().victim, 2);
                state.on_owner_damaged(&p, &context(terminal_at), terminal_at, &mut actions);
            }
            ChokeTerminal::Range => {
                let mut far = viewers[0].clone();
                far.position = [0.0, 0.0, 4.0];
                far.camera.position = far.position;
                far.recent = crate::geometry::Bounds::point(far.position);
                actions = state.update(&p, &context(terminal_at), &me, &[far], 0.125, &mut rng);
            }
        }
        assert!(state.target.is_none());
        assert_eq!(
            actions
                .iter()
                .filter(|action| matches!(
                    action,
                    Action::Strangled {
                        victim: 2,
                        enabled: false
                    }
                ))
                .count(),
            1
        );
        assert!(actions.iter().any(|action| matches!(
            action,
            Action::Rpc { index, payload, to: Recipients::All }
                if *index == p.strangle_index && payload.first() == Some(&terminal_rpc)
        )));
        if !matches!(terminal, ChokeTerminal::Range) {
            assert!(choke_syncs(&actions).is_empty());
            actions.extend(state.update(&p, &context(terminal_at), &me, &viewers, 0.125, &mut rng));
        }
        assert_eq!(choke_syncs(&actions), vec![0.0]);
        assert!(!state.audio_choking);
        let after = state.update(
            &p,
            &context(terminal_at + 0.125),
            &me,
            &viewers,
            0.125,
            &mut rng,
        );
        assert!(choke_syncs(&after).is_empty());
        assert!(after.iter().all(|a| !matches!(
            a,
            Action::Damage { victim: 2, .. }
                | Action::Holster(2)
                | Action::Strangled { victim: 2, .. }
        )));
        // A replaced owner starts a fresh module, not a lingering audio latch.
        let mut replacement = Scp3114::spawn(&p, terminal_at);
        let fresh = replacement.update(
            &p,
            &context(terminal_at + 0.125),
            &me,
            &viewers,
            0.125,
            &mut rng,
        );
        assert!(!replacement.audio_choking);
        assert!(choke_syncs(&fresh).is_empty());
    }

    #[test]
    fn strangle_audio_manual_release_stops_once() {
        choke_audio_terminal(ChokeTerminal::Manual);
    }

    #[test]
    fn strangle_audio_owner_damage_stops_once() {
        choke_audio_terminal(ChokeTerminal::OwnerDamage);
    }

    #[test]
    fn strangle_audio_out_of_range_stops_once() {
        choke_audio_terminal(ChokeTerminal::Range);
    }

    #[test]
    fn reveal_window_expiry_and_redisguise() {
        let p = params();
        let mut state = Scp3114::spawn(&p, 0.0);
        let mut rng = rand::thread_rng();
        let mut actions = Vec::new();
        state.set_status(&p, DisguiseStatus::Active, 2.0, &mut rng, &mut actions);
        assert!(state.strangle_timer.is_ready(2.0));
        state.set_status(&p, DisguiseStatus::None, 4.0, &mut rng, &mut actions);
        assert!(!state.strangle_timer.is_ready(4.0));
        let expiry = 4.0 + STRANGLE_TIMER_ON_DISGUISE;
        actions.clear();
        state.set_status(&p, DisguiseStatus::None, 5.0, &mut rng, &mut actions);
        assert!(
            actions.is_empty(),
            "repeating reveal state must not rearm the window"
        );
        assert_eq!(state.strangle_timer.next_use, expiry);
        assert!(!state.strangle_timer.is_ready(expiry - 0.1));
        assert!(state.strangle_timer.is_ready(expiry));

        state.set_status(
            &p,
            DisguiseStatus::Active,
            expiry + 1.0,
            &mut rng,
            &mut actions,
        );
        state.set_status(
            &p,
            DisguiseStatus::None,
            expiry + 2.0,
            &mut rng,
            &mut actions,
        );
        assert!(!state.strangle_timer.is_ready(expiry + 2.0));
        state.set_status(
            &p,
            DisguiseStatus::Active,
            expiry + 3.0,
            &mut rng,
            &mut actions,
        );
        assert!(state.strangle_timer.is_ready(expiry + 3.0));
        assert_eq!(state.strangle_timer.next_use, expiry + 3.0);
    }

    #[test]
    fn capsule_closest_point() {
        // A point beside the capsule's middle clamps to the surface.
        let c = closest_point_on_capsule([2.0, 0.0, 0.0], [0.0; 3], 1.8, 0.36);
        assert!((c[0] - 0.36).abs() < 1e-4);
        // A point inside the capsule stays put.
        let inside = closest_point_on_capsule([0.1, 0.0, 0.0], [0.0; 3], 1.8, 0.36);
        assert_eq!(inside, [0.1, 0.0, 0.0]);
    }
}
