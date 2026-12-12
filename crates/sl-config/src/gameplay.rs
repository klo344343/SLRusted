//! `GameCore.ConfigFile`: the game's `config_gameplay.txt` mapped onto [`Config`].
//!
//! The file is the game's line format ([`sl_admin::YamlConfig`]), not TOML. Every key the
//! original reads is listed below with its default and getter type; a key SLRusted has not
//! ported is parsed for diagnostics but does not change behaviour (see [`GameplaySettings::
//! unsupported_used`]). Unknown keys are reported once per load, never silently accepted.
//!
//! Precedence, highest first:
//!
//! 1. command line flags (`--port`, `--bind`, ... and the official `-port`, `-appdatapath`);
//! 2. explicit fields in `slrusted.toml` (legacy compatibility);
//! 3. `config/<port>/config_gameplay.txt` (the game's file, copied from `ConfigTemplates` on
//!    first start like `ConfigFile.GetConfigPath`);
//! 4. the defaults of the original getters (which SLRusted's own defaults sometimes differ
//!    from, e.g. `player_list_title`).
//!
//! An explicit TOML field overrides only its corresponding gameplay setting.
//! Newly generated examples are commented out; the exact untouched legacy template is also
//! treated as implicit defaults. Edited legacy files retain their existing precedence.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use sl_admin::YamlConfig;
use sl_admin::bans::relative_time_to_seconds;

use crate::{Config, ConfigError};

/// The game's default team queue (`RoleAssigner.DefaultQueue`).
const DEFAULT_TEAM_QUEUE: &str = "4014314031441404134041434414";

/// `ConfigFile.GetConfigPath("config_gameplay")`: the per-port game config, copied from the
/// installation's `ConfigTemplates` when missing. `config_folder` overrides the per-port
/// directory (`-configpath`, `FileManager.SetConfigFolder`). Returns the path and whether the
/// file was created. An existing file is never rewritten.
pub fn config_gameplay_path(
    app_folder: &Path,
    port: u16,
    config_folder: Option<&Path>,
    templates: Option<&Path>,
) -> std::io::Result<(PathBuf, bool)> {
    let dir = match config_folder {
        Some(folder) => folder.to_path_buf(),
        None => app_folder.join("config").join(port.to_string()),
    };
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("config_gameplay.txt");
    if path.exists() {
        return Ok((path, false));
    }
    let contents = match templates {
        Some(dir) => match std::fs::read(dir.join("config_gameplay.template.txt")) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => default_gameplay_text(),
            Err(error) => return Err(error),
        },
        None => default_gameplay_text(),
    };
    let created = sl_admin::fileio::create_file(&path, &contents)?;
    Ok((path, created))
}

fn default_gameplay_text() -> Vec<u8> {
    let mut text = String::from(
        "# Set a key to override its built-in default. Settings use the key: value format.\n\
         # For example:\n\
         # server_name: My Server Name\n\
         # max_players: 20\n\
         # online_mode: true\n\
         # enable_whitelist: false\n\n",
    );
    for key in KNOWN_KEYS {
        text.push_str("# ");
        text.push_str(key);
        text.push_str(": default\n");
    }
    text.into_bytes()
}

/// The settings `config_gameplay.txt` can change, with the original getter defaults.
#[derive(Clone, Debug, PartialEq)]
pub struct GameplaySettings {
    pub config: Config,
    /// `server_name` (the plain name; `player_list_title` defaults to it).
    pub server_name: String,
    /// `query_*`: everything `QueryServer` reads, in its own settings struct.
    pub query: sl_console::QuerySettings,
    /// The preauthentication keys (`preauth_challenge_*`, rate limits, proxies).
    pub preauth: PreauthOverrides,
    /// Keys present in the file that SLRusted parses but has not ported (behaviour unchanged).
    pub unsupported_used: Vec<String>,
    /// Keys present in the file that the game does not know either.
    pub unknown: Vec<String>,
    /// Keys whose value failed to parse (the getter fell back to its default).
    pub invalid: Vec<String>,
    /// `enable_crypto_debug` was set: refused, this server never enables it.
    pub crypto_debug_requested: bool,
}

/// `PreauthConfig` fields the game config drives (`ReloadChallengeOptions`, `ReloadTimeWindows`
/// and the transport settings in `ReloadGameConfigs`), as plain values so this crate stays
/// independent of `sl-auth`.
#[derive(Clone, Debug, PartialEq)]
pub struct PreauthOverrides {
    pub use_challenge: bool,
    /// `preauth_challenge_mode`: 0 reply, 1 md5, 2 sha1 (`ChallengeType`).
    pub challenge_mode: u8,
    pub challenge_base_length: u16,
    pub challenge_secret_length: u16,
    pub challenge_window_secs: u16,
    pub challenge_clean_period_secs: u16,
    pub ip_rate_limiting: bool,
    pub user_rate_limiting: bool,
    pub ip_rate_limit_window_secs: u16,
    pub user_rate_limit_window_secs: u16,
    pub rejection_threshold: u32,
    pub issued_threshold: u32,
    pub delay_time: u8,
    pub geoblock_ignore_whitelisted: bool,
    pub use_reserved_slots: bool,
    /// `enable_proxy_ip_passthrough` with `trusted_proxies_ip_addresses`.
    pub trusted_proxies: Vec<String>,
}

impl Default for PreauthOverrides {
    /// The C# defaults: `ReloadChallengeOptions` (base length 16, secret length 5, forced to 0
    /// in reply mode), `ReloadTimeWindows` (3/5/8/4 seconds, clamped to at least 1) and
    /// `ReloadGameConfigs`.
    fn default() -> Self {
        Self {
            use_challenge: true,
            challenge_mode: 0,
            challenge_base_length: 16,
            challenge_secret_length: 0,
            challenge_window_secs: 8,
            challenge_clean_period_secs: 4,
            ip_rate_limiting: true,
            user_rate_limiting: true,
            ip_rate_limit_window_secs: 3,
            user_rate_limit_window_secs: 5,
            rejection_threshold: 60,
            issued_threshold: 50,
            delay_time: 5,
            geoblock_ignore_whitelisted: true,
            use_reserved_slots: true,
            trusted_proxies: Vec::new(),
        }
    }
}

impl GameplaySettings {
    /// The preauthentication values of this file (`CustomLiteNetLib4MirrorTransport`).
    pub fn preauth(&self) -> &PreauthOverrides {
        &self.preauth
    }
}

impl Default for GameplaySettings {
    /// No game file: the getter defaults of the original (`player_list_title` falls back to
    /// `server_name`, unlike SLRusted's own default).
    fn default() -> Self {
        let mut settings = overlay(&Config::default(), &YamlConfig::new(), &HashSet::new());
        settings.config.lobby.player_list_title = settings.server_name.clone();
        settings
    }
}

/// Every key of the game's config the original server reads (from `ConfigFile.
/// ReloadGameConfigs`, `CustomNetworkManager`, `QueryServer`, the config template and the
/// gameplay classes that read `ConfigFile.ServerConfig` directly). A key outside this list is
/// unknown to the game itself.
pub const KNOWN_KEYS: &[&str] = &[
    // ServerConfigSynchronizer / PlayerList / ServerConsole.
    "server_name",
    "player_list_title",
    "player_list_title_rate",
    "serverinfo_pastebin_id",
    "server_ip",
    "max_players",
    "server_tickrate",
    "use_reserved_slots",
    "reserved_slots",
    "lobby_waiting_time",
    "use_native_sockets",
    "ipv4_bind_ip",
    "ipv6_bind_ip",
    "contact_email",
    "server_list_port_override",
    // Spawning.
    "use_crypto_rng",
    "team_respawn_queue",
    "late_join_time",
    "allow_scp_overflow",
    "player_info_range",
    "server_forced_class",
    "map_seed",
    // Stamina.
    "stamina_balance_use",
    "stamina_balance_immunity",
    "stamina_balance_regen_cd",
    "stamina_balance_regen_speed",
    // Gameplay.
    "intercom_cooldown",
    "intercom_max_speech_time",
    "auto_round_restart_time",
    "friendly_fire",
    "friendly_fire_multiplier",
    "warhead_tminus_start_duration",
    "warhead_cooldown",
    "lock_gates_on_countdown",
    "isolate_zones_on_countdown",
    "open_doors_on_countdown",
    "keep_items_after_escaping",
    "disable_decontamination",
    "allow_disarmed_interaction",
    "914_mode",
    "sinkhole_slow_amount",
    "sinkhole_spawn_chance",
    "disconnect_drop",
    "end_round_on_one_player",
    "cuffed_escapee_change_team",
    "pd_exit_count",
    "pd_refresh_exit",
    "afk_time",
    "constantly_check_afk",
    "afk_kick_message",
    "spawn_protect_enabled",
    "spawn_protect_time",
    "spawn_protect_can_shoot",
    "spawn_protect_prevent_all",
    "spawn_protect_team",
    // Auto events.
    "auto_warhead_start_minutes",
    "auto_warhead_lock",
    "auto_warhead_broadcast_enabled",
    "auto_warhead_broadcast_message",
    "auto_warhead_broadcast_time",
    "auto_warhead_detonate_broadcast",
    "auto_warhead_detonate_broadcast_time",
    "auto_decon_broadcast_enabled",
    "auto_decon_broadcast_message",
    "auto_decon_broadcast_time",
    "dms_enabled",
    "dms_activation_time",
    "save_metrics",
    // Security.
    "online_mode",
    "authentication_timeout",
    "ip_banning",
    "enable_whitelist",
    "custom_whitelist",
    "server_access_restriction",
    "transparently_modded_server",
    "forward_ports",
    "enable_query",
    "query_port_shift",
    "query_bind_ip1",
    "query_socket_ip1_dualmode",
    "query_socket_ip1_linger",
    "query_bind_ip2",
    "query_socket_ip2_dualmode",
    "query_socket_ip2_linger",
    "query_rx_buffer_size",
    "query_administrator_password",
    "query_permissions",
    "query_kick_power",
    "query_clients_limit",
    "query_timeout_time",
    "query_maximum_time_difference",
    "connections_delay_time",
    "enable_sync_command_binding",
    "enable_crypto_debug",
    "ratelimit_kick",
    "ratelimit_commands_threshold",
    "ratelimit_commands_window",
    "ratelimit_playerInteract_threshold",
    "ratelimit_playerInteract_window",
    "same_account_joining",
    "use_global_bans",
    "global_mutes_voicechat",
    "global_mutes_intercom",
    "hide_patreon_badges_by_default",
    "hide_staff_badges_by_default",
    "hide_management_badges_by_default",
    "gban_ban_ip",
    "enable_fast_round_restart",
    "fast_round_restart_delay",
    "display_preauth_logs",
    "rejection_suppression_threshold",
    "challenge_issuance_suppression_threshold",
    "preauth_challenge",
    "preauth_challenge_mode",
    "preauth_challenge_base_length",
    "preauth_challenge_time_window",
    "preauth_challenge_clean_period",
    "preauth_challenge_secret_length",
    "enforce_same_ip",
    "no_enforcement_for_local_ip_addresses",
    "enable_ip_ratelimit",
    "enable_userid_ratelimit",
    "ip_ratelimit_window",
    "userid_ratelimit_window",
    "enable_proxy_ip_passthrough",
    "trusted_proxies_ip_addresses",
    "ban_nickname_maxlength",
    "ban_nickname_trimunicode",
    "nickname_filter",
    "nickname_filter_replacement",
    // Inventory limits.
    "limit_category_grenade",
    "limit_category_keycard",
    "limit_category_medical",
    "limit_category_scpitem",
    "limit_category_firearm",
    "limit_ammo12gauge",
    "limit_ammo556x45",
    "limit_ammo44cal",
    "limit_ammo762x39",
    "limit_ammo9x19",
    // Broadcasts.
    "broadcast_kicks",
    "broadcast_kick_text",
    "broadcast_kick_duration",
    "broadcast_bans",
    "broadcast_ban_text",
    "broadcast_ban_duration",
    // Idle.
    "idle_mode_enabled",
    "idle_mode_time",
    "idle_mode_preauth_time",
    "idle_mode_tickrate",
    // Reports (not ported).
    "report_send_using_discord_webhook",
    "report_discord_webhook_url",
    "report_username",
    "report_avatar_url",
    "report_color",
    "report_server_name",
    "report_header",
    "report_content",
    // Restart.
    "restart_after_rounds",
    "full_restart_rejoin_time",
    // Geoblocking.
    "geoblocking_mode",
    "geoblocking_ignore_whitelisted",
    "geoblocking_whitelist",
    "geoblocking_blacklist",
    // Nondedicated only.
    "port_queue",
    // StandardWaveConfig<T>/PrimaryWaveConfig<T>: typeof(T).Name.ToLower() + "_enabled"
    // and "_size_percentage" (Respawning.Config).
    "ntfspawnwave_enabled",
    "chaosspawnwave_enabled",
    "ntfminiwave_enabled",
    "chaosminiwave_enabled",
    "ntfspawnwave_size_percentage",
    "chaosspawnwave_size_percentage",
];

/// The `ff_detector_*` family is known as a whole (every key `FriendlyFireConfig` reads).
fn known(key: &str) -> bool {
    KNOWN_KEYS.contains(&key) || key.starts_with("ff_detector_")
}

/// Keys of [`KNOWN_KEYS`] SLRusted applies. Everything else the file sets is reported through
/// [`GameplaySettings::unsupported_used`].
fn supported(key: &str) -> bool {
    if key.starts_with("ff_detector_") {
        return true;
    }
    matches!(
        key,
        "server_name"
            | "player_list_title"
            | "max_players"
            | "server_tickrate"
            | "ipv4_bind_ip"
            | "contact_email"
            | "team_respawn_queue"
            | "late_join_time"
            | "allow_scp_overflow"
            | "map_seed"
            | "lobby_waiting_time"
            | "stamina_balance_use"
            | "stamina_balance_immunity"
            | "stamina_balance_regen_cd"
            | "stamina_balance_regen_speed"
            | "spawn_protect_enabled"
            | "spawn_protect_time"
            | "spawn_protect_can_shoot"
            | "spawn_protect_prevent_all"
            | "spawn_protect_team"
            | "auto_round_restart_time"
            | "friendly_fire"
            | "friendly_fire_multiplier"
            | "warhead_tminus_start_duration"
            | "warhead_cooldown"
            | "lock_gates_on_countdown"
            | "isolate_zones_on_countdown"
            | "open_doors_on_countdown"
            | "keep_items_after_escaping"
            | "disable_decontamination"
            | "allow_disarmed_interaction"
            | "end_round_on_one_player"
            | "cuffed_escapee_change_team"
            | "auto_warhead_start_minutes"
            | "auto_warhead_lock"
            | "auto_decon_broadcast_enabled"
            | "auto_decon_broadcast_message"
            | "auto_decon_broadcast_time"
            | "dms_enabled"
            | "dms_activation_time"
            | "online_mode"
            | "authentication_timeout"
            | "ip_banning"
            | "gban_ban_ip"
            | "enable_whitelist"
            | "ratelimit_kick"
            | "ratelimit_commands_threshold"
            | "ratelimit_commands_window"
            | "same_account_joining"
            | "use_global_bans"
            | "global_mutes_voicechat"
            | "global_mutes_intercom"
            | "hide_patreon_badges_by_default"
            | "hide_staff_badges_by_default"
            | "hide_management_badges_by_default"
            | "enforce_same_ip"
            | "no_enforcement_for_local_ip_addresses"
            | "broadcast_kicks"
            | "broadcast_kick_text"
            | "broadcast_kick_duration"
            | "broadcast_bans"
            | "broadcast_ban_text"
            | "broadcast_ban_duration"
            | "idle_mode_enabled"
            | "idle_mode_time"
            | "idle_mode_preauth_time"
            | "idle_mode_tickrate"
            | "restart_after_rounds"
            | "full_restart_rejoin_time"
            | "limit_category_grenade"
            | "limit_category_keycard"
            | "limit_category_medical"
            | "limit_category_scpitem"
            | "limit_category_firearm"
            | "limit_ammo12gauge"
            | "limit_ammo556x45"
            | "limit_ammo44cal"
            | "limit_ammo762x39"
            | "limit_ammo9x19"
    ) || key.starts_with("query_")
        || key == "enable_query"
        || matches!(
            key,
            "ntfspawnwave_enabled"
                | "chaosspawnwave_enabled"
                | "ntfminiwave_enabled"
                | "chaosminiwave_enabled"
                | "ntfspawnwave_size_percentage"
                | "chaosspawnwave_size_percentage"
        )
}

fn read_friendly_fire(yaml: &YamlConfig, ff: &mut crate::FriendlyFire, invalid: &mut Vec<String>) {
    ff.round_enabled = yaml.get_bool("ff_detector_round_enabled", true);
    ff.life_enabled = yaml.get_bool("ff_detector_life_enabled", true);
    ff.window_enabled = yaml.get_bool("ff_detector_window_enabled", true);
    ff.spawn_enabled = yaml.get_bool("ff_detector_spawn_enabled", true);
    ff.explosion_after_disconnecting_enabled =
        yaml.get_bool("ff_detector_explosion_after_disconnecting_enabled", true);
    ff.round_action = yaml.get_string("ff_detector_round_action", "ban");
    ff.life_action = yaml.get_string("ff_detector_life_action", "ban");
    ff.window_action = yaml.get_string("ff_detector_window_action", "ban");
    ff.spawn_action = yaml.get_string("ff_detector_spawn_action", "ban");
    ff.explosion_after_disconnecting_action =
        yaml.get_string("ff_detector_explosion_after_disconnecting_action", "ban");
    // Kick and Kill make no sense for a disconnected attacker: the game replaces them.
    if matches!(
        crate::FriendlyFire::parse_action(&ff.explosion_after_disconnecting_action),
        crate::FriendlyFireAction::Kick | crate::FriendlyFireAction::Kill
    ) {
        ff.explosion_after_disconnecting_action = "noop".into();
    }
    ff.round_kills = yaml.get_uint("ff_detector_round_kills", 6);
    ff.life_kills = yaml.get_uint("ff_detector_life_kills", 4);
    ff.window_kills = yaml.get_uint("ff_detector_window_kills", 3);
    ff.spawn_kills = yaml.get_uint("ff_detector_spawn_kills", 2);
    ff.round_damage = yaml.get_uint("ff_detector_round_damage", 500);
    ff.life_damage = yaml.get_uint("ff_detector_life_damage", 300);
    ff.window_damage = yaml.get_uint("ff_detector_window_damage", 250);
    ff.spawn_damage = yaml.get_uint("ff_detector_spawn_damage", 180);
    // Misc.RelativeTimeToSeconds over the five durations in one try/catch: one bad value
    // restores every default.
    let ban_times = [
        ("ff_detector_round_ban_time", "24h"),
        ("ff_detector_life_ban_time", "24h"),
        ("ff_detector_window_ban_time", "16h"),
        ("ff_detector_spawn_ban_time", "48h"),
        ("ff_detector_explosion_after_disconnecting_ban_time", "48h"),
    ];
    let mut parsed = [86400i64, 86400, 57600, 172800, 172800];
    for (i, (key, def)) in ban_times.into_iter().enumerate() {
        match relative_time_to_seconds(&yaml.get_string(key, def), 1) {
            Some(seconds) => parsed[i] = seconds,
            None => {
                parsed = [86400, 86400, 57600, 172800, 172800];
                invalid.extend(ban_times.iter().map(|(key, _)| (*key).to_owned()));
                break;
            }
        }
    }
    [
        ff.round_ban_time,
        ff.life_ban_time,
        ff.window_ban_time,
        ff.spawn_ban_time,
        ff.explosion_after_disconnecting_ban_time,
    ] = parsed;
    ff.round_ban_reason = yaml.get_string(
        "ff_detector_round_bankick_reason",
        "You have been automatically banned for teamkilling.",
    );
    ff.life_ban_reason = yaml.get_string(
        "ff_detector_life_bankick_reason",
        "You have been automatically banned for teamkilling.",
    );
    ff.window_ban_reason = yaml.get_string(
        "ff_detector_window_bankick_reason",
        "You have been automatically banned for teamkilling.",
    );
    ff.spawn_ban_reason = yaml.get_string(
        "ff_detector_spawn_bankick_reason",
        "You have been automatically banned for teamkilling.",
    );
    ff.explosion_after_disconnecting_ban_reason = yaml.get_string(
        "ff_detector_explosion_after_disconnecting_bankick_reason",
        "You have been automatically banned for teamkilling.",
    );
    ff.round_kill_reason = yaml.get_string(
        "ff_detector_round_kill_reason",
        "You have been automatically killed for teamkilling.",
    );
    ff.life_kill_reason = yaml.get_string(
        "ff_detector_life_kill_reason",
        "You have been automatically killed for teamkilling.",
    );
    ff.window_kill_reason = yaml.get_string(
        "ff_detector_window_kill_reason",
        "You have been automatically killed for teamkilling.",
    );
    ff.spawn_kill_reason = yaml.get_string(
        "ff_detector_spawn_kill_reason",
        "You have been automatically killed for teamkilling.",
    );
    let message = |enable: &str, key: &str, def: &str| -> Option<String> {
        yaml.get_bool(enable, false)
            .then(|| yaml.get_string(key, def))
    };
    ff.round_admin_message = message(
        "ff_detector_round_adminchat_enable",
        "ff_detector_round_adminchat_message",
        "%nick has been banned for teamkilling (round detector).",
    );
    ff.life_admin_message = message(
        "ff_detector_life_adminchat_enable",
        "ff_detector_life_adminchat_message",
        "%nick has been banned for teamkilling (life detector).",
    );
    ff.window_admin_message = message(
        "ff_detector_window_adminchat_enable",
        "ff_detector_window_adminchat_message",
        "%nick has been banned for teamkilling (window detector).",
    );
    ff.spawn_admin_message = message(
        "ff_detector_spawn_adminchat_enable",
        "ff_detector_spawn_adminchat_message",
        "%nick has been banned for teamkilling (spawn detector).",
    );
    ff.explosion_after_disconnecting_admin_message = message(
        "ff_detector_explosion_after_disconnecting_adminchat_enable",
        "ff_detector_explosion_after_disconnecting_adminchat_message",
        "%nick has been banned for teamkilling (explosion after disconnecting detector).",
    );
    ff.round_broadcast_message = message(
        "ff_detector_round_broadcast_enable",
        "ff_detector_round_broadcast_message",
        "%nick has been automatically banned for teamkilling.",
    );
    ff.life_broadcast_message = message(
        "ff_detector_life_broadcast_enable",
        "ff_detector_life_broadcast_message",
        "%nick has been automatically banned for teamkilling.",
    );
    ff.window_broadcast_message = message(
        "ff_detector_window_broadcast_enable",
        "ff_detector_window_broadcast_message",
        "%nick has been automatically banned for teamkilling.",
    );
    ff.spawn_broadcast_message = message(
        "ff_detector_spawn_broadcast_enable",
        "ff_detector_spawn_broadcast_message",
        "%nick has been automatically banned for teamkilling.",
    );
    ff.explosion_after_disconnecting_broadcast_message = message(
        "ff_detector_explosion_after_disconnecting_broadcast_enable",
        "ff_detector_explosion_after_disconnecting_broadcast_message",
        "%nick has been automatically banned for teamkilling.",
    );
    ff.round_webhook = yaml.get_bool("ff_detector_round_webhook_report", true);
    ff.life_webhook = yaml.get_bool("ff_detector_life_webhook_report", true);
    ff.window_webhook = yaml.get_bool("ff_detector_window_webhook_report", true);
    ff.spawn_webhook = yaml.get_bool("ff_detector_spawn_webhook_report", true);
    ff.explosion_after_disconnecting_webhook = yaml.get_bool(
        "ff_detector_explosion_after_disconnecting_webhook_report",
        true,
    );
    ff.broadcast_time = yaml.get_ushort("ff_detector_global_broadcast_seconds", 5);
    ff.admin_chat_time = yaml.get_ushort("ff_detector_global_adminchat_seconds", 6);
    ff.window = yaml.get_uint("ff_detector_window_seconds", 180);
    ff.spawn_window = yaml.get_uint("ff_detector_spawn_window_seconds", 120);
    ff.ignore_class_d = yaml.get_bool("ff_detector_classD_can_damage_classD", false);
}

/// Reads the gameplay config over the TOML base, preserving explicitly configured fields.
pub fn overlay(base: &Config, yaml: &YamlConfig, toml_keys: &HashSet<String>) -> GameplaySettings {
    let mut c = base.clone();
    macro_rules! set {
        ($section:ident.$field:ident, $value:expr) => {
            if !toml_keys.contains(stringify!($section))
                && !toml_keys.contains(concat!(stringify!($section), ".", stringify!($field)))
            {
                c.$section.$field = $value;
            }
        };
    }
    let present = |key: &str| yaml.try_get_string(key).is_some();

    // ServerConsole.ReloadServerName; PlayerList.Title defaults to it.
    let server_name = yaml.get_string("server_name", "My Server Name");
    let title = yaml.get_string("player_list_title", &server_name);
    if title != "default" {
        set!(lobby.player_list_title, title);
    }
    // CharacterClassManager.Init: GetShort("lobby_waiting_time", 20).
    set!(
        lobby.waiting_time,
        yaml.get_short("lobby_waiting_time", c.lobby.waiting_time)
    );
    set!(
        network.slots,
        yaml.get_int("max_players", 20).clamp(1, u16::MAX as i32) as u16
    );
    set!(
        network.tickrate,
        yaml.get_short("server_tickrate", 60).max(1) as u32
    );
    set!(network.online, yaml.get_bool("online_mode", true));
    let ip = yaml.get_string("ipv4_bind_ip", "0.0.0.0");
    if let Ok(addr) = ip.parse() {
        set!(network.bind, addr);
    }
    // map_seed: -1 (or 0 here) picks a random seed every round.
    let seed = yaml.get_int("map_seed", -1);
    set!(world.seed, if seed < 0 { 0 } else { seed });
    set!(
        roles.team_queue,
        yaml.get_string("team_respawn_queue", DEFAULT_TEAM_QUEUE)
    );
    set!(
        roles.allow_scp_overflow,
        yaml.get_bool("allow_scp_overflow", false)
    );
    set!(
        roles.late_join_time,
        f64::from(yaml.get_float("late_join_time", 0.0))
    );
    let ff = yaml.get_bool("friendly_fire", false);
    let multiplier = yaml.get_float("friendly_fire_multiplier", 0.4);
    set!(gameplay.friendly_fire, ff);
    set!(gameplay.friendly_fire_multiplier, multiplier);
    // RoundSummary: Mathf.Clamp(GetInt(...), 5, 1000).
    set!(
        gameplay.auto_round_restart_time,
        yaml.get_int("auto_round_restart_time", 10).clamp(5, 1000)
    );
    set!(
        gameplay.end_round_on_one_player,
        yaml.get_bool("end_round_on_one_player", false)
    );
    set!(
        gameplay.keep_items_after_escaping,
        yaml.get_bool("keep_items_after_escaping", true)
    );
    set!(
        gameplay.cuffed_escape_changes_team,
        yaml.get_bool("cuffed_escapee_change_team", true)
    );
    set!(
        gameplay.disable_decontamination,
        yaml.get_bool("disable_decontamination", false)
    );
    set!(
        gameplay.allow_disarmed_interaction,
        yaml.get_bool("allow_disarmed_interaction", false)
    );
    set!(
        gameplay.auto_decon_broadcast_enabled,
        yaml.get_bool("auto_decon_broadcast_enabled", false)
    );
    set!(
        gameplay.auto_decon_broadcast_message,
        yaml.get_string(
            "auto_decon_broadcast_message",
            "Light Containment Zone is being decontaminated",
        )
    );
    set!(
        gameplay.auto_decon_broadcast_time,
        yaml.get_ushort("auto_decon_broadcast_time", 10)
    );
    set!(
        gameplay.stamina_balance_use,
        yaml.get_float("stamina_balance_use", 0.05)
    );
    set!(
        gameplay.stamina_balance_immunity,
        yaml.get_float("stamina_balance_immunity", 3.0)
    );
    set!(
        gameplay.stamina_balance_regen_cd,
        yaml.get_float("stamina_balance_regen_cd", 1.0)
    );
    set!(
        gameplay.stamina_balance_regen_speed,
        yaml.get_float("stamina_balance_regen_speed", 1.0)
    );
    set!(
        gameplay.spawn_protect_enabled,
        yaml.get_bool("spawn_protect_enabled", false)
    );
    set!(
        gameplay.spawn_protect_time,
        yaml.get_float("spawn_protect_time", 8.0)
    );
    set!(
        gameplay.spawn_protect_can_shoot,
        yaml.get_bool("spawn_protect_can_shoot", false)
    );
    set!(
        gameplay.spawn_protect_prevent_all,
        yaml.get_bool("spawn_protect_prevent_all", false)
    );
    set!(
        gameplay.spawn_protect_team,
        yaml.get_parsed_list::<i32>("spawn_protect_team")
            .unwrap_or_default()
    );
    set!(
        warhead.warhead_tminus_start_duration,
        yaml.get_int("warhead_tminus_start_duration", 90)
    );
    set!(
        warhead.warhead_cooldown,
        yaml.get_int("warhead_cooldown", 40).max(0) as u32
    );
    set!(
        warhead.open_doors_on_countdown,
        yaml.get_bool("open_doors_on_countdown", true)
    );
    set!(
        warhead.lock_gates_on_countdown,
        yaml.get_bool("lock_gates_on_countdown", true)
    );
    set!(
        warhead.isolate_zones_on_countdown,
        yaml.get_bool("isolate_zones_on_countdown", false)
    );
    set!(
        warhead.auto_warhead_start_minutes,
        f64::from(yaml.get_float("auto_warhead_start_minutes", 0.0))
    );
    set!(
        warhead.auto_warhead_lock,
        yaml.get_bool("auto_warhead_lock", false)
    );
    set!(warhead.dms_enabled, yaml.get_bool("dms_enabled", true));
    set!(
        warhead.dms_activation_time,
        f64::from(yaml.get_float("dms_activation_time", 240.0))
    );
    set!(
        authentication.timeout,
        yaml.get_uint("authentication_timeout", 45)
    );
    set!(
        authentication.enforce_same_ip,
        yaml.get_bool("enforce_same_ip", true)
    );
    set!(
        authentication.skip_enforcement_for_local,
        yaml.get_bool("no_enforcement_for_local_ip_addresses", true)
    );
    set!(
        authentication.use_global_bans,
        yaml.get_bool("use_global_bans", true)
    );
    set!(
        authentication.global_mutes_voicechat,
        yaml.get_bool("global_mutes_voicechat", true)
    );
    set!(
        authentication.global_mutes_intercom,
        yaml.get_bool("global_mutes_intercom", true)
    );
    set!(
        authentication.hide_patreon_badges_by_default,
        yaml.get_bool("hide_patreon_badges_by_default", false)
    );
    set!(
        authentication.hide_staff_badges_by_default,
        yaml.get_bool("hide_staff_badges_by_default", false)
    );
    set!(
        authentication.hide_management_badges_by_default,
        yaml.get_bool("hide_management_badges_by_default", false)
    );
    set!(
        authentication.same_account_joining,
        yaml.get_bool("same_account_joining", false)
    );
    set!(
        idle.idle_mode_enabled,
        yaml.get_bool("idle_mode_enabled", true)
    );
    set!(idle.idle_mode_time, yaml.get_uint("idle_mode_time", 5000));
    set!(
        idle.idle_mode_preauth_time,
        yaml.get_uint("idle_mode_preauth_time", 30000)
    );
    set!(
        idle.idle_mode_tickrate,
        yaml.get_short("idle_mode_tickrate", 1)
    );
    // StandardWaveConfig<T>.OnConfigRefresh / PrimaryWaveConfig<T>.SizePercentage.
    set!(
        respawning.ntfspawnwave_enabled,
        yaml.get_bool("ntfspawnwave_enabled", true)
    );
    set!(
        respawning.chaosspawnwave_enabled,
        yaml.get_bool("chaosspawnwave_enabled", true)
    );
    set!(
        respawning.ntfminiwave_enabled,
        yaml.get_bool("ntfminiwave_enabled", true)
    );
    set!(
        respawning.chaosminiwave_enabled,
        yaml.get_bool("chaosminiwave_enabled", true)
    );
    set!(
        respawning.ntfspawnwave_size_percentage,
        yaml.get_float("ntfspawnwave_size_percentage", 0.65)
    );
    set!(
        respawning.chaosspawnwave_size_percentage,
        yaml.get_float("chaosspawnwave_size_percentage", 0.65)
    );
    set!(
        admin.enable_whitelist,
        yaml.get_bool("enable_whitelist", false)
    );
    set!(
        admin.ratelimit_commands_threshold,
        yaml.get_uint("ratelimit_commands_threshold", 150)
    );
    set!(
        admin.ratelimit_commands_window,
        yaml.get_uint("ratelimit_commands_window", 3)
    );
    set!(admin.ratelimit_kick, yaml.get_bool("ratelimit_kick", true));
    set!(admin.ip_banning, yaml.get_bool("ip_banning", true));
    set!(admin.gban_ban_ip, yaml.get_bool("gban_ban_ip", false));
    set!(
        admin.broadcast_kicks,
        yaml.get_bool("broadcast_kicks", false)
    );
    set!(
        admin.broadcast_kick_text,
        yaml.get_string(
            "broadcast_kick_text",
            "%nick% has been kicked from this server.",
        )
    );
    set!(
        admin.broadcast_kick_duration,
        yaml.get_ushort("broadcast_kick_duration", 5)
    );
    set!(admin.broadcast_bans, yaml.get_bool("broadcast_bans", true));
    set!(
        admin.broadcast_ban_text,
        yaml.get_string(
            "broadcast_ban_text",
            "%nick% has been banned from this server.",
        )
    );
    set!(
        admin.broadcast_ban_duration,
        yaml.get_ushort("broadcast_ban_duration", 5)
    );
    let email = yaml.get_string("contact_email", "");
    if email != "default" {
        set!(admin.contact_email, email);
    }

    // Inventory limits (ServerConfigSynchronizer.RefreshCategoryLimits/RefreshAmmoLimits).
    set!(
        inventory.limit_category_keycard,
        yaml.get_sbyte("limit_category_keycard", c.inventory.limit_category_keycard)
    );
    set!(
        inventory.limit_category_medical,
        yaml.get_sbyte("limit_category_medical", c.inventory.limit_category_medical)
    );
    set!(
        inventory.limit_category_scpitem,
        yaml.get_sbyte("limit_category_scpitem", c.inventory.limit_category_scpitem)
    );
    set!(
        inventory.limit_category_firearm,
        yaml.get_sbyte("limit_category_firearm", c.inventory.limit_category_firearm)
    );
    set!(
        inventory.limit_category_grenade,
        yaml.get_sbyte("limit_category_grenade", c.inventory.limit_category_grenade)
    );
    set!(
        inventory.limit_ammo9x19,
        yaml.get_ushort("limit_ammo9x19", c.inventory.limit_ammo9x19)
    );
    set!(
        inventory.limit_ammo556x45,
        yaml.get_ushort("limit_ammo556x45", c.inventory.limit_ammo556x45)
    );
    set!(
        inventory.limit_ammo762x39,
        yaml.get_ushort("limit_ammo762x39", c.inventory.limit_ammo762x39)
    );
    set!(
        inventory.limit_ammo44cal,
        yaml.get_ushort("limit_ammo44cal", c.inventory.limit_ammo44cal)
    );
    set!(
        inventory.limit_ammo12gauge,
        yaml.get_ushort("limit_ammo12gauge", c.inventory.limit_ammo12gauge)
    );

    // QueryServer constructor and ReloadConfig.
    let mut query = sl_console::QuerySettings {
        enabled: yaml.get_bool("enable_query", false),
        port_shift: yaml.get_int("query_port_shift", 0),
        administrator_password: yaml.get_string("query_administrator_password", ""),
        bind_ip1: yaml.get_string("query_bind_ip1", "0.0.0.0"),
        bind_ip2: yaml.get_string("query_bind_ip2", "::"),
        ip1_dual_mode: yaml.get_bool("query_socket_ip1_dualmode", false),
        ip2_dual_mode: yaml.get_bool("query_socket_ip2_dualmode", false),
        ip1_linger: yaml.get_bool("query_socket_ip1_linger", false),
        ip2_linger: yaml.get_bool("query_socket_ip2_linger", false),
        rx_buffer_size: yaml.get_ushort("query_rx_buffer_size", 4096),
        permissions: yaml.get_ulong("query_permissions", u64::MAX),
        kick_power: yaml.get_byte("query_kick_power", u8::MAX),
        timeout_ms: yaml.get_ushort("query_timeout_time", 10000),
        maximum_time_difference: yaml.get_int("query_maximum_time_difference", 120),
        clients_limit: yaml.get_int("query_clients_limit", 10),
    };
    // The template ships "none"; it is shorter than 8 characters, so the server refuses to
    // start with it, exactly as with the game's default file.
    if query.administrator_password == "default" {
        query.administrator_password = String::new();
    }

    // Preauth (kept even when the TOML has [authentication]; these keys have no TOML home).
    let mut preauth = PreauthOverrides {
        use_challenge: yaml.get_bool("preauth_challenge", true),
        challenge_mode: match yaml
            .get_string("preauth_challenge_mode", "reply")
            .to_lowercase()
            .as_str()
        {
            "md5" => 1,
            "sha1" => 2,
            _ => 0,
        },
        challenge_base_length: yaml.get_ushort("preauth_challenge_base_length", 16),
        challenge_secret_length: yaml.get_ushort("preauth_challenge_secret_length", 5),
        challenge_window_secs: yaml.get_ushort("preauth_challenge_time_window", 8).max(1),
        challenge_clean_period_secs: yaml.get_ushort("preauth_challenge_clean_period", 4).max(1),
        ip_rate_limiting: yaml.get_bool("enable_ip_ratelimit", true),
        user_rate_limiting: yaml.get_bool("enable_userid_ratelimit", true),
        ip_rate_limit_window_secs: yaml.get_ushort("ip_ratelimit_window", 3).max(1),
        user_rate_limit_window_secs: yaml.get_ushort("userid_ratelimit_window", 5).max(1),
        rejection_threshold: yaml.get_uint("rejection_suppression_threshold", 60),
        issued_threshold: yaml.get_uint("challenge_issuance_suppression_threshold", 50),
        delay_time: yaml.get_byte("connections_delay_time", 5),
        geoblock_ignore_whitelisted: yaml.get_bool("geoblocking_ignore_whitelisted", true),
        use_reserved_slots: yaml.get_bool("use_reserved_slots", true),
        trusted_proxies: Vec::new(),
    };
    if preauth.challenge_mode == 0 {
        preauth.challenge_secret_length = 0;
    }
    if yaml.get_bool("enable_proxy_ip_passthrough", false) {
        preauth.trusted_proxies = yaml.get_string_list("trusted_proxies_ip_addresses");
    }

    // FriendlyFireConfig (ReloadGameConfigs): the `ff_detector_*` block of the game file.
    let mut ffd_invalid = Vec::new();
    read_friendly_fire(yaml, &mut c.ff_detector, &mut ffd_invalid);

    // Diagnostics: what the file sets that this server does not apply, and what it does not
    // know at all. `GetKeys` includes list items, so only `key: ` lines count as keys here.
    let mut unsupported_used = Vec::new();
    let mut unknown = Vec::new();
    let mut seen = HashSet::new();
    for line in yaml.raw_data() {
        let Some((key, _)) = line.split_once(':') else {
            continue;
        };
        if line.starts_with(" - ") || !seen.insert(key.to_owned()) {
            continue;
        }
        if !known(key) {
            unknown.push(key.to_owned());
        } else if !supported(key) && present(key) {
            unsupported_used.push(key.to_owned());
        }
    }
    let crypto_debug_requested = yaml.get_bool("enable_crypto_debug", false);

    // The typed getters record every value they could not parse; surface those keys.
    let mut invalid = yaml.invalid_keys();
    invalid.extend(ffd_invalid);

    // Validate the merged result with the TOML rules (finite floats, nonempty queue...).
    GameplaySettings {
        config: c,
        server_name,
        query,
        preauth,
        unsupported_used,
        unknown,
        invalid,
        crypto_debug_requested,
    }
}

/// Loads the gameplay config over the TOML base. Missing values use the gameplay defaults.
pub fn load_overlay(
    base: &Config,
    path: &Path,
    toml_keys: &HashSet<String>,
    validate: bool,
) -> Result<GameplaySettings, ConfigError> {
    let yaml = match YamlConfig::load_with(path, validate) {
        Ok(yaml) => yaml,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => YamlConfig::new(),
        Err(e) => return Err(ConfigError::Io(path.display().to_string(), e)),
    };
    let settings = overlay(base, &yaml, toml_keys);
    settings
        .config
        .validate()
        .map_err(|e| ConfigError::Invalid(path.display().to_string(), e))?;
    Ok(settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sections(names: &[&str]) -> HashSet<String> {
        names.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn game_defaults_match_the_original_getters() {
        let yaml = YamlConfig::from_text("");
        let s = overlay(&Config::default(), &yaml, &HashSet::new());
        let c = &s.config;
        assert_eq!(s.server_name, "My Server Name");
        assert_eq!(c.lobby.player_list_title, "My Server Name");
        assert_eq!(c.lobby.waiting_time, 20);
        assert_eq!(c.network.slots, 20);
        assert_eq!(c.network.tickrate, 60);
        assert!(c.network.online);
        assert_eq!(c.roles.team_queue, DEFAULT_TEAM_QUEUE);
        assert_eq!(c.roles.late_join_time, 0.0);
        assert!(!c.gameplay.friendly_fire);
        assert_eq!(c.gameplay.friendly_fire_multiplier, 0.4);
        assert_eq!(c.gameplay.auto_round_restart_time, 10);
        assert_eq!(c.warhead.warhead_tminus_start_duration, 90);
        assert_eq!(c.warhead.warhead_cooldown, 40);
        assert!(c.warhead.dms_enabled);
        assert_eq!(c.warhead.dms_activation_time, 240.0);
        assert_eq!(c.authentication.timeout, 45);
        assert!(c.idle.idle_mode_enabled);
        assert_eq!(c.idle.idle_mode_time, 5000);
        assert_eq!(c.inventory.limit_ammo12gauge, 14);
        assert_eq!(c.inventory.limit_category_firearm, 1);
        // map_seed -1 means random, which Config expresses as 0.
        assert_eq!(c.world.seed, 0);
        // Query defaults: disabled, no password.
        assert!(!s.query.enabled);
        assert_eq!(s.query.rx_buffer_size, 4096);
        assert_eq!(s.query.permissions, u64::MAX);
    }

    #[test]
    fn gameplay_bootstrap_creates_an_independent_file_for_each_port() {
        let dir = std::env::temp_dir().join(format!("slrusted-gameplay-{}", std::process::id()));
        let (first, created) = config_gameplay_path(&dir, 7777, None, None).unwrap();
        assert!(created);
        assert!(
            std::fs::read_to_string(&first)
                .unwrap()
                .contains("# max_players: 20")
        );
        std::fs::write(&first, b"\xef\xbb\xbfmax_players: 27\r\n").unwrap();
        let (same, created) = config_gameplay_path(&dir, 7777, None, None).unwrap();
        assert_eq!(first, same);
        assert!(!created);
        assert_eq!(
            std::fs::read(first).unwrap(),
            b"\xef\xbb\xbfmax_players: 27\r\n"
        );
        let (second, created) = config_gameplay_path(&dir, 7778, None, None).unwrap();
        assert_ne!(same, second);
        assert!(created);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_rust_setting_does_not_mask_vanilla_settings_in_the_same_section() {
        let text = "[network]\ntickrate = 90\n[world]\ndata = 'private-data'\n[admin]\napp_folder = 'portable'\n";
        let base = Config::parse(text, "test").unwrap();
        let yaml = YamlConfig::from_text(
            "max_players: 50\nserver_tickrate: 30\nmap_seed: 42\nenable_whitelist: true\n",
        );
        let s = overlay(&base, &yaml, &Config::keys(text));
        assert_eq!(s.config.network.slots, 50);
        assert_eq!(s.config.network.tickrate, 90);
        assert_eq!(s.config.world.seed, 42);
        assert_eq!(s.config.world.data, Path::new("private-data"));
        assert!(s.config.admin.enable_whitelist);
        assert_eq!(s.config.admin.app_folder, Path::new("portable"));
    }

    #[test]
    fn toml_keys_win_over_the_game_file() {
        let yaml = YamlConfig::from_text(
            "max_players: 50\nserver_tickrate: 30\nfriendly_fire: true\nserver_name: Game\n",
        );
        let base = Config::parse("[network]\nslots = 12\n", "x").unwrap();
        let s = overlay(&base, &yaml, &sections(&["network"]));
        // [network] present: max_players and server_tickrate ignored.
        assert_eq!(s.config.network.slots, 12);
        assert_eq!(s.config.network.tickrate, 60);
        // [gameplay] absent: the game file applies.
        assert!(s.config.gameplay.friendly_fire);
        assert_eq!(s.config.lobby.player_list_title, "Game");
    }

    #[test]
    fn typed_values_and_clamps() {
        let yaml = YamlConfig::from_text(
            "max_players: 1,000\nauto_round_restart_time: 2\nlobby_waiting_time: 35\nstamina_balance_use: 0,1\nmap_seed: 42\nlate_join_time: 90\n",
        );
        let s = overlay(&Config::default(), &yaml, &HashSet::new());
        assert_eq!(s.config.network.slots, 1000);
        // RoundSummary clamps to 5..1000.
        assert_eq!(s.config.gameplay.auto_round_restart_time, 5);
        assert_eq!(s.config.lobby.waiting_time, 35);
        assert!((s.config.gameplay.stamina_balance_use - 0.1).abs() < 1e-6);
        assert_eq!(s.config.world.seed, 42);
        assert_eq!(s.config.roles.late_join_time, 90.0);
    }

    #[test]
    fn invalid_values_reported_and_defaults_kept() {
        let yaml =
            YamlConfig::from_text("max_players: banana\nfriendly_fire: yes\nserver_name: Ok\n");
        let s = overlay(&Config::default(), &yaml, &HashSet::new());
        assert_eq!(s.config.network.slots, 20);
        assert!(!s.config.gameplay.friendly_fire);
        assert!(s.invalid.contains(&"max_players".to_owned()));
        assert!(s.invalid.contains(&"friendly_fire".to_owned()));
        assert_eq!(s.server_name, "Ok");
    }

    #[test]
    fn unknown_and_unsupported_keys_are_diagnosed() {
        let yaml = YamlConfig::from_text(
            "server_name: X\nmade_up_key: 1\nafk_time: 60\nff_detector_round_enabled: true\n",
        );
        let s = overlay(&Config::default(), &yaml, &HashSet::new());
        assert_eq!(s.unknown, ["made_up_key"]);
        assert!(s.unsupported_used.contains(&"afk_time".to_owned()));
        // The friendly fire detector is ported: its keys are applied, not reported.
        assert!(
            !s.unsupported_used
                .contains(&"ff_detector_round_enabled".to_owned())
        );
        assert!(!s.unsupported_used.contains(&"server_name".to_owned()));
    }

    #[test]
    fn friendly_fire_detector_keys_are_read() {
        let yaml = YamlConfig::from_text(
            "ff_detector_round_action: KILL
ff_detector_life_action: noop
ff_detector_window_kills: 9
ff_detector_spawn_window_seconds: 30
ff_detector_round_ban_time: 2h
ff_detector_window_ban_time: 90m
ff_detector_round_adminchat_enable: true
ff_detector_round_adminchat_message: %nick did it
ff_detector_classD_can_damage_classD: true
",
        );
        let s = overlay(&Config::default(), &yaml, &HashSet::new());
        let ff = &s.config.ff_detector;
        // ParseAction lowercases: "KILL" is a kill.
        assert_eq!(ff.round_action, "KILL");
        assert_eq!(
            crate::FriendlyFire::parse_action(&ff.round_action),
            crate::FriendlyFireAction::Kill
        );
        assert_eq!(
            crate::FriendlyFire::parse_action(&ff.life_action),
            crate::FriendlyFireAction::Noop
        );
        assert_eq!(ff.window_kills, 9);
        assert_eq!(ff.spawn_window, 30);
        assert_eq!(ff.round_ban_time, 7200);
        assert_eq!(ff.window_ban_time, 5400);
        assert_eq!(ff.round_admin_message.as_deref(), Some("%nick did it"));
        // The toggle is off, so the default message is not stored.
        assert!(ff.life_admin_message.is_none());
        assert!(ff.ignore_class_d);
        assert!(s.invalid.is_empty(), "{:?}", s.invalid);
    }

    #[test]
    fn a_bad_ban_time_restores_every_ban_default() {
        let yaml = YamlConfig::from_text(
            "ff_detector_round_ban_time: 5x
ff_detector_window_ban_time: 1h
",
        );
        let s = overlay(&Config::default(), &yaml, &HashSet::new());
        let ff = &s.config.ff_detector;
        assert_eq!(ff.round_ban_time, 86400);
        // Misc.RelativeTimeToSeconds runs in one try/catch: the good value falls back too.
        assert_eq!(ff.window_ban_time, 57600);
        assert!(s.invalid.contains(&"ff_detector_round_ban_time".to_owned()));
        assert!(
            s.invalid
                .contains(&"ff_detector_window_ban_time".to_owned())
        );
    }

    #[test]
    fn kill_and_kick_explosion_actions_become_noop() {
        let yaml = YamlConfig::from_text(
            "ff_detector_explosion_after_disconnecting_action: Kick
",
        );
        let s = overlay(&Config::default(), &yaml, &HashSet::new());
        assert_eq!(
            s.config.ff_detector.explosion_after_disconnecting_action,
            "noop"
        );
    }

    #[test]
    fn query_settings_follow_the_file() {
        let yaml = YamlConfig::from_text(
            "enable_query: true\nquery_port_shift: 2\nquery_administrator_password: secret password\nquery_bind_ip1: 127.0.0.1\nquery_bind_ip2: default\nquery_rx_buffer_size: 8192\nquery_permissions: 65536\nquery_kick_power: 10\nquery_clients_limit: 3\nquery_timeout_time: 100\nquery_maximum_time_difference: -5\n",
        );
        let s = overlay(&Config::default(), &yaml, &HashSet::new());
        assert!(s.query.enabled);
        assert_eq!(s.query.port_shift, 2);
        assert_eq!(s.query.administrator_password, "secret password");
        assert_eq!(s.query.bind_ip1, "127.0.0.1");
        // `default` means the getter default ("::").
        assert_eq!(s.query.bind_ip2, "::");
        assert_eq!(s.query.rx_buffer_size, 8192);
        assert_eq!(s.query.permissions, 0x10000);
        assert_eq!(s.query.kick_power, 10);
        assert_eq!(s.query.clients_limit, 3);
        // The clamps are QueryServer's, applied at start; the raw values are kept here.
        assert_eq!(s.query.timeout_ms, 100);
        assert_eq!(s.query.maximum_time_difference, -5);
    }

    #[test]
    fn global_mute_channels_are_read_independently() {
        let yaml = YamlConfig::from_text("use_global_bans: false\nglobal_mutes_voicechat: false\n");
        let settings = overlay(&Config::default(), &yaml, &HashSet::new());
        assert!(settings.unknown.is_empty());
        assert!(settings.unsupported_used.is_empty());
        assert!(!settings.config.authentication.use_global_bans);
        assert!(!settings.config.authentication.global_mutes_voicechat);
        assert!(settings.config.authentication.global_mutes_intercom);
    }

    #[test]
    fn preauth_challenge_defaults_and_modes() {
        let s = overlay(
            &Config::default(),
            &YamlConfig::from_text(""),
            &HashSet::new(),
        );
        let p = s.preauth();
        assert!(p.use_challenge);
        assert_eq!(p.challenge_mode, 0);
        assert_eq!(p.challenge_base_length, 16);
        // Reply mode forces the secret length to 0.
        assert_eq!(p.challenge_secret_length, 0);
        assert_eq!(p.challenge_window_secs, 8);
        assert_eq!(p.ip_rate_limit_window_secs, 3);
        let yaml = YamlConfig::from_text(
            "preauth_challenge_mode: MD5\npreauth_challenge_secret_length: 3\nip_ratelimit_window: 0\n",
        );
        let s = overlay(&Config::default(), &yaml, &HashSet::new());
        assert_eq!(s.preauth().challenge_mode, 1);
        assert_eq!(s.preauth().challenge_secret_length, 3);
        // ReloadTimeWindows clamps 0 to 1.
        assert_eq!(s.preauth().ip_rate_limit_window_secs, 1);
    }

    #[test]
    fn crypto_debug_is_reported_not_applied() {
        let yaml = YamlConfig::from_text("enable_crypto_debug: true\n");
        let s = overlay(&Config::default(), &yaml, &HashSet::new());
        assert!(s.crypto_debug_requested);
    }

    #[test]
    fn inventory_limits_from_the_game_file() {
        let yaml = YamlConfig::from_text(
            "limit_category_firearm: 2\nlimit_category_keycard: -2\nlimit_ammo9x19: 0\nlimit_ammo12gauge: 30\n",
        );
        let s = overlay(&Config::default(), &yaml, &HashSet::new());
        assert_eq!(s.config.inventory.limit_category_firearm, 2);
        assert_eq!(s.config.inventory.limit_category_keycard, -2);
        assert_eq!(s.config.inventory.limit_ammo9x19, 0);
        assert_eq!(s.config.inventory.limit_ammo12gauge, 30);
    }

    #[test]
    fn wave_settings_from_the_game_file() {
        let yaml = YamlConfig::from_text(
            "ntfspawnwave_enabled: false\nchaosminiwave_enabled: false\nntfspawnwave_size_percentage: 0.4\n",
        );
        let s = overlay(&Config::default(), &yaml, &HashSet::new());
        assert_eq!(s.config.respawning.enabled(), [false, true, true, false]);
        assert_eq!(s.config.respawning.primary_sizes(), [0.4, 0.65]);
        assert!(
            !s.unsupported_used
                .contains(&"ntfspawnwave_enabled".to_owned())
        );
        // The TOML [respawning] section wins.
        let base = Config::parse("[respawning]\nntfspawnwave_enabled = true\n", "x").unwrap();
        let s = overlay(&base, &yaml, &sections(&["respawning"]));
        assert!(s.config.respawning.ntfspawnwave_enabled);
    }
}
