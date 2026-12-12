//! Server side of `Scp127VoiceLineManagerModule` and its nine triggers (14.2.9).
//!
//! The manager is reproduced as autosync RPCs, not as a local sound player: the client owns the
//! audio clips, positional sources, subtitles and mixer channels. The server only chooses a
//! translation from the extracted collections and sends
//! `[sync id, RpcType, trigger index, translation, priority, extra data]`.

use std::collections::{HashMap, HashSet};

use mirror_proto::NetworkWriter;
use rand::Rng;

use super::types::{OwnerContext, RawFirearm, sub};
use super::{Effect, To};
use crate::fpc::write_player_id;
use crate::roles;

/// `Scp127VoiceLineManagerModule+RpcType`.
pub(crate) mod rpc {
    pub const OWNER_REGISTERED: u8 = 0;
    pub const PLAY_LINE: u8 = 1;
}

/// `Scp127VoiceTriggerBase+VoiceLinePriority`.
pub(crate) mod priority {
    pub const LOW: u8 = 0;
    pub const NORMAL: u8 = 1;
    pub const HIGH: u8 = 2;
    pub const VERY_HIGH: u8 = 3;
}

/// `PlayerRoles.Faction` values used by `Scp127SpawnWaveVoiceTrigger`.
pub mod faction {
    pub const FOUNDATION_STAFF: u8 = 1;
    pub const FOUNDATION_ENEMY: u8 = 2;
}

/// `_foundTriggers` order in `Scp127VoiceLineManagerModule.OnInit`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trigger {
    AnimEvent = 0,
    BadAim = 1,
    Greetings = 2,
    Idle = 3,
    OnDie = 4,
    OnKill = 5,
    RankUp = 6,
    SpawnWave = 7,
    Termination = 8,
}

/// A `Scp127VoiceLineCollection` reduced to the translations the client can look up.
#[derive(Clone, Debug, Default)]
struct Collection {
    path_id: i64,
    avoid_repetition: bool,
    role_lines: Vec<(Vec<i8>, bool, bool, Vec<u8>)>,
    team_lines: Vec<(Vec<u8>, bool, Vec<u8>)>,
    generic_lines: Vec<u8>,
}

fn json_field<'a>(value: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    let backing = &value[format!("<{name}>k__BackingField")];
    if backing.is_null() {
        &value[name]
    } else {
        backing
    }
}

fn translations(value: &serde_json::Value) -> Vec<u8> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|line| json_field(line, "translation").as_u64())
        .filter_map(|translation| u8::try_from(translation).ok())
        .collect()
}

fn ids(value: &serde_json::Value) -> Vec<i64> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|id| id.as_i64())
        .collect()
}

impl Collection {
    fn parse(value: &serde_json::Value) -> Option<Self> {
        let path_id = value["path_id"].as_i64()?;
        let role_lines = json_field(value, "role_lines")
            .as_array()?
            .iter()
            .map(|entry| {
                (
                    ids(json_field(entry, "roles"))
                        .into_iter()
                        .filter_map(|role| i8::try_from(role).ok())
                        .collect(),
                    json_field(entry, "allow_team").as_bool().unwrap_or(false),
                    json_field(entry, "allow_generic")
                        .as_bool()
                        .unwrap_or(false),
                    translations(json_field(entry, "lines")),
                )
            })
            .collect();
        let team_lines = json_field(value, "team_lines")
            .as_array()?
            .iter()
            .map(|entry| {
                (
                    ids(json_field(entry, "teams"))
                        .into_iter()
                        .filter_map(|team| u8::try_from(team).ok())
                        .collect(),
                    json_field(entry, "allow_generic")
                        .as_bool()
                        .unwrap_or(false),
                    translations(json_field(entry, "lines")),
                )
            })
            .collect();
        Some(Self {
            path_id,
            avoid_repetition: json_field(value, "avoid_repetition")
                .as_bool()
                .unwrap_or(false),
            role_lines,
            team_lines,
            generic_lines: translations(json_field(value, "generic_lines")),
        })
    }

    /// `Scp127VoiceLineCollection.TryGetRandom`: role lines, then team lines if a matched
    /// role allows them (or no role matched), then generic lines by the same rule.
    fn compatible(&self, role: i8) -> Vec<u8> {
        let mut out = Vec::new();
        let mut allow_team = false;
        let mut allow_generic = false;
        let mut matched = false;
        for (roles, team, generic, lines) in &self.role_lines {
            if roles.contains(&role) {
                allow_team |= *team;
                allow_generic |= *generic;
                matched = true;
                out.extend_from_slice(lines);
            }
        }
        if allow_team || !matched {
            let team = roles::team_of(role);
            for (teams, generic, lines) in &self.team_lines {
                if teams.contains(&team) {
                    allow_generic |= *generic;
                    matched = true;
                    out.extend_from_slice(lines);
                }
            }
        }
        if allow_generic || !matched {
            out.extend_from_slice(&self.generic_lines);
        }
        out
    }
}

#[derive(Clone, Copy, Debug)]
struct Greetings {
    first: i64,
    locker: i64,
    re_equip: i64,
    holster: i64,
    dropped: i64,
}

#[derive(Clone, Debug)]
pub(crate) struct Template {
    manager: u8,
    collections: HashMap<i64, Collection>,
    translations: HashSet<u8>,
    greetings: Greetings,
    bad_aim: i64,
    idle: i64,
    idle_min: f32,
    idle_max: f32,
    on_die: i64,
    on_kill: i64,
    rank_up: i64,
    spawn: HashMap<u8, i64>,
    termination: Vec<(i8, Vec<u8>)>,
}

impl Template {
    pub(crate) fn parse(raw: &RawFirearm) -> Option<Self> {
        let manager = subcomponent(raw, ".Scp127VoiceLineManagerModule")?;
        let manager_fields = &raw.subcomponents[manager as usize].fields;
        let translation_ids: HashSet<u8> = manager_fields["_database"]
            .as_array()?
            .iter()
            .filter_map(|entry| json_field(entry, "translation").as_u64())
            .filter_map(|translation| u8::try_from(translation).ok())
            .collect();
        // Animation events carry their own collection objects, including the chamber lines.
        let mut collections = HashMap::new();
        for event in &raw.events {
            for call in &event.calls {
                let Some(object) = &call.object else {
                    continue;
                };
                if object["kind"].as_str() == Some("voice_collection")
                    && let Some(collection) = Collection::parse(object)
                {
                    collections.insert(collection.path_id, collection);
                }
            }
        }
        let fields = |suffix: &str| -> Option<&serde_json::Value> {
            Some(&raw.subcomponents[subcomponent(raw, suffix)? as usize].fields)
        };
        let greetings_fields = fields(".Scp127GreetingsVoiceTrigger")?;
        let greetings = Greetings {
            first: insert_collection(&mut collections, greetings_fields, "_firstTimeEquipLines")?,
            locker: insert_collection(&mut collections, greetings_fields, "_lockerEquipLines")?,
            re_equip: insert_collection(&mut collections, greetings_fields, "_reEquipLines")?,
            holster: insert_collection(&mut collections, greetings_fields, "_holsterLines")?,
            dropped: insert_collection(&mut collections, greetings_fields, "_droppedLines")?,
        };
        let bad_aim = insert_collection(
            &mut collections,
            fields(".Scp127BadAimVoiceTrigger")?,
            "_voiceLine",
        )?;
        let idle_fields = fields(".Scp127IdleChatterVoiceTrigger")?;
        let idle = insert_collection(&mut collections, idle_fields, "_voiceLines")?;
        let idle_min = json_field(idle_fields, "_minIdleTimeMinutes").as_f64()? as f32;
        let idle_max = json_field(idle_fields, "_maxIdleTimeMinutes").as_f64()? as f32;
        let on_die = insert_collection(
            &mut collections,
            fields(".Scp127OnDieVoiceTrigger")?,
            "_ownerDiedLines",
        )?;
        let on_kill = insert_collection(
            &mut collections,
            fields(".Scp127OnKillVoiceTrigger")?,
            "_onKillLines",
        )?;
        let rank_up = insert_collection(
            &mut collections,
            fields(".Scp127OnRankupVoiceTrigger")?,
            "_rankupLines",
        )?;
        let spawn_fields = fields(".Scp127SpawnWaveVoiceTrigger")?;
        let mut spawn = HashMap::new();
        for pair in json_field(spawn_fields, "_voiceLines").as_array()? {
            let wave_faction = u8::try_from(json_field(pair, "WaveFaction").as_u64()?).ok()?;
            let path = insert_collection_value(&mut collections, json_field(pair, "Collection"))?;
            spawn.insert(wave_faction, path);
        }
        let mut termination = Vec::new();
        for pair in json_field(
            fields(".Scp127TerminationCommentaryVoiceTrigger")?,
            "_commentary",
        )
        .as_array()?
        {
            let role = i8::try_from(json_field(pair, "Role").as_i64()?).ok()?;
            termination.push((role, translations(json_field(pair, "Lines"))));
        }
        Some(Self {
            manager,
            collections,
            translations: translation_ids,
            greetings,
            bad_aim,
            idle,
            idle_min,
            idle_max,
            on_die,
            on_kill,
            rank_up,
            spawn,
            termination,
        })
    }

    fn collection(&self, path_id: i64) -> Option<&Collection> {
        self.collections.get(&path_id)
    }
}

fn subcomponent(raw: &RawFirearm, suffix: &str) -> Option<u8> {
    u8::try_from(raw.subcomponent_index(suffix)?).ok()
}

fn insert_collection(
    collections: &mut HashMap<i64, Collection>,
    fields: &serde_json::Value,
    name: &str,
) -> Option<i64> {
    insert_collection_value(collections, json_field(fields, name))
}

fn insert_collection_value(
    collections: &mut HashMap<i64, Collection>,
    value: &serde_json::Value,
) -> Option<i64> {
    let collection = Collection::parse(value)?;
    let path = collection.path_id;
    collections.insert(path, collection);
    Some(path)
}

/// Per-instance state of the manager and its triggers.
#[derive(Clone, Debug, Default)]
pub(crate) struct State {
    /// The owner currently announced to clients as `(net id, player id)`.
    registered_owner: Option<(u32, i32)>,
    owner_role: i8,
    /// `Scp127VoiceLineManagerModule.FriendshipMemory` for this serial.
    friends: HashSet<u32>,
    /// `Scp127VoiceLineCollection._alreadyPlayed`, by collection path id.
    played: HashMap<i64, HashSet<u8>>,
    new_friendship: bool,
    picked_up_from_locker: bool,
    pickup_time: f64,
    holster_frames: u8,
    idle_at: Option<f64>,
    missed_shots: i32,
}

impl State {
    /// `Scp127VoiceLineManagerModule.OnAdded`: the owner follows each new holder.
    pub fn set_owner(&mut self, tmpl: &Template, ctx: &OwnerContext, out: &mut Vec<Effect>) {
        self.owner_role = ctx.role;
        if ctx.player_id == 0 {
            return;
        }
        let owner = (ctx.net_id, ctx.player_id);
        if self.registered_owner != Some(owner) {
            self.registered_owner = Some(owner);
            let mut w = NetworkWriter::new();
            sub(&mut w, tmpl.manager, rpc::OWNER_REGISTERED);
            write_player_id(&mut w, ctx.player_id);
            out.push(Effect::Rpc {
                to: To::All,
                payload: w.into_bytes(),
            });
        }
    }

    /// The same `OwnerRegistered` RPC, re-sent to a player who joins after the owner.
    pub fn late_join_rpc(&self, tmpl: &Template) -> Option<Effect> {
        let (_, player_id) = self.registered_owner?;
        let mut w = NetworkWriter::new();
        sub(&mut w, tmpl.manager, rpc::OWNER_REGISTERED);
        write_player_id(&mut w, player_id);
        Some(Effect::Rpc {
            to: To::All,
            payload: w.into_bytes(),
        })
    }

    /// The last announced owner, for tests and late join.
    pub fn registered_player_id(&self) -> i32 {
        self.registered_owner.map_or(0, |(_, id)| id)
    }

    fn next_idle(&self, now: f64, tmpl: &Template) -> f64 {
        let minutes = if tmpl.idle_max <= tmpl.idle_min {
            tmpl.idle_min
        } else {
            rand::thread_rng().gen_range(tmpl.idle_min..=tmpl.idle_max)
        };
        now + f64::from(minutes.max(0.0)) * 60.0
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_line(
        &mut self,
        tmpl: &Template,
        trigger: Trigger,
        translation: u8,
        priority: u8,
        extra_data: &[u8],
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        if !tmpl.translations.contains(&translation) {
            return;
        }
        let mut w = NetworkWriter::new();
        sub(&mut w, tmpl.manager, rpc::PLAY_LINE);
        w.write_u8(trigger as u8)
            .write_u8(translation)
            .write_u8(priority);
        w.write_bytes(extra_data);
        out.push(Effect::Rpc {
            to: To::All,
            payload: w.into_bytes(),
        });
        static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *TRACE.get_or_init(|| std::env::var("SLRUSTED_SCP127_VOICE_TRACE").as_deref() == Ok("1"))
        {
            out.push(Effect::Log(format!(
                "SCP-127 voice sent trigger={} translation={translation} priority={priority}",
                trigger as u8
            )));
        }
        // Every voice line resets `Scp127IdleChatterVoiceTrigger`'s stopwatch.
        if self
            .friends
            .contains(&self.registered_owner.map_or(0, |(net, _)| net))
        {
            self.idle_at = Some(self.next_idle(now, tmpl));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_collection(
        &mut self,
        tmpl: &Template,
        trigger: Trigger,
        path: i64,
        priority: u8,
        extra_data: &[u8],
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        let Some(collection) = tmpl.collection(path) else {
            return;
        };
        let compatible = collection.compatible(self.owner_role);
        if compatible.is_empty() {
            return;
        }
        let played = self.played.entry(path).or_default();
        let mut candidates: Vec<u8> = if collection.avoid_repetition {
            compatible
                .iter()
                .copied()
                .filter(|line| !played.contains(line))
                .collect()
        } else {
            compatible.clone()
        };
        if candidates.is_empty() {
            played.clear();
            candidates = compatible;
        }
        if candidates.is_empty() {
            return;
        }
        let translation = candidates[rand::thread_rng().gen_range(0..candidates.len())];
        if collection.avoid_repetition {
            self.played.entry(path).or_default().insert(translation);
        }
        self.emit_line(tmpl, trigger, translation, priority, extra_data, now, out);
    }

    /// `Scp127GreetingsVoiceTrigger.OnEquipped` and the manager's friendship creation.
    pub fn on_equipped(
        &mut self,
        tmpl: &Template,
        ctx: &OwnerContext,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        self.owner_role = ctx.role;
        self.holster_frames = 0;
        if ctx.net_id == 0 {
            return;
        }
        let new = self.friends.insert(ctx.net_id);
        self.new_friendship |= new;
        if new {
            self.idle_at = Some(self.next_idle(now, tmpl));
        }
        let g = tmpl.greetings;
        if self.new_friendship {
            let collection = if self.picked_up_from_locker && now - self.pickup_time < 10.0 {
                g.locker
            } else {
                g.first
            };
            self.emit_collection(
                tmpl,
                Trigger::Greetings,
                collection,
                priority::NORMAL,
                &[],
                now,
                out,
            );
            self.new_friendship = false;
            self.picked_up_from_locker = false;
        } else {
            self.emit_collection(
                tmpl,
                Trigger::Greetings,
                g.re_equip,
                priority::LOW,
                &[],
                now,
                out,
            );
        }
    }

    /// `Scp127GreetingsVoiceTrigger.OnHolstered`: three frames later the line plays unless the
    /// firearm was equipped again (`AlwaysUpdate`).
    pub fn on_holstered(&mut self) {
        self.holster_frames = 3;
    }

    /// `Scp127GreetingsVoiceTrigger.ServerOnPickedUp` for a gun taken out of a locker.
    pub fn on_picked_up(&mut self, from_locker: bool, now: f64) {
        self.picked_up_from_locker = from_locker;
        self.pickup_time = now;
    }

    /// `Scp127GreetingsVoiceTrigger.OnRemoved`: the dropped line carries the previous owner.
    pub fn on_dropped(
        &mut self,
        tmpl: &Template,
        ctx: &OwnerContext,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        let owner = self.registered_owner.unwrap_or((ctx.net_id, ctx.player_id));
        if owner.0 != 0 && self.friends.contains(&owner.0) {
            let mut extra = NetworkWriter::new();
            write_player_id(&mut extra, owner.1);
            self.emit_collection(
                tmpl,
                Trigger::Greetings,
                tmpl.greetings.dropped,
                priority::NORMAL,
                extra.as_bytes(),
                now,
                out,
            );
        }
        self.registered_owner = None;
        self.owner_role = 0;
        self.new_friendship = false;
        self.picked_up_from_locker = false;
        self.holster_frames = 0;
        self.idle_at = None;
        self.missed_shots = 0;
    }

    /// `Scp127BadAimVoiceTrigger.OnFired`: misses without a chambered round.
    #[allow(clippy::too_many_arguments)]
    pub fn on_fired(
        &mut self,
        tmpl: &Template,
        ctx: &OwnerContext,
        chambered: i32,
        ammo_max: i32,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        self.owner_role = ctx.role;
        self.missed_shots += 1;
        if chambered > 0 || self.missed_shots < (ammo_max.max(0) as f32 * 0.8).ceil() as i32 {
            return;
        }
        self.missed_shots = 0;
        self.emit_collection(
            tmpl,
            Trigger::BadAim,
            tmpl.bad_aim,
            priority::NORMAL,
            &[],
            now,
            out,
        );
    }

    /// `Scp127TierManagerModule.ServerOnDamaged` resets the bad-aim counter.
    pub fn on_damage(&mut self) {
        self.missed_shots = 0;
    }

    /// `Scp127OnDieVoiceTrigger` fires before `OnBeforeFriendshipReset` removes the net id.
    pub fn on_any_death(
        &mut self,
        tmpl: &Template,
        ctx: &OwnerContext,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        if ctx.net_id == 0 {
            return;
        }
        let is_owner = self
            .registered_owner
            .is_some_and(|(net, _)| net == ctx.net_id);
        if is_owner {
            self.emit_collection(
                tmpl,
                Trigger::OnDie,
                tmpl.on_die,
                priority::VERY_HIGH,
                &[],
                now,
                out,
            );
            self.idle_at = None;
        }
        self.friends.remove(&ctx.net_id);
    }

    /// `Scp127OnKillVoiceTrigger`: the victim's role picks the collection line.
    pub fn on_kill(
        &mut self,
        tmpl: &Template,
        ctx: &OwnerContext,
        victim_role: i8,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        let owner_role = self.owner_role;
        self.owner_role = victim_role;
        if !self.has_friendship(ctx) {
            self.owner_role = owner_role;
            return;
        }
        self.emit_collection(
            tmpl,
            Trigger::OnKill,
            tmpl.on_kill,
            priority::NORMAL,
            &[],
            now,
            out,
        );
        self.owner_role = owner_role;
    }

    /// `Scp127OnRankupVoiceTrigger` on a tier change.
    pub fn on_rank_up(
        &mut self,
        tmpl: &Template,
        ctx: &OwnerContext,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        self.owner_role = ctx.role;
        if !self.has_friendship(ctx) {
            return;
        }
        self.emit_collection(
            tmpl,
            Trigger::RankUp,
            tmpl.rank_up,
            priority::HIGH,
            &[],
            now,
            out,
        );
    }

    /// `CassieWaveAnnouncement.OnAnnouncementFinishedPlaying`.
    pub fn on_wave(
        &mut self,
        tmpl: &Template,
        ctx: &OwnerContext,
        faction: u8,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        self.owner_role = ctx.role;
        if !self.has_friendship(ctx) {
            return;
        }
        let Some(path) = tmpl.spawn.get(&faction).copied() else {
            return;
        };
        self.emit_collection(
            tmpl,
            Trigger::SpawnWave,
            path,
            priority::NORMAL,
            &[],
            now,
            out,
        );
    }

    /// `CassieScpTerminationAnnouncement.OnAnnouncementFinishedPlaying`.
    pub fn on_termination(
        &mut self,
        tmpl: &Template,
        ctx: &OwnerContext,
        role: i8,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        self.owner_role = ctx.role;
        if !self.has_friendship(ctx) {
            return;
        }
        let Some(lines) = tmpl
            .termination
            .iter()
            .find(|(line_role, _)| *line_role == role)
            .map(|(_, lines)| lines)
        else {
            return;
        };
        if lines.is_empty() {
            return;
        }
        let translation = lines[rand::thread_rng().gen_range(0..lines.len())];
        self.emit_line(
            tmpl,
            Trigger::Termination,
            translation,
            priority::NORMAL,
            &[],
            now,
            out,
        );
    }

    fn has_friendship(&self, ctx: &OwnerContext) -> bool {
        ctx.net_id != 0 && self.friends.contains(&ctx.net_id)
    }

    /// `Scp127AnimEventVoiceTrigger.Play`: resolve the event's collection.
    pub fn on_animation(
        &mut self,
        tmpl: &Template,
        ctx: &OwnerContext,
        path_id: i64,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        self.owner_role = ctx.role;
        if !self.has_friendship(ctx) {
            return;
        }
        self.emit_collection(
            tmpl,
            Trigger::AnimEvent,
            path_id,
            priority::NORMAL,
            &[],
            now,
            out,
        );
    }

    /// `Scp127IdleChatterVoiceTrigger.AlwaysUpdate` and the delayed holster greeting.
    #[allow(clippy::too_many_arguments)]
    pub fn always_update(
        &mut self,
        tmpl: &Template,
        ctx: &OwnerContext,
        equipped: bool,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        if !equipped && self.holster_frames > 0 {
            self.holster_frames -= 1;
            if self.holster_frames == 0 {
                self.emit_collection(
                    tmpl,
                    Trigger::Greetings,
                    tmpl.greetings.holster,
                    priority::LOW,
                    &[],
                    now,
                    out,
                );
            }
        } else if equipped {
            self.holster_frames = 0;
        }
        if !self.has_friendship(ctx) {
            return;
        }
        if self.idle_at.is_none() {
            self.idle_at = Some(self.next_idle(now, tmpl));
        }
        if self.idle_at.is_some_and(|deadline| now >= deadline) {
            self.idle_at = Some(self.next_idle(now, tmpl));
            self.emit_collection(
                tmpl,
                Trigger::Idle,
                tmpl.idle,
                priority::NORMAL,
                &[],
                now,
                out,
            );
        }
    }

    /// Remove the friendship of a player who left.
    pub fn clear_player(&mut self, net_id: u32) {
        self.friends.remove(&net_id);
        if self
            .registered_owner
            .is_some_and(|(owner, _)| owner == net_id)
        {
            self.registered_owner = None;
            self.owner_role = 0;
            self.new_friendship = false;
            self.picked_up_from_locker = false;
            self.holster_frames = 0;
            self.idle_at = None;
            self.missed_shots = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn template() -> Template {
        let mut collections = HashMap::new();
        collections.insert(
            99,
            Collection {
                path_id: 99,
                avoid_repetition: false,
                role_lines: Vec::new(),
                team_lines: Vec::new(),
                generic_lines: vec![7],
            },
        );
        Template {
            manager: 15,
            collections,
            translations: HashSet::from([7]),
            greetings: Greetings {
                first: 99,
                locker: 99,
                re_equip: 99,
                holster: 99,
                dropped: 99,
            },
            bad_aim: 99,
            idle: 99,
            idle_min: 2.0,
            idle_max: 3.0,
            on_die: 99,
            on_kill: 99,
            rank_up: 99,
            spawn: HashMap::new(),
            termination: Vec::new(),
        }
    }

    fn owner() -> OwnerContext {
        OwnerContext {
            net_id: 2,
            player_id: 7,
            role: roles::role::CLASS_D,
            ..OwnerContext::default()
        }
    }

    #[test]
    fn owner_registration_is_once_per_transfer_and_disconnect_clears_it() {
        let tmpl = template();
        let first = owner();
        let second = OwnerContext {
            net_id: 22,
            player_id: 8,
            ..first
        };
        let mut state = State::default();
        let mut effects = Vec::new();
        state.set_owner(&tmpl, &first, &mut effects);
        state.set_owner(&tmpl, &first, &mut effects);
        assert_eq!(
            effects.len(),
            1,
            "re-registering an owner must not duplicate the RPC"
        );
        assert_eq!(state.registered_player_id(), first.player_id);
        state.set_owner(&tmpl, &second, &mut effects);
        assert_eq!(effects.len(), 2, "a transfer announces the new owner once");
        assert_eq!(state.registered_player_id(), second.player_id);
        state.clear_player(first.net_id);
        assert_eq!(state.registered_player_id(), second.player_id);
        state.clear_player(second.net_id);
        assert!(state.late_join_rpc(&tmpl).is_none());
        state.set_owner(&tmpl, &second, &mut effects);
        assert_eq!(
            effects.len(),
            3,
            "reacquisition after disconnect announces the owner"
        );
    }

    #[test]
    fn bad_aim_waits_for_eighty_percent_of_the_magazine_and_damage_resets_it() {
        let tmpl = template();
        let ctx = owner();
        let mut state = State::default();
        state.friends.insert(ctx.net_id);
        let mut out = Vec::new();
        for _ in 0..7 {
            state.on_fired(&tmpl, &ctx, 0, 10, 1.0, &mut out);
        }
        assert!(out.is_empty(), "seven dry shots are below 0.8 * 10");
        state.on_damage();
        state.on_fired(&tmpl, &ctx, 0, 10, 1.1, &mut out);
        assert!(out.is_empty(), "taking damage resets the miss counter");
        for _ in 0..8 {
            state.on_fired(&tmpl, &ctx, 0, 10, 1.2, &mut out);
        }
        assert_eq!(out.len(), 1, "the eighth dry shot speaks once");
        let Effect::Rpc { payload, .. } = &out[0] else {
            panic!("voice lines are RPCs");
        };
        assert_eq!(payload[0], tmpl.manager);
        assert_eq!(payload[1], rpc::PLAY_LINE);
        assert_eq!(payload[2], Trigger::BadAim as u8);
        assert_eq!(payload[3], 7, "the extracted translation");
        assert_eq!(payload[4], priority::NORMAL);

        let mut chambered = Vec::new();
        for _ in 0..20 {
            state.on_fired(&tmpl, &ctx, 1, 10, 2.0, &mut chambered);
        }
        assert!(
            chambered.is_empty(),
            "a chambered shot never counts as bad aim"
        );
    }

    #[test]
    fn disconnect_forgets_the_friend() {
        let ctx = owner();
        let mut state = State::default();
        state.friends.insert(ctx.net_id);
        assert!(state.has_friendship(&ctx));
        state.clear_player(ctx.net_id);
        assert!(!state.has_friendship(&ctx));
    }

    #[test]
    fn collection_respects_role_team_and_generic_rules() {
        let collection = Collection {
            path_id: 1,
            avoid_repetition: false,
            role_lines: vec![(vec![roles::role::CLASS_D], true, false, vec![1])],
            team_lines: vec![(vec![roles::team::CLASS_D], false, vec![2])],
            generic_lines: vec![3],
        };
        assert_eq!(collection.compatible(roles::role::CLASS_D), vec![1, 2]);
        assert_eq!(collection.compatible(roles::role::SCIENTIST), vec![3]);
    }

    #[test]
    fn avoiding_repetition_exhausts_before_repeating() {
        let collection = Collection {
            path_id: 7,
            avoid_repetition: true,
            role_lines: Vec::new(),
            team_lines: Vec::new(),
            generic_lines: vec![10, 11],
        };
        let mut played = HashSet::new();
        let mut candidates: Vec<u8> = collection
            .compatible(roles::role::CLASS_D)
            .into_iter()
            .filter(|line| !played.contains(line))
            .collect();
        assert_eq!(candidates.len(), 2);
        played.insert(candidates.remove(0));
        assert_eq!(candidates.len(), 1);
        assert!(
            candidates
                .iter()
                .all(|line| played.contains(line) || *line != 10)
        );
    }
}
