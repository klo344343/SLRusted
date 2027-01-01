//! Player roles: assignment at round start (`RoleAssigner`, `HumanSpawner`) and the role sync
//! messages (`RoleSyncInfo`, `RoleSyncInfoPack`) with their spawn data.

use std::collections::{HashMap, HashSet};

use mirror_proto::NetworkWriter;
use rand::Rng;
use rand::seq::SliceRandom;

use crate::scp_spawner::{Candidate, Preferences, ScpSpawner};
use crate::waypoints::Waypoints;

pub const ROLE_SYNC_INFO: &str = "PlayerRoles.RoleSyncInfo";
pub const ROLE_SYNC_INFO_PACK: &str = "PlayerRoles.RoleSyncInfoPack";

/// `PlayerRoles.RoleSpawnFlags` (15.0): bit flags of `ServerSetRole`, serialized to the
/// owner as one byte (`PlayerRoleBase.Serialize`) ahead of the public spawn data.
pub mod spawn_flags {
    pub const NONE: u8 = 0;
    pub const ASSIGN_INVENTORY: u8 = 1;
    pub const USE_SPAWNPOINT: u8 = 2;
    /// 15.0 added this bit: the client shows the role intro/start screen only when set.
    pub const SHOW_INTRO_SCREEN: u8 = 4;
    /// `RoleSpawnFlags.All` is `-1` in C#; as a byte that is `0xFF`.
    pub const ALL: u8 = u8::MAX;
}

/// `PlayerRoles.RoleTypeId`.
pub mod role {
    pub const NONE: i8 = -1;
    pub const SCP_173: i8 = 0;
    pub const CLASS_D: i8 = 1;
    pub const SPECTATOR: i8 = 2;
    pub const SCP_106: i8 = 3;
    pub const NTF_SPECIALIST: i8 = 4;
    pub const SCP_049: i8 = 5;
    pub const SCIENTIST: i8 = 6;
    pub const SCP_079: i8 = 7;
    pub const CHAOS_CONSCRIPT: i8 = 8;
    pub const SCP_096: i8 = 9;
    pub const SCP_049_2: i8 = 10;
    pub const NTF_SERGEANT: i8 = 11;
    pub const NTF_CAPTAIN: i8 = 12;
    pub const NTF_PRIVATE: i8 = 13;
    pub const TUTORIAL: i8 = 14;
    pub const FACILITY_GUARD: i8 = 15;
    pub const SCP_939: i8 = 16;
    pub const CUSTOM_ROLE: i8 = 17;
    pub const CHAOS_RIFLEMAN: i8 = 18;
    pub const CHAOS_MARAUDER: i8 = 19;
    pub const CHAOS_REPRESSOR: i8 = 20;
    pub const OVERWATCH: i8 = 21;
    pub const FILMMAKER: i8 = 22;
    pub const SCP_3114: i8 = 23;
    pub const DESTROYED: i8 = 24;
    pub const FLAMINGO: i8 = 25;
    pub const ALPHA_FLAMINGO: i8 = 26;
    pub const ZOMBIE_FLAMINGO: i8 = 27;
    pub const NTF_FLAMINGO: i8 = 28;
    pub const CHAOS_FLAMINGO: i8 = 29;
    pub const SCP_953: i8 = 30;
    pub const DRIVABLE_CHAOS_CAR: i8 = 31;
}

/// `PlayerRoles.Team`.
pub mod team {
    pub const SCPS: u8 = 0;
    pub const FOUNDATION_FORCES: u8 = 1;
    pub const CHAOS_INSURGENCY: u8 = 2;
    pub const SCIENTISTS: u8 = 3;
    pub const CLASS_D: u8 = 4;
    pub const DEAD: u8 = 5;
    pub const OTHER_ALIVE: u8 = 6;
    pub const FLAMINGOS: u8 = 7;
}

/// `RoleTypeId` names, by value from -1 (None) on.
const ROLE_NAMES: [&str; 33] = [
    "None",
    "Scp173",
    "ClassD",
    "Spectator",
    "Scp106",
    "NtfSpecialist",
    "Scp049",
    "Scientist",
    "Scp079",
    "ChaosConscript",
    "Scp096",
    "Scp0492",
    "NtfSergeant",
    "NtfCaptain",
    "NtfPrivate",
    "Tutorial",
    "FacilityGuard",
    "Scp939",
    "CustomRole",
    "ChaosRifleman",
    "ChaosMarauder",
    "ChaosRepressor",
    "Overwatch",
    "Filmmaker",
    "Scp3114",
    "Destroyed",
    "Flamingo",
    "AlphaFlamingo",
    "ZombieFlamingo",
    "NtfFlamingo",
    "ChaosFlamingo",
    "Scp953",
    "DrivableChaosCar",
];

/// The `RoleTypeId` name of a role.
pub fn role_name(r: i8) -> &'static str {
    ROLE_NAMES
        .get((r as i32 + 1) as usize)
        .copied()
        .unwrap_or("?")
}

/// `PlayerRoleBase.RoleName`: the translated name of the role, or its custom one when it
/// implements `ICustomNameRole` (the Filmmaker). The translations are not extracted, so this is
/// the `RoleTypeId` name ("Filmmaker") for every other role.
pub fn role_display_name(r: i8) -> &'static str {
    match r {
        role::FILMMAKER => "Film Maker",
        _ => role_name(r),
    }
}

/// `CassieScpTerminationAnnouncement.ConvertSCP`: splits `PlayerRoleBase.RoleName` on '-' and
/// takes its second part, then spaces every character for TTS. The translations are not
/// extracted, so the SCP number comes from the `RoleTypeId` name (`Scp173` → `SCP-173`).
/// Zombies use `SCP-049-2`, which the native split shortens to `049`.
pub fn cassie_scp_number(r: i8) -> (&'static str, &'static str) {
    match r {
        role::SCP_173 => ("173", "1 7 3 "),
        role::SCP_106 => ("106", "1 0 6 "),
        role::SCP_049 | role::SCP_049_2 => ("049", "0 4 9 "),
        role::SCP_096 => ("096", "0 9 6 "),
        role::SCP_079 => ("079", "0 7 9 "),
        role::SCP_939 => ("939", "9 3 9 "),
        role::SCP_953 => ("953", "9 5 3 "),
        role::SCP_3114 => ("3114", "3 1 1 4 "),
        // `ConvertSCP` logs the missing translation and falls back to 404.
        _ => ("404", "4 0 4 "),
    }
}

/// `IObfuscatedRole.GetRoleForUser`: the role a receiver is told `target` has.
///
/// `OverwatchRole` is the only obfuscated role: the player itself and the holders of
/// `PlayerPermissions.GameplayData` see `Overwatch`; everyone else is told its base role,
/// `Spectator` (`OverwatchRole.GetRoleForUser`).
pub fn visible_role(target: i8, receiver_is_target: bool, receiver_has_gameplay_data: bool) -> i8 {
    if target == role::OVERWATCH && !receiver_is_target && !receiver_has_gameplay_data {
        role::SPECTATOR
    } else {
        target
    }
}

/// A role by name (case-insensitive) or number, like the `forceclass` command takes it.
pub fn parse_role(s: &str) -> Option<i8> {
    if let Ok(n) = s.parse::<i8>() {
        return ((n as i32 + 1) >= 0 && ((n as i32 + 1) as usize) < ROLE_NAMES.len()).then_some(n);
    }
    ROLE_NAMES
        .iter()
        .position(|n| n.eq_ignore_ascii_case(s))
        .map(|i| i as i8 - 1)
}

/// `Team.GetFaction`: SCPs, Foundation staff (forces, scientists), Foundation enemies (chaos,
/// Class-D), the rest unclassified and the flamingos. Returned in the enum's order
/// (`Faction.SCP`, `FoundationStaff`, `FoundationEnemy`, `Unclassified`, `Flamingos`).
pub fn faction(team: i32) -> u8 {
    match team {
        0 => 0,
        1 | 3 => 1,
        2 | 4 => 2,
        7 => 4,
        _ => 3,
    }
}

/// `HitboxIdentity.IsEnemy(Team, Team)`: never the dead, never two SCPs, otherwise players of
/// different factions.
pub fn is_enemy(a: i32, b: i32) -> bool {
    // Team.Dead = 5; Team.SCPs = 0.
    if a == 5 || b == 5 || (a == 0 && b == 0) {
        return false;
    }
    faction(a) != faction(b)
}

/// The SCP roles with a first person body (`FpcStandardScp`), SCP-049-2 included.
pub fn is_scp(r: i8) -> bool {
    matches!(
        r,
        role::SCP_173
            | role::SCP_106
            | role::SCP_049
            | role::SCP_049_2
            | role::SCP_096
            | role::SCP_939
            | role::SCP_3114
            | role::SCP_953
    )
}

/// `IFpcRole`: humans and the `FpcStandardScp` roles (SCP-079 has no body). The flamingo
/// variants (`Scp1507Role`) have a first person body too.
pub fn is_fpc(r: i8) -> bool {
    is_human(r) || is_scp(r) || is_flamingo(r)
}

/// `PlayerRolesUtils.IsFlamingo`: the SCP-1507 role family (any team).
pub fn is_flamingo(r: i8) -> bool {
    matches!(
        r,
        role::FLAMINGO
            | role::ALPHA_FLAMINGO
            | role::ZOMBIE_FLAMINGO
            | role::NTF_FLAMINGO
            | role::CHAOS_FLAMINGO
    )
}

/// Roles whose native role class implements `ISpectatableRole`.
pub fn is_spectatable(r: i8) -> bool {
    is_human(r)
        || is_scp(r)
        || r == role::SCP_079
        || matches!(
            r,
            role::FLAMINGO
                | role::ALPHA_FLAMINGO
                | role::ZOMBIE_FLAMINGO
                | role::NTF_FLAMINGO
                | role::CHAOS_FLAMINGO
        )
}

/// Nine-Tailed Fox roles.
pub fn is_ntf(r: i8) -> bool {
    matches!(
        r,
        role::NTF_SPECIALIST | role::NTF_SERGEANT | role::NTF_CAPTAIN | role::NTF_PRIVATE
    )
}

/// Chaos Insurgency roles.
pub fn is_chaos(r: i8) -> bool {
    matches!(
        r,
        role::CHAOS_CONSCRIPT | role::CHAOS_RIFLEMAN | role::CHAOS_MARAUDER | role::CHAOS_REPRESSOR
    )
}

/// `HumanRole`s (they have an inventory).
pub fn is_human(r: i8) -> bool {
    matches!(
        r,
        role::CLASS_D | role::SCIENTIST | role::TUTORIAL | role::FACILITY_GUARD
    ) || is_ntf(r)
        || is_chaos(r)
}

/// The teams of the `HumanRole`s (what `Scp079ScannerTracker` and the blocking rewards track).
pub fn is_human_team(t: i32) -> bool {
    matches!(
        t as u8,
        team::CLASS_D | team::SCIENTISTS | team::FOUNDATION_FORCES | team::CHAOS_INSURGENCY
    )
}

/// `HumanRole.UsesUnitNames`: Foundation Forces carry a unit name id.
pub fn uses_unit_names(r: i8) -> bool {
    r == role::FACILITY_GUARD || is_ntf(r)
}

/// `PlayerRolesUtils.GetTeam` for a role id (the static role-to-team mapping the spawn data
/// also carries). Dead/unknown roles are `Team.Dead`.
pub fn team_of(r: i8) -> u8 {
    match r {
        role::CLASS_D => team::CLASS_D,
        role::SCIENTIST => team::SCIENTISTS,
        role::FACILITY_GUARD
        | role::NTF_SPECIALIST
        | role::NTF_SERGEANT
        | role::NTF_CAPTAIN
        | role::NTF_PRIVATE => team::FOUNDATION_FORCES,
        role::CHAOS_CONSCRIPT
        | role::CHAOS_RIFLEMAN
        | role::CHAOS_MARAUDER
        | role::CHAOS_REPRESSOR => team::CHAOS_INSURGENCY,
        role::SCP_173
        | role::SCP_106
        | role::SCP_049
        | role::SCP_049_2
        | role::SCP_096
        | role::SCP_079
        | role::SCP_939
        | role::SCP_3114
        | role::SCP_953
        // `PlayerRolesUtils.IsFlamingo` lists `ZombieFlamingo` under `Team.SCPs`.
        | role::ZOMBIE_FLAMINGO => team::SCPS,
        // The other `Scp1507Role` prefabs carry their own `_team`: the plain and alpha
        // variants are `Team.Flamingos`, the NTF and Chaos variants join their factions.
        role::FLAMINGO | role::ALPHA_FLAMINGO => team::FLAMINGOS,
        role::NTF_FLAMINGO => team::FOUNDATION_FORCES,
        role::CHAOS_FLAMINGO => team::CHAOS_INSURGENCY,
        role::TUTORIAL | role::CUSTOM_ROLE => team::OTHER_ALIVE,
        _ => team::DEAD,
    }
}

/// Roles whose spawn data is ported, including reinforcement humans changed by the console.
///
/// The Filmmaker has no spawn data either: its class is `Team.Dead` with no first person body,
/// no health and no spawnpoint, like a spectator. SCP-079 writes no spawn data at all
/// (`Scp079Role` implements neither spawn data writer interface).
pub fn is_supported(role: i8) -> bool {
    is_scp(role)
        || is_human(role)
        || is_flamingo(role)
        // The Chaos car is a relay-only role (`ChaosCarSynchronizer` rebroadcast);
        // its data is ported even though it has no FPC body or health bar.
        || role == role::DRIVABLE_CHAOS_CAR
        || matches!(
            role,
            role::NONE | role::SPECTATOR | role::OVERWATCH | role::FILMMAKER | role::SCP_079
        )
}

/// A player's current role and where it stands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayerRole {
    pub role: i8,
    pub position: [f32; 3],
    /// `FpcMouseLook.CurrentHorizontal`, degrees.
    pub yaw: f32,
    /// `HumanRole.UnitNameId`, assigned when the role is set.
    pub unit_name_id: u8,
    /// `PlayerRoleManager.ServerSetRole`'s `RoleChangeReason`, synced by `Scp1507Role`
    /// (`WritePublicSpawnData` prepends it). Defaults to `RoundStart`.
    pub spawn_reason: u8,
    /// `PlayerRoleBase.ServerSpawnFlags` (`(byte)RoleSpawnFlags`): sent to the owner ahead
    /// of the public spawn data; the client gates the intro screen on `ShowIntroScreen`.
    pub spawn_flags: u8,
}

impl Default for PlayerRole {
    fn default() -> Self {
        Self {
            role: role::NONE,
            position: [0.0; 3],
            yaw: 0.0,
            unit_name_id: 0,
            spawn_reason: crate::roles::change_reason::ROUND_START,
            spawn_flags: spawn_flags::ALL,
        }
    }
}

/// `PlayerRoles.RoleChangeReason`.
pub mod change_reason {
    pub const NONE: u8 = 0;
    pub const ROUND_START: u8 = 1;
    pub const LATE_JOIN: u8 = 2;
    pub const RESPAWN: u8 = 3;
    pub const DIED: u8 = 4;
    pub const ESCAPED: u8 = 5;
    pub const REVIVED: u8 = 6;
    pub const REMOTE_ADMIN: u8 = 7;
    pub const DESTROYED: u8 = 8;
    pub const RESPAWN_MINIWAVE: u8 = 9;
    pub const ITEM_USAGE: u8 = 10;
    pub const RESURRECTED: u8 = 11;
}

impl PlayerRole {
    /// `PlayerRolesUtils.IsAlive`: everything but `Team.Dead`.
    pub fn is_alive(&self) -> bool {
        !matches!(
            self.role,
            role::NONE | role::SPECTATOR | role::OVERWATCH | role::FILMMAKER | role::DESTROYED
        )
    }
}

/// `FpcMouseLook.GetSyncValues` (waypoint 0): yaw mapped to 0..65535.
pub(crate) fn sync_horizontal(yaw: f32) -> u16 {
    let mut y = yaw % 360.0;
    if y < 0.0 {
        y += 360.0;
    }
    ((y / 360.0).clamp(0.0, 1.0) * 65535.0).round_ties_even() as u16
}

/// `RoleSyncInfo.Write` for `target` as `receiver` sees it: the role the receiver is told
/// (`visible_role`), then the spawn data of the target's own role (`RoleSyncInfo` keeps the
/// role object of the target even when the role it writes is obfuscated).
/// `zombie` is `ZombieRole`'s `_syncMaxHealth` / `_showConfirmationBox` when the target is one.
pub fn write_role_sync(
    w: &mut NetworkWriter,
    target_net_id: u32,
    r: &PlayerRole,
    receiver_is_target: bool,
    receiver_has_gameplay_data: bool,
    waypoints: &Waypoints,
    zombie: Option<(u16, bool)>,
) {
    write_role_sync_with_screen(
        w,
        target_net_id,
        r,
        receiver_is_target,
        receiver_has_gameplay_data,
        waypoints,
        zombie,
        None,
    );
}

/// All role-change paths, including death, share the owner's flags header.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_role_sync_with_screen(
    w: &mut NetworkWriter,
    target_net_id: u32,
    r: &PlayerRole,
    receiver_is_target: bool,
    receiver_has_gameplay_data: bool,
    waypoints: &Waypoints,
    zombie: Option<(u16, bool)>,
    death_screen: Option<&[u8]>,
) {
    w.write_u32(target_net_id).write_i8(visible_role(
        r.role,
        receiver_is_target,
        receiver_has_gameplay_data,
    ));
    // `PlayerRoleBase.Serialize(writer, isReceiverOwner)`: the spawn flags byte goes
    // to the owner only, ahead of the public (and private) spawn data.
    if receiver_is_target {
        w.write_u8(r.spawn_flags);
    }
    match r.role {
        x if is_flamingo(x) => {
            // Scp1507Role.WritePublicSpawnData: the spawn reason byte, then the base data.
            w.write_u8(r.spawn_reason);
            let position = waypoints.relative(r.position);
            position.write(w);
            w.write_u16(sync_horizontal(r.yaw));
        }
        x if is_human(x) || is_scp(x) => {
            // HumanRole: Foundation Forces carry a unit name id.
            if uses_unit_names(r.role) {
                w.write_u8(r.unit_name_id);
            }
            // ZombieRole.WritePublicSpawnData prepends its two fields to the FPC spawn data.
            if r.role == role::SCP_049_2 {
                let (max, confirm) = zombie.unwrap_or((0, false));
                w.write_u16(max).write_bool(confirm);
            }
            // FpcStandardRoleBase.WritePublicSpawnData uses GetSyncValues(0), not
            // the position waypoint used by ordinary movement updates.
            let position = waypoints.relative(r.position);
            position.write(w);
            w.write_u16(sync_horizontal(r.yaw));
        }
        role::SPECTATOR | role::OVERWATCH if receiver_is_target => {
            // SpectatorRole.WritePrivateSpawnData: only the dying owner gets the handler.
            w.write_bytes(match (r.role, death_screen) {
                (role::SPECTATOR, Some(screen)) => screen,
                _ => &[0], // SpectatorSpawnReason.None
            });
        }
        _ => {}
    }
}

/// `RoleSyncInfoPack.WritePlayers`: every player's role as the receiver sees it, `AllHubs`
/// order. `zombie_health` carries `ZombieRole._syncMaxHealth` / `_showConfirmationBox` by net id.
pub fn write_role_pack(
    w: &mut NetworkWriter,
    players: &[(u32, PlayerRole)],
    receiver_net_id: u32,
    receiver_has_gameplay_data: bool,
    waypoints: &Waypoints,
    zombie_health: &HashMap<u32, (u16, bool)>,
) {
    w.write_u16(players.len() as u16);
    for (net_id, r) in players {
        write_role_sync(
            w,
            *net_id,
            r,
            *net_id == receiver_net_id,
            receiver_has_gameplay_data,
            waypoints,
            zombie_health.get(net_id).copied(),
        );
    }
}

/// Default `team_respawn_queue`.
pub const DEFAULT_TEAM_QUEUE: &str = "4034134031441404134041434414";
/// `ScpSpawner.MaxSpawnableScps`: the ISpawnableScp roles.
const MAX_SPAWNABLE_SCPS: usize = crate::scp_spawner::SPAWNABLE_SCPS.len();

/// `HumanSpawner.RoleHistory`: the last five round start roles of a user.
#[derive(Default)]
struct RoleHistory {
    clock: usize,
    history: [Option<i8>; 5],
}

/// PersistentOverwatchTracker is server-lifetime state. Authenticated users
/// keep their request across reconnects; unauthenticated players only retain
/// it for the same live transport connection.
pub(crate) struct PersistentOverwatch {
    enabled: bool,
    accounts: HashSet<String>,
    local_connections: HashSet<sl_net::ConnectionId>,
}

impl Default for PersistentOverwatch {
    fn default() -> Self {
        Self {
            enabled: true,
            accounts: HashSet::new(),
            local_connections: HashSet::new(),
        }
    }
}

impl PersistentOverwatch {
    pub fn configure(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.accounts.clear();
            self.local_connections.clear();
        }
    }

    pub fn tracks(&self, conn: sl_net::ConnectionId, user_id: Option<&str>) -> bool {
        self.enabled
            && match user_id {
                Some(id) => self.accounts.contains(id),
                None => self.local_connections.contains(&conn),
            }
    }

    pub fn on_disconnected(&mut self, conn: sl_net::ConnectionId) {
        self.local_connections.remove(&conn);
    }

    pub fn on_role_change(
        &mut self,
        conn: sl_net::ConnectionId,
        user_id: Option<&str>,
        previous: i8,
        next: i8,
        round_start: bool,
    ) {
        if !self.enabled {
            return;
        }
        if previous == role::OVERWATCH && !matches!(next, role::NONE | role::DESTROYED) {
            match user_id {
                Some(id) => self.accounts.remove(id),
                None => self.local_connections.remove(&conn),
            };
        } else if next == role::OVERWATCH && !round_start {
            match user_id {
                Some(id) => self.accounts.insert(id.to_owned()),
                None => self.local_connections.insert(conn),
            };
        }
    }
}

/// Round start role assignment.
#[derive(Default)]
pub struct RoleAssigner {
    history: HashMap<String, RoleHistory>,
    scps: ScpSpawner,
    human_queue: Vec<i8>,
    human_queue_cursor: usize,
}

/// The result of an assignment.
#[derive(Debug, Default)]
pub struct Assignment {
    /// (player index, role), SCPs first.
    pub roles: Vec<(usize, i8)>,
    /// SCP slots in the queue.
    pub scp_slots: usize,
    /// SCPs picked that are not ported yet; their players were given human roles.
    pub unserved_scps: Vec<i8>,
    /// `RoleAssigner.ScpsOverflowing`: more SCP slots than SCP roles.
    pub scps_overflowing: bool,
    /// Fraction added to the shield maximum by `RoleAssigner.ScpOverflowMaxHsMultiplier`.
    pub scp_shield_overflow_bonus: f32,
}

impl RoleAssigner {
    pub(crate) fn set_scp_tickets_file(&mut self, file: Option<std::path::PathBuf>) {
        self.scps.set_tickets_file(file);
    }

    pub(crate) fn take_scp_ticket_warning(&mut self) -> Option<String> {
        self.scps.take_ticket_warning()
    }

    /// Mirrors `Session::set_scp953`: without valid disguise data SCP-953 stays
    /// out of the round-start pool instead of spawning uninitialized.
    pub fn set_scp953_available(&mut self, available: bool) {
        self.scps.set_scp953_available(available);
    }

    /// `HumanSpawner.NextHumanRoleToSpawn`, shared by initial and late human assignments.
    pub(crate) fn next_human_role(&mut self) -> Option<i8> {
        let role = *self.human_queue.get(self.human_queue_cursor)?;
        self.human_queue_cursor = (self.human_queue_cursor + 1) % self.human_queue.len();
        Some(role)
    }

    /// `RoleAssigner.OnRoundStarted` for the eligible players (`CheckPlayer`): user ids and SCP
    /// preferences in `AllHubs` order. Returns indices into `players`.
    pub fn assign(
        &mut self,
        players: &[(String, Option<Preferences>)],
        queue: &str,
        allow_scp_overflow: bool,
        active_holiday: i32,
        rng: &mut impl Rng,
    ) -> Assignment {
        let total: Vec<u8> = queue
            .bytes()
            .filter_map(|c| c.checked_sub(b'0'))
            .filter(|t| *t <= 7)
            .collect();
        self.human_queue = total
            .iter()
            .copied()
            .filter(|&t| t != team::SCPS)
            .map(|t| match t {
                team::FOUNDATION_FORCES => role::FACILITY_GUARD,
                team::SCIENTISTS => role::SCIENTIST,
                _ => role::CLASS_D,
            })
            .collect();
        self.human_queue_cursor = 0;
        if total.is_empty() {
            return Assignment::default();
        }
        let mut result = Assignment::default();
        for j in 0..players.len() {
            if total[j % total.len()] == team::SCPS {
                result.scp_slots += 1;
                if result.scp_slots == MAX_SPAWNABLE_SCPS && !allow_scp_overflow {
                    result.scps_overflowing = true;
                    result.scp_shield_overflow_bonus = (players.len() - j) as f32 * 0.05;
                    break;
                }
            }
        }
        // ScpSpawner.SpawnScps.
        let candidates: Vec<Candidate> = players
            .iter()
            .map(|(u, p)| Candidate {
                user_id: u,
                preferences: p.as_ref(),
            })
            .collect();
        let mut unassigned: Vec<usize> = (0..players.len()).collect();
        for (index, scp) in self
            .scps
            .spawn_scps(&candidates, result.scp_slots, active_holiday, rng)
        {
            if is_supported(scp) {
                result.roles.push((index, scp));
                unassigned.retain(|&i| i != index);
            } else {
                result.unserved_scps.push(scp);
            }
        }
        // HumanSpawner.SpawnHumans samples the queue before shuffling the roles.
        let mut roles: Vec<i8> = (0..unassigned.len())
            .map_while(|_| self.next_human_role())
            .collect();
        roles.shuffle(rng);
        for r in roles {
            // AssignHumanRoleToRandomPlayer: among those who had this role least recently.
            let count = |user: &str| {
                self.history
                    .get(user)
                    .map_or(0, |h| h.history.iter().filter(|x| **x == Some(r)).count())
            };
            let Some(min) = unassigned.iter().map(|&i| count(&players[i].0)).min() else {
                break;
            };
            let candidates: Vec<usize> = unassigned
                .iter()
                .copied()
                .filter(|&i| count(&players[i].0) == min)
                .collect();
            let &pick = candidates.choose(rng).unwrap();
            unassigned.retain(|&i| i != pick);
            let h = self.history.entry(players[pick].0.clone()).or_default();
            h.history[h.clock % 5] = Some(r);
            h.clock += 1;
            result.roles.push((pick, r));
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_names() {
        assert_eq!(parse_role("scientist"), Some(role::SCIENTIST));
        assert_eq!(parse_role("FacilityGuard"), Some(role::FACILITY_GUARD));
        assert_eq!(parse_role("-1"), Some(role::NONE));
        assert_eq!(parse_role("29"), Some(29));
        assert_eq!(parse_role("30"), Some(role::SCP_953));
        assert_eq!(parse_role("31"), Some(role::DRIVABLE_CHAOS_CAR));
        assert_eq!(parse_role("32"), None);
        assert_eq!(parse_role("scp953"), Some(role::SCP_953));
        assert_eq!(parse_role("Janitor"), None);
        assert_eq!(role_name(role::CLASS_D), "ClassD");
    }

    #[test]
    fn role_team_mapping_matches_pb2_role_templates() {
        use crate::roles::team;
        // `Scp953Role` is an `FpcStandardScp` (Team.SCPs) and was falling through to Dead.
        assert_eq!(team_of(role::SCP_953), team::SCPS);
        // `PlayerRolesUtils.IsFlamingo`: the 1507 family is split across four teams.
        assert_eq!(team_of(role::FLAMINGO), team::FLAMINGOS);
        assert_eq!(team_of(role::ALPHA_FLAMINGO), team::FLAMINGOS);
        assert_eq!(team_of(role::ZOMBIE_FLAMINGO), team::SCPS);
        assert_eq!(team_of(role::NTF_FLAMINGO), team::FOUNDATION_FORCES);
        assert_eq!(team_of(role::CHAOS_FLAMINGO), team::CHAOS_INSURGENCY);
        // Unchanged roles.
        assert_eq!(team_of(role::SCP_173), team::SCPS);
        assert_eq!(team_of(role::SCP_049_2), team::SCPS);
        assert_eq!(team_of(role::CLASS_D), team::CLASS_D);
        assert_eq!(team_of(role::NTF_CAPTAIN), team::FOUNDATION_FORCES);
        assert_eq!(team_of(role::TUTORIAL), team::OTHER_ALIVE);
        assert_eq!(team_of(role::SPECTATOR), team::DEAD);
    }

    #[test]
    fn spectatable_roles_match_native_role_implementers() {
        for role_id in [
            role::SCP_173,
            role::CLASS_D,
            role::SCP_106,
            role::NTF_SPECIALIST,
            role::SCP_049,
            role::SCIENTIST,
            role::SCP_079,
            role::CHAOS_CONSCRIPT,
            role::SCP_096,
            role::SCP_049_2,
            role::NTF_SERGEANT,
            role::NTF_CAPTAIN,
            role::NTF_PRIVATE,
            role::TUTORIAL,
            role::FACILITY_GUARD,
            role::SCP_939,
            role::CHAOS_RIFLEMAN,
            role::CHAOS_MARAUDER,
            role::CHAOS_REPRESSOR,
            role::SCP_3114,
            role::FLAMINGO,
            role::ALPHA_FLAMINGO,
            role::ZOMBIE_FLAMINGO,
            role::NTF_FLAMINGO,
            role::CHAOS_FLAMINGO,
        ] {
            assert!(is_spectatable(role_id), "role id {role_id}");
        }
        for role_id in [
            role::NONE,
            role::SPECTATOR,
            role::OVERWATCH,
            role::FILMMAKER,
            role::DESTROYED,
        ] {
            assert!(!is_spectatable(role_id), "role id {role_id}");
        }
    }

    #[test]
    fn queue_and_history() {
        let mut a = RoleAssigner::default();
        let mut rng = rand::thread_rng();
        let one = a.assign(
            &[("a@steam".into(), None)],
            DEFAULT_TEAM_QUEUE,
            false,
            crate::seasonal::holiday::NONE,
            &mut rng,
        );
        assert_eq!(
            (one.roles.clone(), one.scp_slots),
            (vec![(0, role::CLASS_D)], 0)
        );
        let players: Vec<(String, Option<Preferences>)> = ["a@steam", "b@steam", "c@steam"]
            .iter()
            .map(|u| (u.to_string(), None))
            .collect();
        let three = a.assign(
            &players,
            DEFAULT_TEAM_QUEUE,
            false,
            crate::seasonal::holiday::NONE,
            &mut rng,
        );
        // Queue 4,0,3: one SCP, then humans for the two others from 4,3 (ClassD, scientist).
        assert_eq!(three.scp_slots, 1);
        assert_eq!(three.roles.len(), 3);
        assert!(is_scp(three.roles[0].1));
        let mut humans: Vec<i8> = three.roles[1..].iter().map(|(_, r)| *r).collect();
        humans.sort();
        assert_eq!(humans, vec![role::CLASS_D, role::SCIENTIST]);
    }

    #[test]
    fn pb2_scp_overflow_starts_at_the_eighth_catalog_role() {
        let players: Vec<_> = (0..10).map(|id| (format!("user{id}"), None)).collect();
        let mut assigner = RoleAssigner::default();
        assigner.set_scp953_available(true);
        let mut rng = rand::thread_rng();
        let before = assigner.assign(
            &players[..7],
            "0000000004",
            false,
            crate::seasonal::holiday::NONE,
            &mut rng,
        );
        assert_eq!(before.scp_slots, 7);
        assert!(!before.scps_overflowing);
        let capped = assigner.assign(
            &players,
            "0000000004",
            false,
            crate::seasonal::holiday::NONE,
            &mut rng,
        );
        assert_eq!(capped.scp_slots, 8);
        assert!(capped.scps_overflowing);
        assert_eq!(capped.scp_shield_overflow_bonus, 3.0_f32 * 0.05);
        let allowed = assigner.assign(
            &players,
            "0000000004",
            true,
            crate::seasonal::holiday::NONE,
            &mut rng,
        );
        assert_eq!(allowed.scp_slots, 9);
        assert!(!allowed.scps_overflowing);
    }

    #[test]
    fn late_join_continues_the_round_start_human_queue() {
        let mut assigner = RoleAssigner::default();
        let mut rng = rand::thread_rng();
        let players = [("one".into(), None), ("two".into(), None)];
        let assigned = assigner.assign(
            &players,
            "4x013",
            false,
            crate::seasonal::holiday::NONE,
            &mut rng,
        );
        assert_eq!(assigned.scp_slots, 1);
        assert!(assigned.roles.iter().any(|&(_, r)| r == role::CLASS_D));
        assert_eq!(assigner.next_human_role(), Some(role::FACILITY_GUARD));
        assert_eq!(assigner.next_human_role(), Some(role::SCIENTIST));
        assert_eq!(assigner.next_human_role(), Some(role::CLASS_D));

        assigner.assign(
            &players[..1],
            "31",
            false,
            crate::seasonal::holiday::NONE,
            &mut rng,
        );
        assert_eq!(assigner.next_human_role(), Some(role::FACILITY_GUARD));
    }

    #[test]
    fn spawn_data_layout() {
        let w = Waypoints::from_net_ids(vec![(5, [0.0; 3])]);
        let mut out = NetworkWriter::new();
        write_role_sync(
            &mut out,
            7,
            &PlayerRole {
                role: role::CLASS_D,
                position: [1.0, 0.0, 0.0],
                yaw: 180.0,
                unit_name_id: 0,
                ..Default::default()
            },
            false,
            false,
            &w,
            None,
        );
        assert_eq!(
            out.as_bytes(),
            &[7, 0, 0, 0, 1, 32, 0, 1, 0, 0, 0, 0, 0x00, 0x80]
        );
        let mut spectator = NetworkWriter::new();
        write_role_sync(
            &mut spectator,
            7,
            &PlayerRole {
                role: role::SPECTATOR,
                ..Default::default()
            },
            true,
            false,
            &w,
            None,
        );
        assert_eq!(spectator.as_bytes(), &[7, 0, 0, 0, 2, 0xFF, 0]);
        // The owner also gets the spawn flags byte (`PlayerRoleBase.Serialize`)
        // ahead of the unit id and the FPC spawn data; other receivers do not.
        let mut owner = NetworkWriter::new();
        write_role_sync(
            &mut owner,
            7,
            &PlayerRole {
                role: role::CLASS_D,
                position: [1.0, 0.0, 0.0],
                yaw: 180.0,
                spawn_flags: spawn_flags::ASSIGN_INVENTORY | spawn_flags::USE_SPAWNPOINT,
                ..Default::default()
            },
            true,
            false,
            &w,
            None,
        );
        assert_eq!(
            owner.as_bytes(),
            &[7, 0, 0, 0, 1, 3, 32, 0, 1, 0, 0, 0, 0, 0x00, 0x80]
        );
    }

    #[test]
    fn role_sync_writes_world_look_on_rotated_waypoints() {
        let mut waypoints = Waypoints::default();
        let id = waypoints
            .add_toy_waypoint(
                [0.0; 3],
                crate::geometry::yaw_rotation(90.0),
                [20.0; 3],
                0.0,
                false,
            )
            .unwrap();
        let position = [0.0, 0.0, 1.0];
        let yaw = 135.0;
        assert_eq!(waypoints.relative(position).waypoint, id);
        assert_ne!(
            sync_horizontal(waypoints.relative_yaw(id, yaw)),
            sync_horizontal(yaw)
        );
        for role in [role::CLASS_D, role::SCP_953, role::FLAMINGO] {
            let r = PlayerRole {
                role,
                position,
                yaw,
                ..Default::default()
            };
            for owner in [false, true] {
                let mut out = NetworkWriter::new();
                write_role_sync(&mut out, 9, &r, owner, false, &waypoints, None);
                assert!(
                    out.as_bytes()
                        .ends_with(&sync_horizontal(yaw).to_le_bytes())
                );
            }
        }
    }

    #[test]
    fn filmmaker_is_a_dead_role() {
        assert!(is_supported(role::FILMMAKER));
        assert!(!is_fpc(role::FILMMAKER));
        assert!(!is_spectatable(role::FILMMAKER));
        assert!(
            !PlayerRole {
                role: role::FILMMAKER,
                ..Default::default()
            }
            .is_alive()
        );
        // `FilmmakerRole.CustomRoleName`; every other role keeps the `RoleTypeId` name.
        assert_eq!(role_display_name(role::FILMMAKER), "Film Maker");
        assert_eq!(role_name(role::FILMMAKER), "Filmmaker");
        assert_eq!(role_display_name(role::CLASS_D), "ClassD");
    }

    #[test]
    fn persistent_overwatch_follows_the_account_but_not_a_reused_local_connection() {
        let mut tracker = PersistentOverwatch::default();
        tracker.on_role_change(1, Some("player@steam"), role::NONE, role::OVERWATCH, false);
        tracker.on_role_change(
            1,
            Some("player@steam"),
            role::OVERWATCH,
            role::DESTROYED,
            false,
        );
        tracker.on_disconnected(1);
        assert!(tracker.tracks(2, Some("player@steam")));
        assert!(!tracker.tracks(1, Some("other@steam")));

        tracker.on_role_change(2, Some("player@steam"), role::NONE, role::OVERWATCH, true);
        assert!(tracker.tracks(2, Some("player@steam")));
        tracker.on_role_change(
            2,
            Some("player@steam"),
            role::OVERWATCH,
            role::SPECTATOR,
            false,
        );
        assert!(!tracker.tracks(2, Some("player@steam")));

        tracker.on_role_change(3, None, role::NONE, role::OVERWATCH, true);
        assert!(!tracker.tracks(3, None));
        tracker.on_role_change(3, None, role::NONE, role::OVERWATCH, false);
        assert!(tracker.tracks(3, None));
        tracker.on_disconnected(3);
        assert!(!tracker.tracks(3, None));
        tracker.configure(false);
        tracker.on_role_change(4, None, role::NONE, role::OVERWATCH, false);
        assert!(!tracker.tracks(4, None));
    }

    #[test]
    fn overwatch_role_is_obfuscated() {
        assert_eq!(visible_role(role::OVERWATCH, true, false), role::OVERWATCH);
        assert_eq!(visible_role(role::OVERWATCH, false, true), role::OVERWATCH);
        assert_eq!(visible_role(role::OVERWATCH, false, false), role::SPECTATOR);
        assert_eq!(visible_role(role::CLASS_D, false, false), role::CLASS_D);

        let w = Waypoints::default();
        let overwatch = PlayerRole {
            role: role::OVERWATCH,
            ..Default::default()
        };
        // `OverwatchRole` writes no public spawn data: only the obfuscated role follows.
        let mut to_others = NetworkWriter::new();
        write_role_sync(&mut to_others, 9, &overwatch, false, false, &w, None);
        assert_eq!(to_others.as_bytes(), &[9, 0, 0, 0, 2]);
        let mut to_privileged = NetworkWriter::new();
        write_role_sync(&mut to_privileged, 9, &overwatch, false, true, &w, None);
        assert_eq!(to_privileged.as_bytes(), &[9, 0, 0, 0, 21]);
        // The owner is told its role and gets the flags byte plus the private
        // spawn data (no death screen).
        let mut to_owner = NetworkWriter::new();
        write_role_sync(&mut to_owner, 9, &overwatch, true, false, &w, None);
        assert_eq!(to_owner.as_bytes(), &[9, 0, 0, 0, 21, 0xFF, 0]);

        let mut pack = NetworkWriter::new();
        write_role_pack(
            &mut pack,
            &[
                (9, overwatch),
                (
                    10,
                    PlayerRole {
                        role: role::CLASS_D,
                        ..Default::default()
                    },
                ),
            ],
            10,
            false,
            &w,
            &HashMap::new(),
        );
        assert_eq!(pack.as_bytes()[..7], [2, 0, 9, 0, 0, 0, 2]);
        let mut privileged_pack = NetworkWriter::new();
        write_role_pack(
            &mut privileged_pack,
            &[(9, overwatch)],
            10,
            true,
            &w,
            &HashMap::new(),
        );
        assert_eq!(privileged_pack.as_bytes(), &[1, 0, 9, 0, 0, 0, 21]);
    }
}
