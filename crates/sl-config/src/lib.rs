//! Server configuration: `slrusted.toml` plus the game's `config_gameplay.txt`.
//!
//! Every setting has a default; a missing file is created with commented examples based on
//! [`TEMPLATE`]. Unknown keys are errors, so typos do not go unnoticed. The game's own config is
//! read through [`gameplay`] and layered under the TOML settings (see its module docs for the
//! precedence).

pub mod gameplay;
pub mod reload;
pub mod sharing;
pub mod slforge;

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// The legacy, fully populated configuration template, also used for commented examples.
pub const TEMPLATE: &str = r#"# SL: Rusted server configuration.
# Command line flags (see --help) override these settings.

[network]
# Address to listen on: 0.0.0.0 for every IPv4 interface, :: for IPv6 (and IPv4 where the
# system allows dual stack), 127.0.0.1 for this machine only, or one interface's address.
bind = "0.0.0.0"
# UDP port.
port = 7777
# Player slots (max_players).
slots = 20
# Send rate in ticks per second (server_tickrate).
tickrate = 60
# Authenticate players through the Central Server. false: offline mode (clients must be
# offline too).
online = true

[world]
# Extracted game data (see README: tools/schema-extract and tools/asset-extract).
data = "data"
# Map seed; 0 picks a random one every start (map_seed).
seed = 0

[lobby]
# Seconds of countdown once two players are in (lobby_waiting_time).
waiting_time = 20
# Text at the top of the player list; Unity rich text works (player_list_title).
player_list_title = "<color=red>SL: Rusted</color>"

[roles]
# Teams handed out at round start, one digit per player: 0 SCPs, 1 Foundation Forces,
# 3 Scientists, 4 Class-D (team_respawn_queue).
team_queue = "4014314031441404134041434414"
# More SCP slots than there are SCPs (allow_scp_overflow).
allow_scp_overflow = false
# Seconds after the round start during which joining players still spawn (late_join_time).
late_join_time = 0.0

[gameplay]
# Teammates can hurt each other (friendly_fire), taking this share of the damage
# (friendly_fire_multiplier).
friendly_fire = false
friendly_fire_multiplier = 0.4
# Allow victory checks with fewer than two players connected.
end_round_on_one_player = false
# Seconds to show the round summary before reloading the Facility (5-1000).
auto_round_restart_time = 10
# Recover eligible equipment and keep reserve ammo when a civilian escapes.
keep_items_after_escaping = true
# Allow detained civilians to escape into the opposing faction (cuffed_escapee_change_team).
cuffed_escape_changes_team = true
# Turn the LCZ decontamination countdown off (disable_decontamination).
disable_decontamination = false
# Optional native decontamination broadcast (GameCore.ConfigFile).
auto_decon_broadcast_enabled = false
auto_decon_broadcast_message = "Light Containment Zone is being decontaminated"
auto_decon_broadcast_time = 10
# Permit standard door, locker and elevator interactions while detained.
allow_disarmed_interaction = false
# Stamina used per second of sprinting (stamina_balance_use).
stamina_balance_use = 0.05
# Seconds after spawning without stamina use (stamina_balance_immunity).
stamina_balance_immunity = 3.0
# Seconds after sprinting before stamina regenerates (stamina_balance_regen_cd).
stamina_balance_regen_cd = 1.0
# Multiplier of the regeneration speed (stamina_balance_regen_speed).
stamina_balance_regen_speed = 1.0
# Active holiday override (GameCore.Version.ActiveHoliday): 0 None, 1 Christmas,
# 2 Halloween, 3 AprilFools. The 14.2.9 build compiles None; seasonal content
# (SCP-3114 round spawns, SCP-1507, SCP-956/559/2536) only activates when set.
active_holiday = 0

[respawning]
# StandardWaveConfig<T> enabled flags, in the game's config naming.
ntfspawnwave_enabled = true
chaosspawnwave_enabled = true
ntfminiwave_enabled = true
chaosminiwave_enabled = true
# PrimaryWaveConfig<T>.SizePercentage, applied to the hub count.
ntfspawnwave_size_percentage = 0.65
chaosspawnwave_size_percentage = 0.65

[idle]
# Allow the dedicated server to reduce gameplay updates while empty (the local host remains).
idle_mode_enabled = true
# Milliseconds without player activity before entering idle mode (idle_mode_time).
idle_mode_time = 5000
# Milliseconds after a preauthentication attempt before idle mode can resume (idle_mode_preauth_time).
idle_mode_preauth_time = 30000
# Gameplay updates per second in idle mode (idle_mode_tickrate; native default 1).
idle_mode_tickrate = 1

[warhead]
# Native Alpha Warhead countdown and door settings. Scenarios come from identities.json.
warhead_tminus_start_duration = 90
warhead_cooldown = 40
open_doors_on_countdown = true
lock_gates_on_countdown = true
isolate_zones_on_countdown = false
# 0 disables the automatic countdown.
auto_warhead_start_minutes = 0.0
auto_warhead_lock = false
# Deadman Switch begins after both primary factions exhaust their respawn tokens.
dms_enabled = true
dms_activation_time = 240.0

[authentication]
# Seconds a client has to authenticate (authentication_timeout).
timeout = 45
# Kick players whose token was issued to another IP address (enforce_same_ip), except on
# local addresses (no_enforcement_for_local_ip_addresses).
enforce_same_ip = true
skip_enforcement_for_local = true
# Honour global bans (use_global_bans).
use_global_bans = true
# Apply global mutes independently on the voice and intercom channels.
global_mutes_voicechat = true
global_mutes_intercom = true
# Default display policy for signed global badges.
hide_patreon_badges_by_default = false
hide_staff_badges_by_default = false
hide_management_badges_by_default = false
# Let one account join more than once (same_account_joining).
same_account_joining = false

[admin]
# The app folder, laid out like the official server's (-appdatapath overrides it):
# config/<port>/ holds config_remoteadmin.txt and the ban, whitelist, reserved slot and mute
# lists; ServerLogs/<port>/ the round logs. Missing files are created with defaults.
app_folder = "AppData"
# Only players on config/<port>/UserIDWhitelist.txt may join (enable_whitelist).
enable_whitelist = false
# Remote Admin and game console commands a player may send per window (seconds); going over
# the limit drops the command and, with ratelimit_kick, kicks the player.
ratelimit_commands_threshold = 150
ratelimit_commands_window = 3
ratelimit_kick = true
# Bans also ban the player's IP address (ip_banning).
ip_banning = true
# Announce kicks and bans to everyone (broadcast_kicks, broadcast_bans); %nick% is the
# player's name. Durations are in seconds.
broadcast_kicks = false
broadcast_kick_text = "%nick% has been kicked from this server."
broadcast_kick_duration = 5
broadcast_bans = true
broadcast_ban_text = "%nick% has been banned from this server."
broadcast_ban_duration = 5
# Shown by the contact command (contact_email).
contact_email = ""

[metrics]
# Collect per-frame timing histograms and counters (off by default; near-zero cost when off).
# The console command `metrics` prints a summary; `metrics prometheus` dumps the export.
enabled = false
# Log a one-line performance summary every N seconds (0 disables the periodic line).
report_interval = 0
# Serve the Prometheus text exposition over HTTP on this loopback address (empty disables).
# Only 127.0.0.1 / ::1 binds are accepted; nothing is sent anywhere by the server itself.
prometheus_bind = ""
[inventory]
# ServerConfigSynchronizer category and ammo limits (limit_category_*, limit_ammo*).
# Category limits: negative values count as their magnitude (one item of that category).
limit_category_keycard = 3
limit_category_medical = 3
limit_category_scpitem = 3
limit_category_firearm = 1
limit_category_grenade = 2
# Ammo limits; 0 means unlimited (ushort.MaxValue), as InventoryLimits.GetAmmoLimit does.
limit_ammo9x19 = 40
limit_ammo556x45 = 40
limit_ammo762x39 = 40
limit_ammo44cal = 18
limit_ammo12gauge = 14
"#;

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Network {
    pub bind: IpAddr,
    pub port: u16,
    pub slots: u16,
    pub tickrate: u32,
    pub online: bool,
}

impl Default for Network {
    fn default() -> Self {
        Self {
            bind: IpAddr::from([0, 0, 0, 0]),
            port: 7777,
            slots: 20,
            tickrate: 60,
            online: true,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct World {
    pub data: PathBuf,
    /// 0 for a random seed.
    pub seed: i32,
}

impl Default for World {
    fn default() -> Self {
        Self {
            data: PathBuf::from("data"),
            seed: 0,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Lobby {
    pub waiting_time: i16,
    pub player_list_title: String,
}

impl Default for Lobby {
    fn default() -> Self {
        Self {
            waiting_time: 20,
            player_list_title: "<color=red>SL: Rusted</color>".into(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Roles {
    pub team_queue: String,
    pub allow_scp_overflow: bool,
    pub late_join_time: f64,
}

impl Default for Roles {
    fn default() -> Self {
        Self {
            team_queue: "4014314031441404134041434414".into(),
            allow_scp_overflow: false,
            late_join_time: 0.0,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Gameplay {
    pub friendly_fire: bool,
    pub friendly_fire_multiplier: f32,
    pub end_round_on_one_player: bool,
    pub auto_round_restart_time: i32,
    pub keep_items_after_escaping: bool,
    pub cuffed_escape_changes_team: bool,
    pub disable_decontamination: bool,
    pub auto_decon_broadcast_enabled: bool,
    pub auto_decon_broadcast_message: String,
    pub auto_decon_broadcast_time: u16,
    pub allow_disarmed_interaction: bool,
    pub stamina_balance_use: f32,
    pub stamina_balance_immunity: f32,
    pub stamina_balance_regen_cd: f32,
    pub stamina_balance_regen_speed: f32,
    /// `pd_exit_count`: how many Pocket Dimension teleports let a captive out.
    pub pd_exit_count: usize,
    /// `GameCore.Version.ActiveHoliday` override: 0 None (the 14.2.9 compiled value),
    /// 1 Christmas, 2 Halloween, 3 AprilFools. Seasonal content only activates when set.
    pub active_holiday: i32,
    /// `spawn_protect_enabled` (`SpawnProtected.IsProtectionEnabled`).
    pub spawn_protect_enabled: bool,
    /// `spawn_protect_time` (`SpawnProtected.SpawnDuration`), seconds.
    pub spawn_protect_time: f32,
    /// `spawn_protect_can_shoot` (`SpawnProtected.CanShoot`).
    pub spawn_protect_can_shoot: bool,
    /// `spawn_protect_prevent_all` (`SpawnProtected.PreventAllDamage`).
    pub spawn_protect_prevent_all: bool,
    /// `spawn_protect_team` (`ProtectedTeams`); empty means NTF and Chaos.
    pub spawn_protect_team: Vec<i32>,
}

impl Default for Gameplay {
    fn default() -> Self {
        Self {
            friendly_fire: false,
            friendly_fire_multiplier: 0.4,
            end_round_on_one_player: false,
            auto_round_restart_time: 10,
            keep_items_after_escaping: true,
            cuffed_escape_changes_team: true,
            disable_decontamination: false,
            auto_decon_broadcast_enabled: false,
            auto_decon_broadcast_message: "Light Containment Zone is being decontaminated".into(),
            auto_decon_broadcast_time: 10,
            allow_disarmed_interaction: false,
            stamina_balance_use: 0.05,
            stamina_balance_immunity: 3.0,
            stamina_balance_regen_cd: 1.0,
            stamina_balance_regen_speed: 1.0,
            pd_exit_count: 2,
            active_holiday: 0,
            spawn_protect_enabled: false,
            spawn_protect_time: 8.0,
            spawn_protect_can_shoot: false,
            spawn_protect_prevent_all: false,
            spawn_protect_team: Vec::new(),
        }
    }
}

impl Gameplay {
    /// `AttackerDamageHandler._ffMultiplier`.
    pub fn effective_friendly_fire(&self) -> f32 {
        if self.friendly_fire {
            self.friendly_fire_multiplier
        } else {
            0.0
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Respawning {
    pub ntfspawnwave_enabled: bool,
    pub chaosspawnwave_enabled: bool,
    pub ntfminiwave_enabled: bool,
    pub chaosminiwave_enabled: bool,
    pub ntfspawnwave_size_percentage: f32,
    pub chaosspawnwave_size_percentage: f32,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Idle {
    pub idle_mode_enabled: bool,
    pub idle_mode_time: u32,
    pub idle_mode_preauth_time: u32,
    pub idle_mode_tickrate: i16,
}

impl Default for Idle {
    fn default() -> Self {
        Self {
            idle_mode_enabled: true,
            idle_mode_time: 5000,
            idle_mode_preauth_time: 30000,
            idle_mode_tickrate: 1,
        }
    }
}

impl Default for Respawning {
    fn default() -> Self {
        Self {
            ntfspawnwave_enabled: true,
            chaosspawnwave_enabled: true,
            ntfminiwave_enabled: true,
            chaosminiwave_enabled: true,
            ntfspawnwave_size_percentage: 0.65,
            chaosspawnwave_size_percentage: 0.65,
        }
    }
}

impl Respawning {
    pub fn enabled(&self) -> [bool; 4] {
        [
            self.ntfspawnwave_enabled,
            self.chaosspawnwave_enabled,
            self.ntfminiwave_enabled,
            self.chaosminiwave_enabled,
        ]
    }

    pub fn primary_sizes(&self) -> [f32; 2] {
        [
            self.ntfspawnwave_size_percentage,
            self.chaosspawnwave_size_percentage,
        ]
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Authentication {
    pub timeout: u32,
    pub enforce_same_ip: bool,
    pub skip_enforcement_for_local: bool,
    pub use_global_bans: bool,
    pub global_mutes_voicechat: bool,
    pub global_mutes_intercom: bool,
    pub hide_patreon_badges_by_default: bool,
    pub hide_staff_badges_by_default: bool,
    pub hide_management_badges_by_default: bool,
    pub same_account_joining: bool,
    /// `enable_crypto_debug`: exposes players' encryption keys to the `enkey` command.
    /// A security risk; keep it off unless debugging the encrypted channel.
    pub enable_crypto_debug: bool,
}

impl Default for Authentication {
    fn default() -> Self {
        Self {
            timeout: 45,
            enforce_same_ip: true,
            skip_enforcement_for_local: true,
            use_global_bans: true,
            global_mutes_voicechat: true,
            global_mutes_intercom: true,
            hide_patreon_badges_by_default: false,
            hide_staff_badges_by_default: false,
            hide_management_badges_by_default: false,
            same_account_joining: false,
            enable_crypto_debug: false,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct CentralServer {
    /// Fetch signed public keys for online direct connections.
    pub refresh_keys: bool,
    /// Publish this server through the official Central Server.
    pub listing: bool,
    pub address: Option<std::net::IpAddr>,
    pub port: Option<u16>,
    pub pastebin: String,
    pub contact_address: String,
}

impl Default for CentralServer {
    fn default() -> Self {
        Self {
            refresh_keys: true,
            listing: false,
            address: None,
            port: None,
            pastebin: "7wV681fT".to_owned(), // ServerConsole.RefreshServerData default.
            contact_address: String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub network: Network,
    pub world: World,
    pub lobby: Lobby,
    pub roles: Roles,
    pub gameplay: Gameplay,
    pub authentication: Authentication,
    pub central_server: CentralServer,
    pub respawning: Respawning,
    pub idle: Idle,
    pub warhead: Warhead,
    pub admin: Admin,
    pub inventory: Inventory,
    pub ff_detector: FriendlyFire,
    pub metrics: MetricsSettings,
    pub runtime: RuntimeSettings,
    pub slforge: SlForgeSettings,
}

/// Startup-only policy for worker-assisted preparation.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct RuntimeSettings {
    pub mode: RuntimeMode,
    /// Maximum persistent worker count. Zero uses conservative capacity detection.
    pub workers: usize,
    /// Inclusive total entity-state payload sizes eligible for worker packing. Zero max disables it.
    pub packing_min_bytes: usize,
    pub packing_max_bytes: usize,
    /// Minimum recipient × target pairs for worker movement packet encoding. Zero disables it.
    pub positions_min_entries: usize,
    /// Minimum players for worker locomotion classification. Zero disables it.
    pub hitboxes_min_players: usize,
    /// Minimum eligible motors for speculative worker sweeps. Zero disables it.
    pub motor_min_players: usize,
    /// Minimum independent clearance or blast casts before batching. Zero disables it.
    pub physics_min_queries: usize,
    /// Workers reserved for Rapier in a parallel-feature build. Zero selects one worker.
    pub rapier_workers: usize,
    /// Share the worker CPU capacity across synchronous Gameplay and Rapier phases.
    pub phase_aware_cpu: bool,
}

impl Default for RuntimeSettings {
    fn default() -> Self {
        Self {
            mode: RuntimeMode::Sequential,
            workers: 0,
            packing_min_bytes: 0,
            packing_max_bytes: 0,
            positions_min_entries: 0,
            hitboxes_min_players: 0,
            motor_min_players: 0,
            physics_min_queries: 0,
            rapier_workers: 0,
            phase_aware_cpu: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeMode {
    #[default]
    Sequential,
    Fixed,
    Auto,
    BoundedHybrid,
}

/// Startup-only settings for the optional in-process managed plugin host.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct SlForgeSettings {
    pub enabled: bool,
    pub host: PathBuf,
    pub nethost: PathBuf,
    pub plugins: PathBuf,
}

impl Default for SlForgeSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            host: "slforge/SLForge.InProcess/bin/Release/net8.0/SLForge.InProcess.dll".into(),
            nethost: if cfg!(windows) {
                "nethost.dll"
            } else {
                "libnethost.so"
            }
            .into(),
            plugins: "plugins".into(),
        }
    }
}

/// Local performance measurement and metrics export. Off by default; no external telemetry.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct MetricsSettings {
    pub enabled: bool,
    /// Seconds between periodic performance log lines; 0 disables them.
    pub report_interval: u32,
    /// Loopback socket address for the Prometheus HTTP endpoint; empty disables it.
    pub prometheus_bind: String,
}

/// `ServerConfigSynchronizer` inventory limits (`limit_category_*`, `limit_ammo*`).
/// `InventoryLimits.StandardCategoryLimits` / `StandardAmmoLimits` defaults.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Inventory {
    pub limit_category_keycard: i8,
    pub limit_category_medical: i8,
    pub limit_category_scpitem: i8,
    pub limit_category_firearm: i8,
    pub limit_category_grenade: i8,
    pub limit_ammo9x19: u16,
    pub limit_ammo556x45: u16,
    pub limit_ammo762x39: u16,
    pub limit_ammo44cal: u16,
    pub limit_ammo12gauge: u16,
}

impl Default for Inventory {
    fn default() -> Self {
        Self {
            limit_category_keycard: 3,
            limit_category_medical: 3,
            limit_category_scpitem: 3,
            limit_category_firearm: 1,
            limit_category_grenade: 2,
            limit_ammo9x19: 40,
            limit_ammo556x45: 40,
            limit_ammo762x39: 40,
            limit_ammo44cal: 18,
            limit_ammo12gauge: 14,
        }
    }
}

/// `FriendlyFireConfig`: the `ff_detector_*` keys of `config_gameplay.txt`. Ban times are
/// already resolved to seconds; an unparsable one falls back to the game's defaults.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct FriendlyFire {
    pub round_enabled: bool,
    pub life_enabled: bool,
    pub window_enabled: bool,
    pub spawn_enabled: bool,
    pub explosion_after_disconnecting_enabled: bool,
    /// `kill`, `kick`, `ban` or anything else (`noop`), as the game's `ParseAction` reads it.
    pub round_action: String,
    pub life_action: String,
    pub window_action: String,
    pub spawn_action: String,
    pub explosion_after_disconnecting_action: String,
    pub round_kills: u32,
    pub life_kills: u32,
    pub window_kills: u32,
    pub spawn_kills: u32,
    pub round_damage: u32,
    pub life_damage: u32,
    pub window_damage: u32,
    pub spawn_damage: u32,
    /// Ban durations in seconds (`Misc.RelativeTimeToSeconds`).
    pub round_ban_time: i64,
    pub life_ban_time: i64,
    pub window_ban_time: i64,
    pub spawn_ban_time: i64,
    pub explosion_after_disconnecting_ban_time: i64,
    pub round_ban_reason: String,
    pub life_ban_reason: String,
    pub window_ban_reason: String,
    pub spawn_ban_reason: String,
    pub explosion_after_disconnecting_ban_reason: String,
    pub round_kill_reason: String,
    pub life_kill_reason: String,
    pub window_kill_reason: String,
    pub spawn_kill_reason: String,
    /// `None` when the matching `*_adminchat_enable` is off (the original stores `null`).
    pub round_admin_message: Option<String>,
    pub life_admin_message: Option<String>,
    pub window_admin_message: Option<String>,
    pub spawn_admin_message: Option<String>,
    pub explosion_after_disconnecting_admin_message: Option<String>,
    pub round_broadcast_message: Option<String>,
    pub life_broadcast_message: Option<String>,
    pub window_broadcast_message: Option<String>,
    pub spawn_broadcast_message: Option<String>,
    pub explosion_after_disconnecting_broadcast_message: Option<String>,
    /// `*_webhook_report`; the webhook itself (the Central Server report) is not ported.
    pub round_webhook: bool,
    pub life_webhook: bool,
    pub window_webhook: bool,
    pub spawn_webhook: bool,
    pub explosion_after_disconnecting_webhook: bool,
    pub window: u32,
    pub spawn_window: u32,
    pub broadcast_time: u16,
    pub admin_chat_time: u16,
    pub ignore_class_d: bool,
}

impl Default for FriendlyFire {
    /// The `ReloadGameConfigs` defaults.
    fn default() -> Self {
        Self {
            round_enabled: true,
            life_enabled: true,
            window_enabled: true,
            spawn_enabled: true,
            explosion_after_disconnecting_enabled: true,
            round_action: "ban".into(),
            life_action: "ban".into(),
            window_action: "ban".into(),
            spawn_action: "ban".into(),
            explosion_after_disconnecting_action: "ban".into(),
            round_kills: 6,
            life_kills: 4,
            window_kills: 3,
            spawn_kills: 2,
            round_damage: 500,
            life_damage: 300,
            window_damage: 250,
            spawn_damage: 180,
            round_ban_time: 86400,
            life_ban_time: 86400,
            window_ban_time: 57600,
            spawn_ban_time: 172800,
            explosion_after_disconnecting_ban_time: 172800,
            round_ban_reason: "You have been automatically banned for teamkilling.".into(),
            life_ban_reason: "You have been automatically banned for teamkilling.".into(),
            window_ban_reason: "You have been automatically banned for teamkilling.".into(),
            spawn_ban_reason: "You have been automatically banned for teamkilling.".into(),
            explosion_after_disconnecting_ban_reason:
                "You have been automatically banned for teamkilling.".into(),
            round_kill_reason: "You have been automatically killed for teamkilling.".into(),
            life_kill_reason: "You have been automatically killed for teamkilling.".into(),
            window_kill_reason: "You have been automatically killed for teamkilling.".into(),
            spawn_kill_reason: "You have been automatically killed for teamkilling.".into(),
            round_admin_message: None,
            life_admin_message: None,
            window_admin_message: None,
            spawn_admin_message: None,
            explosion_after_disconnecting_admin_message: None,
            round_broadcast_message: None,
            life_broadcast_message: None,
            window_broadcast_message: None,
            spawn_broadcast_message: None,
            explosion_after_disconnecting_broadcast_message: None,
            round_webhook: true,
            life_webhook: true,
            window_webhook: true,
            spawn_webhook: true,
            explosion_after_disconnecting_webhook: true,
            window: 180,
            spawn_window: 120,
            broadcast_time: 5,
            admin_chat_time: 6,
            ignore_class_d: false,
        }
    }
}

impl FriendlyFire {
    /// `FriendlyFireConfig.ParseAction`: `kill`, `kick`, `ban` (lowercase), otherwise `noop`.
    pub fn parse_action(action: &str) -> FriendlyFireAction {
        match action.to_lowercase().as_str() {
            "kill" => FriendlyFireAction::Kill,
            "kick" => FriendlyFireAction::Kick,
            "ban" => FriendlyFireAction::Ban,
            _ => FriendlyFireAction::Noop,
        }
    }
}

/// `FriendlyFireAction`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FriendlyFireAction {
    Noop,
    Kill,
    Kick,
    Ban,
}

/// Remote Admin data and command limits.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Admin {
    /// `FileManager.GetAppFolder()`.
    pub app_folder: PathBuf,
    /// `enable_whitelist`.
    pub enable_whitelist: bool,
    /// `ratelimit_commands_threshold`.
    pub ratelimit_commands_threshold: u32,
    /// `ratelimit_commands_window`.
    pub ratelimit_commands_window: u32,
    /// `ratelimit_kick`.
    pub ratelimit_kick: bool,
    /// `ip_banning`.
    pub ip_banning: bool,
    pub gban_ban_ip: bool,
    pub broadcast_kicks: bool,
    pub broadcast_kick_text: String,
    pub broadcast_kick_duration: u16,
    pub broadcast_bans: bool,
    pub broadcast_ban_text: String,
    pub broadcast_ban_duration: u16,
    pub contact_email: String,
}

impl Default for Admin {
    fn default() -> Self {
        Self {
            app_folder: default_app_folder(),
            enable_whitelist: false,
            ratelimit_commands_threshold: 150,
            ratelimit_commands_window: 3,
            ratelimit_kick: true,
            ip_banning: true,
            gban_ban_ip: false,
            broadcast_kicks: false,
            broadcast_kick_text: "%nick% has been kicked from this server.".to_owned(),
            broadcast_kick_duration: 5,
            broadcast_bans: true,
            broadcast_ban_text: "%nick% has been banned from this server.".to_owned(),
            broadcast_ban_duration: 5,
            contact_email: String::new(),
        }
    }
}

/// `FileManager.RefreshAppFolder`: the current Windows account's roaming application data.
/// Linux follows the account's XDG configuration directory.
pub fn default_app_folder() -> PathBuf {
    #[cfg(windows)]
    if let Some(roaming) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
        return PathBuf::from(roaming).join("SCP Secret Laboratory");
    }
    #[cfg(target_os = "linux")]
    if let Some(config) = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|path| path.join(".config"))
        })
    {
        return config.join("SCP Secret Laboratory");
    }
    PathBuf::from("AppData")
}

pub fn ensure_hoster_policy(app_folder: &Path, working_dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(app_folder)?;
    if !working_dir.join("hoster_policy.txt").is_file() {
        sl_admin::fileio::create_file(
            &app_folder.join("hoster_policy.txt"),
            b"# Use AppData next to the server when starting without a path override.\ngamedir_for_configs: false\n",
        )?;
    }
    Ok(())
}

/// The origin of the folder selected for game and Remote Admin configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppFolderSource {
    CommandLine,
    Toml,
    HosterPolicy(PathBuf),
    Default,
}

/// Resolve the app folder without modifying the hoster policy file.
/// `CustomNetworkManager.LoadConfigs` searches the working directory first and the default
/// app folder second; `FileManager.RefreshAppFolder` honours `gamedir_for_configs`.
pub fn resolve_app_folder(
    configured: &Path,
    explicitly_configured: bool,
    command_line: Option<&Path>,
    default: &Path,
    working_dir: &Path,
) -> std::io::Result<(PathBuf, AppFolderSource)> {
    if let Some(path) = command_line {
        return Ok((path.to_path_buf(), AppFolderSource::CommandLine));
    }
    if explicitly_configured {
        return Ok((configured.to_path_buf(), AppFolderSource::Toml));
    }
    let local = working_dir.join("hoster_policy.txt");
    let roaming = default.join("hoster_policy.txt");
    let policy = if local.is_file() {
        Some(local)
    } else if roaming.is_file() {
        Some(roaming)
    } else {
        None
    };
    if let Some(path) = policy {
        let yaml = sl_admin::YamlConfig::load_with(&path, false)?;
        if yaml.get_bool("gamedir_for_configs", false) {
            return Ok((
                PathBuf::from("AppData"),
                AppFolderSource::HosterPolicy(path),
            ));
        }
    }
    Ok((default.to_path_buf(), AppFolderSource::Default))
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Warhead {
    pub dms_enabled: bool,
    pub dms_activation_time: f64,
    pub warhead_tminus_start_duration: i32,
    pub warhead_cooldown: u32,
    pub open_doors_on_countdown: bool,
    pub lock_gates_on_countdown: bool,
    pub isolate_zones_on_countdown: bool,
    pub auto_warhead_start_minutes: f64,
    pub auto_warhead_lock: bool,
}

impl Default for Warhead {
    fn default() -> Self {
        Self {
            dms_enabled: true,
            dms_activation_time: 240.0,
            warhead_tminus_start_duration: 90,
            warhead_cooldown: 40,
            open_doors_on_countdown: true,
            lock_gates_on_countdown: true,
            isolate_zones_on_countdown: false,
            auto_warhead_start_minutes: 0.0,
            auto_warhead_lock: false,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("{0}: {1}")]
    Io(String, std::io::Error),
    #[error("{0}: {1}")]
    Parse(String, toml::de::Error),
    #[error("{0}: {1}")]
    Invalid(String, String),
}

impl Config {
    pub fn parse(text: &str, name: &str) -> Result<Self, ConfigError> {
        // Old versions wrote this exact file on first start, without any user choices. Do not
        // let that generated file mask the game config forever; edited files remain explicit.
        if Self::is_legacy_template(text) {
            return Ok(Self::default());
        }
        let config: Config =
            toml::from_str(text).map_err(|e| ConfigError::Parse(name.into(), e))?;
        config
            .validate()
            .map_err(|e| ConfigError::Invalid(name.into(), e))?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), String> {
        if !self.warhead.dms_activation_time.is_finite() || self.warhead.dms_activation_time < 0.0 {
            return Err("warhead.dms_activation_time must be finite and nonnegative".into());
        }
        if !self.warhead.auto_warhead_start_minutes.is_finite()
            || self.warhead.auto_warhead_start_minutes < 0.0
        {
            return Err("warhead.auto_warhead_start_minutes must be finite and nonnegative".into());
        }
        if self.network.slots == 0 {
            return Err("network.slots must be at least 1".into());
        }
        if self.network.tickrate == 0 {
            return Err("network.tickrate must be at least 1".into());
        }
        if self.runtime.workers > 64 {
            return Err("runtime.workers must be between 0 and 64".into());
        }
        if self.runtime.packing_min_bytes > self.runtime.packing_max_bytes
            || self.runtime.packing_max_bytes > 4 * 1024 * 1024
        {
            return Err("runtime packing bounds must be ordered and at most 4 MiB".into());
        }
        if self.runtime.positions_min_entries > 128 * 128 {
            return Err("runtime.positions_min_entries must be in 0..=16384".into());
        }
        if self.runtime.hitboxes_min_players > 128 {
            return Err("runtime.hitboxes_min_players must be in 0..=128".into());
        }
        if self.runtime.motor_min_players > 128 {
            return Err("runtime.motor_min_players must be in 0..=128".into());
        }
        if self.runtime.physics_min_queries > 128 {
            return Err("runtime.physics_min_queries must be in 0..=128".into());
        }
        if self.runtime.rapier_workers > 64 {
            return Err("runtime.rapier_workers must be in 0..=64".into());
        }
        if !self
            .roles
            .team_queue
            .chars()
            .any(|c| matches!(c, '0'..='7'))
        {
            return Err("roles.team_queue needs at least one team digit".into());
        }
        if self
            .respawning
            .primary_sizes()
            .iter()
            .any(|v| !v.is_finite() || *v < 0.0)
        {
            return Err("respawning size percentages must be finite and nonnegative".into());
        }
        if !self.metrics.prometheus_bind.is_empty() {
            let addr: SocketAddr = self
                .metrics
                .prometheus_bind
                .parse()
                .map_err(|_| "metrics.prometheus_bind must be a socket address".to_string())?;
            if !addr.ip().is_loopback() {
                return Err("metrics.prometheus_bind must be a loopback address".into());
            }
            if addr.port() == 0 {
                return Err("metrics.prometheus_bind needs a nonzero port".into());
            }
        }
        if !self.gameplay.stamina_balance_use.is_finite()
            || !self.gameplay.stamina_balance_immunity.is_finite()
            || !self.gameplay.stamina_balance_regen_cd.is_finite()
            || !self.gameplay.stamina_balance_regen_speed.is_finite()
        {
            return Err("gameplay.stamina_balance_* must be finite".into());
        }
        if !self.roles.late_join_time.is_finite() || self.roles.late_join_time < 0.0 {
            return Err("roles.late_join_time must be finite and nonnegative".into());
        }
        Ok(())
    }

    /// The section names a TOML text actually contains (`[network]`, `[gameplay]`, ...).
    /// [`gameplay::overlay`] lets those sections win over `config_gameplay.txt`.
    pub fn sections(text: &str) -> std::collections::HashSet<String> {
        if Self::is_legacy_template(text) {
            return Default::default();
        }
        text.parse::<toml::Table>()
            .map(|table| table.into_iter().map(|(key, _)| key).collect())
            .unwrap_or_default()
    }

    /// Fields actually set by the user, in `section.key` form.
    pub fn keys(text: &str) -> std::collections::HashSet<String> {
        if Self::is_legacy_template(text) {
            return Default::default();
        }
        let Ok(table) = text.parse::<toml::Table>() else {
            return Default::default();
        };
        table
            .iter()
            .filter_map(|(section, value)| value.as_table().map(|fields| (section, fields)))
            .flat_map(|(section, fields)| fields.keys().map(move |key| format!("{section}.{key}")))
            .collect()
    }

    /// Whether this is the untouched file written by older releases (allowing CRLF).
    pub fn is_legacy_template(text: &str) -> bool {
        text.replace("\r\n", "\n") == TEMPLATE.replace("\r\n", "\n")
    }

    /// Whether an edited TOML explicitly chooses an app folder.
    pub fn sets_app_folder(text: &str) -> bool {
        if Self::is_legacy_template(text) {
            return false;
        }
        text.parse::<toml::Value>()
            .ok()
            .and_then(|v| v.get("admin").and_then(|a| a.get("app_folder")).cloned())
            .is_some()
    }

    /// Examples do not override the game's config until a user uncomments a section.
    pub fn commented_template() -> String {
        let mut text = String::from(
            "# Uncomment a section and its settings to override the game config.\n\
             # Otherwise the game config and original defaults are used.\n\n",
        );
        for line in TEMPLATE.lines() {
            if !line.is_empty() && !line.starts_with('#') {
                text.push_str("# ");
            }
            text.push_str(line);
            text.push('\n');
        }
        text.push_str("\n# [slforge]\n# enabled = false\n# host = \"slforge/SLForge.InProcess/bin/Release/net8.0/SLForge.InProcess.dll\"\n# nethost = \"nethost.dll\"\n# plugins = \"plugins\"\n");
        text
    }

    /// Reads the file, or creates commented examples when it does not exist.
    pub fn load_or_create(path: &Path) -> Result<(Self, bool), ConfigError> {
        let name = path.display().to_string();
        match std::fs::read_to_string(path) {
            Ok(text) => Ok((Self::parse(&text, &name)?, false)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let template = Self::commented_template();
                let created = sl_admin::fileio::create_file(path, template.as_bytes())
                    .map_err(|error| ConfigError::Io(name.clone(), error))?;
                if created {
                    Ok((Self::default(), true))
                } else {
                    let existing = std::fs::read_to_string(path)
                        .map_err(|error| ConfigError::Io(name.clone(), error))?;
                    Ok((Self::parse(&existing, &name)?, false))
                }
            }
            Err(e) => Err(ConfigError::Io(name, e)),
        }
    }

    pub fn bind_address(&self) -> SocketAddr {
        SocketAddr::new(self.network.bind, self.network.port)
    }

    /// The configured seed, or `None` for a random one.
    pub fn seed(&self) -> Option<i32> {
        (self.world.seed >= 1).then_some(self.world.seed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_runtime_is_opt_in_and_validates_modes_and_bounds() {
        assert_eq!(
            Config::parse("", "test").unwrap().runtime.mode,
            RuntimeMode::Sequential
        );
        let hybrid =
            Config::parse("[runtime]\nmode = 'bounded_hybrid'\nworkers = 4", "test").unwrap();
        assert_eq!(hybrid.runtime.mode, RuntimeMode::BoundedHybrid);
        assert_eq!(hybrid.runtime.workers, 4);
        assert_eq!(hybrid.runtime.packing_max_bytes, 0);
        assert_eq!(hybrid.runtime.positions_min_entries, 0);
        assert_eq!(hybrid.runtime.hitboxes_min_players, 0);
        assert_eq!(hybrid.runtime.motor_min_players, 0);
        assert_eq!(hybrid.runtime.physics_min_queries, 0);
        assert_eq!(hybrid.runtime.rapier_workers, 0);
        assert!(Config::parse("[runtime]\nmode = 'invalid'", "test").is_err());
        assert!(Config::parse("[runtime]\nworkers = 65", "test").is_err());
        assert!(
            Config::parse(
                "[runtime]\npacking_min_bytes = 10\npacking_max_bytes = 5",
                "test"
            )
            .is_err()
        );
        assert!(Config::parse("[runtime]\npositions_min_entries = 16385", "test").is_err());
        assert!(Config::parse("[runtime]\nmotor_min_players = 129", "test").is_err());
        assert!(Config::parse("[runtime]\nphysics_min_queries = 129", "test").is_err());
    }

    #[test]
    fn slforge_is_opt_in_and_configures_native_host() {
        assert!(!Config::parse("", "test").unwrap().slforge.enabled);
        let configured = Config::parse(
            "[slforge]\nenabled = true\nnethost = 'native-library'\n",
            "test",
        )
        .unwrap();
        assert!(configured.slforge.enabled);
        assert_eq!(configured.slforge.nethost, PathBuf::from("native-library"));
        assert!(Config::parse("[slforge]\nevent_timeout_ms = 50\n", "test").is_err());
        assert!(Config::is_legacy_template(TEMPLATE));
        assert!(
            reload::classify(&Config::default(), &configured)
                .restart_required
                .contains(&"slforge")
        );
    }

    #[test]
    fn facility_options_load_defaults_overrides_and_reject_invalid_deadman_time() {
        let c = Config::parse("[warhead]\ndms_enabled = false\ndms_activation_time = 123.0\n[gameplay]\nauto_decon_broadcast_enabled = true\nauto_decon_broadcast_message = \"Evacuate\"\nauto_decon_broadcast_time = 15", "facility").unwrap();
        assert!(!c.warhead.dms_enabled);
        assert_eq!(c.warhead.dms_activation_time, 123.0);
        assert!(c.gameplay.auto_decon_broadcast_enabled);
        assert_eq!(c.gameplay.auto_decon_broadcast_message, "Evacuate");
        assert_eq!(c.gameplay.auto_decon_broadcast_time, 15);
        for value in ["nan", "inf", "-1.0"] {
            assert!(
                Config::parse(
                    &format!("[warhead]\ndms_activation_time = {value}"),
                    "facility"
                )
                .is_err()
            );
        }
    }

    #[test]
    fn warhead_options_preserve_native_defaults_and_validate_auto_start() {
        let c = Config::parse("[warhead]\nwarhead_tminus_start_duration = 70\nwarhead_cooldown = 25\nauto_warhead_start_minutes = 15.0", "x").unwrap();
        assert_eq!(c.warhead.warhead_tminus_start_duration, 70);
        assert_eq!(c.warhead.warhead_cooldown, 25);
        assert_eq!(c.warhead.auto_warhead_start_minutes, 15.0);
        assert!(c.warhead.lock_gates_on_countdown);
        for value in ["nan", "inf", "-1.0"] {
            assert!(
                Config::parse(
                    &format!("[warhead]\nauto_warhead_start_minutes = {value}"),
                    "x"
                )
                .is_err()
            );
        }
    }

    #[test]
    fn template_is_the_defaults() {
        assert_eq!(
            Config::parse(TEMPLATE, "template").unwrap(),
            Config::default()
        );
        assert_eq!(Config::parse("", "empty").unwrap(), Config::default());
    }

    #[test]
    fn generated_and_untouched_legacy_templates_do_not_override_game_config() {
        let new_template = Config::commented_template();
        assert!(Config::sections(&new_template).is_empty());
        assert_eq!(
            Config::parse(&new_template, "new").unwrap(),
            Config::default()
        );
        assert!(Config::is_legacy_template(&TEMPLATE.replace('\n', "\r\n")));
        assert!(Config::sections(TEMPLATE).is_empty());
        assert!(!Config::sets_app_folder(TEMPLATE));

        let edited = TEMPLATE.replace("slots = 20", "slots = 24");
        assert!(!Config::is_legacy_template(&edited));
        assert!(Config::sections(&edited).contains("network"));
        assert_eq!(Config::parse(&edited, "edited").unwrap().network.slots, 24);
        assert!(Config::sets_app_folder(&edited));
        assert!(Config::sections("[network] # comment\nslots = 24\n").contains("network"));
    }

    #[test]
    fn hoster_policy_selects_local_folder_but_explicit_paths_take_priority() {
        let dir = std::env::temp_dir().join(format!("slrusted-policy-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("roaming")).unwrap();
        let default = dir.join("roaming");
        let policy = dir.join("hoster_policy.txt");
        std::fs::write(&policy, "gamedir_for_configs: true\r\n").unwrap();
        let selected =
            resolve_app_folder(Path::new("configured"), false, None, &default, &dir).unwrap();
        assert_eq!(
            selected,
            (
                PathBuf::from("AppData"),
                AppFolderSource::HosterPolicy(policy)
            )
        );
        assert_eq!(
            resolve_app_folder(Path::new("configured"), true, None, &default, &dir).unwrap(),
            (PathBuf::from("configured"), AppFolderSource::Toml)
        );
        assert_eq!(
            resolve_app_folder(
                Path::new("configured"),
                true,
                Some(Path::new("cli")),
                &default,
                &dir
            )
            .unwrap(),
            (PathBuf::from("cli"), AppFolderSource::CommandLine)
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reinforcement_options_support_old_files_and_reject_invalid_sizes() {
        let c = Config::parse(
            "[respawning]\nntfminiwave_enabled = false\nntfspawnwave_size_percentage = 0.4",
            "x",
        )
        .unwrap();
        assert_eq!(c.respawning.enabled(), [true, true, false, true]);
        assert_eq!(c.respawning.primary_sizes(), [0.4, 0.65]);
        for value in ["nan", "inf", "-0.1"] {
            assert!(
                Config::parse(
                    &format!("[respawning]\nchaosspawnwave_size_percentage = {value}"),
                    "x"
                )
                .is_err()
            );
        }
    }

    #[test]
    fn idle_options_match_native_defaults_and_partial_files() {
        let defaults = Config::default().idle;
        assert!(defaults.idle_mode_enabled);
        assert_eq!(defaults.idle_mode_time, 5000);
        assert_eq!(defaults.idle_mode_preauth_time, 30000);
        assert_eq!(defaults.idle_mode_tickrate, 1);

        let parsed = Config::parse(
            "[idle]\nidle_mode_enabled = false\nidle_mode_tickrate = -1",
            "x",
        )
        .unwrap();
        assert!(!parsed.idle.idle_mode_enabled);
        assert_eq!(parsed.idle.idle_mode_time, 5000);
        assert_eq!(parsed.idle.idle_mode_tickrate, -1);
    }

    #[test]
    fn partial_files_and_errors() {
        let c = Config::parse("[network]\nbind = \"127.0.0.1\"\nport = 7778\n", "x").unwrap();
        assert_eq!(c.bind_address(), "127.0.0.1:7778".parse().unwrap());
        assert_eq!(c.network.slots, 20);
        let v6 = Config::parse("[network]\nbind = \"::\"\n", "x").unwrap();
        assert!(v6.network.bind.is_ipv6());
        assert!(matches!(
            Config::parse("[network]\nprot = 1\n", "x"),
            Err(ConfigError::Parse(..))
        ));
        assert!(matches!(
            Config::parse("[network]\nbind = \"localhost\"\n", "x"),
            Err(ConfigError::Parse(..))
        ));
        assert!(matches!(
            Config::parse("[network]\nslots = 0\n", "x"),
            Err(ConfigError::Invalid(..))
        ));
    }
}
