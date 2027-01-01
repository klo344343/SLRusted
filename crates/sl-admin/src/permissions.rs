//! Remote Admin groups and permissions: `PlayerPermissions`, `UserGroup` and
//! `PermissionsHandler`, loaded from `config_remoteadmin.txt`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::config_file::{YamlConfig, parse_comma_separated_string};
use crate::fileio;

/// `PlayerPermissions` (flags, `ulong`), values from `schema.json` `enums`.
pub mod perm {
    pub const KICKING_AND_SHORT_TERM_BANNING: u64 = 1;
    pub const BANNING_UP_TO_DAY: u64 = 2;
    pub const LONG_TERM_BANNING: u64 = 4;
    pub const FORCECLASS_SELF: u64 = 8;
    pub const FORCECLASS_TO_SPECTATOR: u64 = 16;
    pub const FORCECLASS_WITHOUT_RESTRICTIONS: u64 = 32;
    pub const GIVING_ITEMS: u64 = 64;
    pub const WARHEAD_EVENTS: u64 = 128;
    pub const RESPAWN_EVENTS: u64 = 256;
    pub const ROUND_EVENTS: u64 = 512;
    pub const SET_GROUP: u64 = 1024;
    pub const GAMEPLAY_DATA: u64 = 2048;
    pub const OVERWATCH: u64 = 4096;
    pub const FACILITY_MANAGEMENT: u64 = 8192;
    pub const PLAYERS_MANAGEMENT: u64 = 16384;
    pub const PERMISSIONS_MANAGEMENT: u64 = 32768;
    pub const SERVER_CONSOLE_COMMANDS: u64 = 65536;
    pub const VIEW_HIDDEN_BADGES: u64 = 131072;
    pub const SERVER_CONFIGS: u64 = 262144;
    pub const BROADCASTING: u64 = 524288;
    pub const PLAYER_SENSITIVE_DATA_ACCESS: u64 = 1048576;
    pub const NOCLIP: u64 = 2097152;
    pub const AFK_IMMUNITY: u64 = 4194304;
    pub const ADMIN_CHAT: u64 = 8388608;
    pub const VIEW_HIDDEN_GLOBAL_BADGES: u64 = 16777216;
    pub const ANNOUNCER: u64 = 33554432;
    pub const EFFECTS: u64 = 67108864;
    pub const FRIENDLY_FIRE_DETECTOR_IMMUNITY: u64 = 134217728;
    pub const FRIENDLY_FIRE_DETECTOR_TEMP_DISABLE: u64 = 268435456;
    pub const SERVER_LOG_LIVE_FEED: u64 = 536870912;
    pub const EXECUTE_AS: u64 = 1073741824;
    pub const VANISH: u64 = 2147483648;
}

/// `EnumUtils<PlayerPermissions>.Names`: every permission with its enum member name, in
/// declaration order (`PlayerPermissions.ToString()` of a single flag). The names are the keys
/// of the `Permissions` dictionary in `config_remoteadmin.txt`.
pub const PERMISSION_NAMES: [(u64, &str); 32] = [
    (
        perm::KICKING_AND_SHORT_TERM_BANNING,
        "KickingAndShortTermBanning",
    ),
    (perm::BANNING_UP_TO_DAY, "BanningUpToDay"),
    (perm::LONG_TERM_BANNING, "LongTermBanning"),
    (perm::FORCECLASS_SELF, "ForceclassSelf"),
    (perm::FORCECLASS_TO_SPECTATOR, "ForceclassToSpectator"),
    (
        perm::FORCECLASS_WITHOUT_RESTRICTIONS,
        "ForceclassWithoutRestrictions",
    ),
    (perm::GIVING_ITEMS, "GivingItems"),
    (perm::WARHEAD_EVENTS, "WarheadEvents"),
    (perm::RESPAWN_EVENTS, "RespawnEvents"),
    (perm::ROUND_EVENTS, "RoundEvents"),
    (perm::SET_GROUP, "SetGroup"),
    (perm::GAMEPLAY_DATA, "GameplayData"),
    (perm::OVERWATCH, "Overwatch"),
    (perm::FACILITY_MANAGEMENT, "FacilityManagement"),
    (perm::PLAYERS_MANAGEMENT, "PlayersManagement"),
    (perm::PERMISSIONS_MANAGEMENT, "PermissionsManagement"),
    (perm::SERVER_CONSOLE_COMMANDS, "ServerConsoleCommands"),
    (perm::VIEW_HIDDEN_BADGES, "ViewHiddenBadges"),
    (perm::SERVER_CONFIGS, "ServerConfigs"),
    (perm::BROADCASTING, "Broadcasting"),
    (
        perm::PLAYER_SENSITIVE_DATA_ACCESS,
        "PlayerSensitiveDataAccess",
    ),
    (perm::NOCLIP, "Noclip"),
    (perm::AFK_IMMUNITY, "AFKImmunity"),
    (perm::ADMIN_CHAT, "AdminChat"),
    (perm::VIEW_HIDDEN_GLOBAL_BADGES, "ViewHiddenGlobalBadges"),
    (perm::ANNOUNCER, "Announcer"),
    (perm::EFFECTS, "Effects"),
    (
        perm::FRIENDLY_FIRE_DETECTOR_IMMUNITY,
        "FriendlyFireDetectorImmunity",
    ),
    (
        perm::FRIENDLY_FIRE_DETECTOR_TEMP_DISABLE,
        "FriendlyFireDetectorTempDisable",
    ),
    (perm::SERVER_LOG_LIVE_FEED, "ServerLogLiveFeed"),
    (perm::EXECUTE_AS, "ExecuteAs"),
    (perm::VANISH, "Vanish"),
];

/// `PermissionsHandler.PermissionCodes`: the three-letter code of each permission.
pub const PERMISSION_CODES: [(u64, &str); 32] = [
    (perm::KICKING_AND_SHORT_TERM_BANNING, "BN1"),
    (perm::BANNING_UP_TO_DAY, "BN2"),
    (perm::LONG_TERM_BANNING, "BN3"),
    (perm::FORCECLASS_SELF, "FSE"),
    (perm::FORCECLASS_TO_SPECTATOR, "FSP"),
    (perm::FORCECLASS_WITHOUT_RESTRICTIONS, "FWR"),
    (perm::GIVING_ITEMS, "GIV"),
    (perm::WARHEAD_EVENTS, "EWA"),
    (perm::RESPAWN_EVENTS, "ERE"),
    (perm::ROUND_EVENTS, "ERO"),
    (perm::SET_GROUP, "SGR"),
    (perm::GAMEPLAY_DATA, "GMD"),
    (perm::OVERWATCH, "OVR"),
    (perm::FACILITY_MANAGEMENT, "FCM"),
    (perm::PLAYERS_MANAGEMENT, "PLM"),
    (perm::PERMISSIONS_MANAGEMENT, "PRM"),
    (perm::SERVER_CONSOLE_COMMANDS, "SCC"),
    (perm::VIEW_HIDDEN_BADGES, "VHB"),
    (perm::SERVER_CONFIGS, "CFG"),
    (perm::BROADCASTING, "BRC"),
    (perm::PLAYER_SENSITIVE_DATA_ACCESS, "CDA"),
    (perm::NOCLIP, "NCP"),
    (perm::AFK_IMMUNITY, "AFK"),
    (perm::ADMIN_CHAT, "ATC"),
    (perm::VIEW_HIDDEN_GLOBAL_BADGES, "GHB"),
    (perm::ANNOUNCER, "ANN"),
    (perm::EFFECTS, "EFF"),
    (perm::FRIENDLY_FIRE_DETECTOR_IMMUNITY, "FFI"),
    (perm::FRIENDLY_FIRE_DETECTOR_TEMP_DISABLE, "FFT"),
    (perm::SERVER_LOG_LIVE_FEED, "LLF"),
    (perm::EXECUTE_AS, "EXA"),
    (perm::VANISH, "VAN"),
];

/// `PlayerPermissionType` (`byte`), values from `schema.json` `enums`.
pub mod permission_type {
    pub const RA_ACCESS: u8 = 0;
    pub const VIEW_ACCESS: u8 = 1;
    pub const MISC: u8 = 2;
}

/// The enum member name of a built-in permission (`Enum.GetName`).
pub fn permission_name(value: u64) -> Option<&'static str> {
    PERMISSION_NAMES
        .iter()
        .find(|(v, _)| *v == value)
        .map(|(_, n)| *n)
}

/// The value of a built-in permission by enum member name (case-sensitive).
pub fn permission_value(name: &str) -> Option<u64> {
    PERMISSION_NAMES
        .iter()
        .find(|(_, n)| *n == name)
        .map(|(v, _)| *v)
}

/// ASCII case-insensitive variant for plugin-supplied permission names.
pub fn permission_value_ci(name: &str) -> Option<u64> {
    PERMISSION_NAMES
        .iter()
        .find(|(_, n)| n.eq_ignore_ascii_case(name))
        .map(|(v, _)| *v)
}

/// The `PermissionCodes` entry of a built-in permission.
pub fn permission_code(value: u64) -> Option<&'static str> {
    PERMISSION_CODES
        .iter()
        .find(|(v, _)| *v == value)
        .map(|(_, c)| *c)
}

/// The permission with the given `PermissionCodes` code.
pub fn permission_from_code(code: &str) -> Option<u64> {
    PERMISSION_CODES
        .iter()
        .find(|(_, c)| *c == code)
        .map(|(v, _)| *v)
}

/// `PlayerPermissionsExtensions.GetPermissionType`: which Remote Admin category a permission
/// belongs to. Only `RaAccess` permissions grant access to the Remote Admin panel.
pub fn permission_type(value: u64) -> u8 {
    const VIEW: u64 = perm::ADMIN_CHAT | perm::VIEW_HIDDEN_GLOBAL_BADGES;
    const RA: u64 = perm::KICKING_AND_SHORT_TERM_BANNING
        | perm::BANNING_UP_TO_DAY
        | perm::LONG_TERM_BANNING
        | perm::FORCECLASS_SELF
        | perm::FORCECLASS_TO_SPECTATOR
        | perm::FORCECLASS_WITHOUT_RESTRICTIONS
        | perm::GIVING_ITEMS
        | perm::WARHEAD_EVENTS
        | perm::RESPAWN_EVENTS
        | perm::ROUND_EVENTS
        | perm::SET_GROUP
        | perm::GAMEPLAY_DATA
        | perm::FACILITY_MANAGEMENT
        | perm::PLAYERS_MANAGEMENT
        | perm::PERMISSIONS_MANAGEMENT
        | perm::SERVER_CONSOLE_COMMANDS
        | perm::SERVER_CONFIGS
        | perm::BROADCASTING
        | perm::PLAYER_SENSITIVE_DATA_ACCESS
        | perm::ANNOUNCER
        | perm::EFFECTS
        | perm::SERVER_LOG_LIVE_FEED
        | perm::EXECUTE_AS;
    // The C# switch matches single flags only; anything else is Misc.
    if value.count_ones() == 1 && value & VIEW != 0 {
        permission_type::VIEW_ACCESS
    } else if value.count_ones() == 1 && value & RA != 0 {
        permission_type::RA_ACCESS
    } else {
        permission_type::MISC
    }
}

/// `PlayerPermissionsExtensions.GetPermissionTypeColor`.
pub fn permission_type_color(kind: u8) -> &'static str {
    match kind {
        permission_type::RA_ACCESS => "#F54842",
        permission_type::VIEW_ACCESS => "#BE83F2",
        _ => "#7FDB88",
    }
}

/// `UserGroup`: a Remote Admin group.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserGroup {
    pub name: String,
    pub badge_text: String,
    pub badge_color: String,
    pub permissions: u64,
    /// The local badge takes priority over a global one.
    pub cover: bool,
    pub hidden_by_default: bool,
    /// Defined only in the shared groups file.
    pub shared: bool,
    pub kick_power: u8,
    pub required_kick_power: u8,
}

/// `groups_sharing_mode` in `config_sharing.txt`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum GroupsSharingMode {
    /// `all`: every `SharedRoles` entry.
    #[default]
    All,
    /// `opt-in`: only the groups in `groups_opt_in_list`.
    OptIn(Vec<String>),
    /// `opt-out`: every group except those in `groups_opt_out_list`.
    OptOut(Vec<String>),
    /// Any other value: no shared group is used (the C# logs an error).
    Invalid(String),
}

impl GroupsSharingMode {
    /// Reads `groups_sharing_mode` and its lists from `config_sharing.txt`.
    pub fn from_sharing_config(config: &YamlConfig) -> Self {
        match config
            .get_string("groups_sharing_mode", "")
            .to_lowercase()
            .as_str()
        {
            "all" => Self::All,
            "opt-in" => Self::OptIn(config.get_string_list("groups_opt_in_list")),
            "opt-out" => Self::OptOut(config.get_string_list("groups_opt_out_list")),
            other => Self::Invalid(other.to_owned()),
        }
    }
}

/// Config sharing for groups (`ConfigSharing.Paths[4]`/`[5]`): the shared groups file, the
/// shared members file and the sharing mode. Both files are `None` when their share is
/// `disable`, which is the game's default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupSharing {
    /// `shared_groups.txt`: `SharedRoles`, `SharedPermissions` and group keys.
    pub groups: Option<PathBuf>,
    /// `shared_groups_members.txt`: `SharedMembers`.
    pub members: Option<PathBuf>,
    pub mode: GroupsSharingMode,
}

/// Errors of [`PermissionsHandler`].
#[derive(Debug, thiserror::Error)]
pub enum PermissionsError {
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("Group can't be found.")]
    GroupNotFound,
    #[error("Permission can't be found.")]
    PermissionNotFound,
    #[error("Permissions can't be found in the config.")]
    PermissionNotInConfig,
    #[error("The permission entry in the config is not a [list].")]
    InvalidPermissionList,
    #[error("Group already has that permission.")]
    AlreadyGranted,
    #[error("Group does not have that permission.")]
    NotGranted,
}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> PermissionsError + '_ {
    move |source| PermissionsError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Written when `config_remoteadmin.txt` does not exist (the official server copies its
/// `ConfigTemplates` file instead; this is SLRusted's own default in the same format).
pub const DEFAULT_REMOTE_ADMIN_CONFIG: &str = "\
# Remote Admin configuration (SLRusted default). The format is the same as the official
# server's config_remoteadmin.txt, so the file works with either.

# Who belongs to which group, one entry per line:
#  - 76561198000000000@steam: owner
#  - 100000000000000000@discord: moderator
Members:

# Remote Admin access for Northwood staff, managers and the global banning team.
enable_staff_access: false
enable_manager_access: true
enable_banteam_access: true
enable_banteam_reserved_slots: true
persistent_overwatch: true
enable_banteam_bypass_geoblocking: true

# Groups. Each group listed under Roles needs these keys:
#  <group>_badge: badge text
#  <group>_color: badge color name (\"none\" shows no badge)
#  <group>_cover: true if this badge is shown instead of the player's global badge
#  <group>_hidden: true if the badge starts hidden (players can use showtag/hidetag)
#  <group>_kick_power: how strong this group's kicks and bans are (0-255)
#  <group>_required_kick_power: kick power needed to kick or ban a member (0-255)

owner_badge: OWNER
owner_color: red
owner_cover: true
owner_hidden: false
owner_kick_power: 255
owner_required_kick_power: 255

admin_badge: ADMINISTRATOR
admin_color: red
admin_cover: true
admin_hidden: false
admin_kick_power: 2
admin_required_kick_power: 3

moderator_badge: MODERATOR
moderator_color: silver
moderator_cover: true
moderator_hidden: false
moderator_kick_power: 1
moderator_required_kick_power: 2

Roles:
 - owner
 - admin
 - moderator

# Which groups hold each permission.
Permissions:
 - KickingAndShortTermBanning: [owner, admin, moderator]
 - BanningUpToDay: [owner, admin, moderator]
 - LongTermBanning: [owner, admin]
 - ForceclassSelf: [owner, admin]
 - ForceclassToSpectator: [owner, admin, moderator]
 - ForceclassWithoutRestrictions: [owner, admin]
 - GivingItems: [owner, admin]
 - WarheadEvents: [owner, admin]
 - RespawnEvents: [owner, admin]
 - RoundEvents: [owner, admin]
 - SetGroup: [owner]
 - GameplayData: [owner, admin]
 - Overwatch: [owner, admin, moderator]
 - FacilityManagement: [owner, admin]
 - PlayersManagement: [owner, admin]
 - PermissionsManagement: [owner]
 - ServerConsoleCommands: [owner]
 - ViewHiddenBadges: [owner, admin, moderator]
 - ServerConfigs: [owner]
 - Broadcasting: [owner, admin, moderator]
 - PlayerSensitiveDataAccess: [owner, admin, moderator]
 - Noclip: [owner, admin]
 - AFKImmunity: [owner, admin, moderator]
 - AdminChat: [owner, admin, moderator]
 - ViewHiddenGlobalBadges: [owner, admin, moderator]
 - Announcer: [owner, admin]
 - Effects: [owner, admin]
 - FriendlyFireDetectorImmunity: [owner, admin, moderator]
 - FriendlyFireDetectorTempDisable: [owner, admin]
 - ServerLogLiveFeed: [owner, admin]
 - ExecuteAs: [owner]
 - Vanish: [owner]

# Password login to Remote Admin, granting override_password_role. \"none\" disables it.
# Prefer user ID based Members above; verified servers refuse passwords.
override_password: none
override_password_role: owner

# Let ServerConsoleCommands holders run \"!\" central server commands through Remote Admin.
allow_central_server_commands_as_ServerConsoleCommands: false

# Ban presets offered by the Remote Admin panel: - [seconds, reason]. Reasons cannot contain
# commas.
enable_predefined_ban_templates: true
PredefinedBanTemplates:
 - [0, Kick]
 - [3600, Disruptive behaviour]
 - [86400, Teamkilling]
 - [604800, Repeated rule breaking]
 - [31536000, Cheating]
";

/// A group's settings as read from one config file.
struct GroupKeys<'a> {
    local: &'a YamlConfig,
    shared: Option<&'a YamlConfig>,
    local_keys: &'a [String],
}

impl GroupKeys<'_> {
    /// The C# reads `{group}_{var}` from the local config when it defines the key (or when
    /// there is no shared config), otherwise from the shared config.
    fn source(&self, key: &str) -> &YamlConfig {
        match self.shared {
            Some(shared) if !self.local_keys.iter().any(|k| k == key) => shared,
            _ => self.local,
        }
    }

    fn string(&self, key: &str) -> String {
        self.source(key).get_string(key, "")
    }

    fn bool(&self, key: &str, def: bool) -> bool {
        self.source(key).get_bool(key, def)
    }

    fn byte(&self, key: &str) -> u8 {
        self.source(key).get_byte(key, 0)
    }
}

/// `PermissionsHandler`: groups, members and permissions of the Remote Admin config.
#[derive(Debug, Clone)]
pub struct PermissionsHandler {
    /// `ServerStatic.RolesConfig`.
    config: YamlConfig,
    sharing: GroupSharing,
    /// `ServerStatic.SharedGroupsConfig`.
    shared_groups: Option<YamlConfig>,
    /// `ServerStatic.SharedGroupsMembersConfig`.
    shared_members: Option<YamlConfig>,
    validate: bool,
    /// `Groups`, in `Roles` order.
    groups: Vec<UserGroup>,
    /// `Members`: user id to group name, in file order.
    members: Vec<(String, String)>,
    /// `Permissions`: every permission name with its value, built-in ones first.
    permissions: Vec<(String, u64)>,
    /// `_raPermissions`, as a mask.
    ra_permissions: u64,
    /// Remote Admin permissions added by [`PermissionsHandler::register_permission`].
    registered_ra: u64,
    full_perm: u64,
    last_perm: u64,
    override_password: String,
    override_role: String,
    staff_access: bool,
    manager_access: bool,
    ban_team_access: bool,
    ban_team_slots: bool,
    ban_team_geo_bypass: bool,
    northwood_access: bool,
    /// `CustomNetworkManager.IsVerified`.
    verified: bool,
    warnings: Vec<String>,
}

/// Creates a missing groups file so loading it does not fail.
fn ensure_file(path: &Path, default: &str) -> Result<(), PermissionsError> {
    if !path.exists() {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(io_error(path))?;
        }
        fileio::create_file(path, default.as_bytes()).map_err(io_error(path))?;
    }
    Ok(())
}

fn load_config(path: &Path, validate: bool) -> Result<YamlConfig, PermissionsError> {
    YamlConfig::load_with(path, validate).map_err(io_error(path))
}

/// Formats a group list the way the `pm group grant/revoke` commands write it.
fn format_group_list(list: &[String]) -> String {
    format!("[{}]", list.join(", "))
}

impl PermissionsHandler {
    /// Loads `config_remoteadmin.txt` with config validation and no group sharing, creating
    /// [`DEFAULT_REMOTE_ADMIN_CONFIG`] when the file is missing.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, PermissionsError> {
        Self::load_with(path, GroupSharing::default(), true)
    }

    /// Loads the Remote Admin config with group sharing (`new PermissionsHandler(ref
    /// RolesConfig, ref SharedGroupsConfig, ref SharedGroupsMembersConfig)`). Missing shared
    /// files are created empty (the C# copies Northwood's templates). `validate: false` is
    /// `-disableconfigvalidation`.
    pub fn load_with(
        path: impl AsRef<Path>,
        sharing: GroupSharing,
        validate: bool,
    ) -> Result<Self, PermissionsError> {
        let path = path.as_ref();
        ensure_file(path, DEFAULT_REMOTE_ADMIN_CONFIG)?;
        Self::with_config(load_config(path, validate)?, sharing, validate)
    }

    /// An in-memory handler parsed from config text, bound to no file (writers change memory
    /// only). Meant for tests; `from_text(DEFAULT_REMOTE_ADMIN_CONFIG)` gives the default
    /// groups.
    pub fn from_text(text: &str) -> Self {
        Self::with_config(YamlConfig::from_text(text), GroupSharing::default(), false)
            .expect("an in-memory config does no IO")
    }

    fn with_config(
        config: YamlConfig,
        sharing: GroupSharing,
        validate: bool,
    ) -> Result<Self, PermissionsError> {
        let mut handler = Self {
            config,
            sharing,
            shared_groups: None,
            shared_members: None,
            validate,
            groups: Vec::new(),
            members: Vec::new(),
            permissions: PERMISSION_NAMES
                .iter()
                .map(|(v, n)| ((*n).to_owned(), *v))
                .collect(),
            ra_permissions: 0,
            registered_ra: 0,
            full_perm: 0,
            last_perm: 1,
            override_password: String::new(),
            override_role: String::new(),
            staff_access: false,
            manager_access: false,
            ban_team_access: false,
            ban_team_slots: false,
            ban_team_geo_bypass: false,
            northwood_access: false,
            verified: false,
            warnings: Vec::new(),
        };
        handler.load_shared()?;
        handler.rebuild()?;
        Ok(handler)
    }

    fn load_shared(&mut self) -> Result<(), PermissionsError> {
        self.shared_groups = match &self.sharing.groups {
            Some(path) => {
                ensure_file(path, "# Shared groups: SharedRoles, SharedPermissions.\n")?;
                Some(load_config(path, self.validate)?)
            }
            None => None,
        };
        self.shared_members = match &self.sharing.members {
            Some(path) => {
                ensure_file(path, "# Shared members: SharedMembers.\n")?;
                Some(load_config(path, self.validate)?)
            }
            None => None,
        };
        Ok(())
    }

    /// The `PermissionsHandler` constructor body: builds groups, members and permissions from
    /// the loaded configs.
    fn rebuild(&mut self) -> Result<(), PermissionsError> {
        self.warnings.clear();
        let config = &self.config;
        self.override_password = config.get_string("override_password", "none");
        self.override_role = config.get_string("override_password_role", "owner");
        self.staff_access = config.get_bool("enable_staff_access", false);
        self.manager_access = config.get_bool("enable_manager_access", true);
        self.ban_team_access = config.get_bool("enable_banteam_access", true);
        self.ban_team_slots = config.get_bool("enable_banteam_reserved_slots", true);
        self.ban_team_geo_bypass = config.get_bool("enable_banteam_bypass_geoblocking", true);
        self.northwood_access = config.get_bool("enable_northwood_access", false);
        if self.northwood_access {
            self.warnings.push(
                "Northwood staff access is enabled: every Northwood staff member gets full \
                 Remote Admin access. Set enable_northwood_access to false unless this is a \
                 test server."
                    .to_owned(),
            );
        }

        let local_roles = config.get_string_list("Roles");
        let mut roles = local_roles.clone();
        if let Some(shared) = &self.shared_groups {
            let shared_roles = shared.get_string_list("SharedRoles");
            match &self.sharing.mode {
                GroupsSharingMode::All => roles.extend(shared_roles),
                GroupsSharingMode::OptIn(list) => {
                    roles.extend(shared_roles.into_iter().filter(|g| list.contains(g)));
                }
                GroupsSharingMode::OptOut(list) => {
                    roles.extend(shared_roles.into_iter().filter(|g| !list.contains(g)));
                }
                GroupsSharingMode::Invalid(mode) => self
                    .warnings
                    .push(format!("Invalid groups_sharing_mode \"{mode}\".")),
            }
        }

        let local_keys = config.get_keys();
        let keys = GroupKeys {
            local: config,
            shared: self.shared_groups.as_ref(),
            local_keys: &local_keys,
        };
        let mut groups: Vec<UserGroup> = Vec::new();
        for role in &roles {
            let badge_text = keys.string(&format!("{role}_badge"));
            let badge_color = keys.string(&format!("{role}_color"));
            let cover = keys.bool(&format!("{role}_cover"), true);
            let hidden_by_default = keys.bool(&format!("{role}_hidden"), false);
            let kick_power = keys.byte(&format!("{role}_kick_power"));
            let required_kick_power = keys.byte(&format!("{role}_required_kick_power"));
            if badge_text.is_empty() || badge_color.is_empty() {
                continue;
            }
            if groups.iter().any(|g| &g.name == role) {
                self.warnings
                    .push(format!("Group {role} is defined twice."));
                continue;
            }
            groups.push(UserGroup {
                name: role.clone(),
                badge_text,
                badge_color,
                permissions: 0,
                cover,
                hidden_by_default,
                shared: !local_roles.contains(role),
                kick_power,
                required_kick_power,
            });
        }
        self.groups = groups;

        let mut members = config.get_string_dictionary("Members");
        if let Some(shared) = &self.shared_members {
            for (user, group) in shared.get_string_dictionary("SharedMembers") {
                match members.iter().find(|(u, _)| *u == user) {
                    Some((_, existing)) => self.warnings.push(format!(
                        "{user} is a member of both {existing} and {group}; using {existing}."
                    )),
                    None => members.push((user, group)),
                }
            }
        }
        members.retain(|(_, group)| self.groups.iter().any(|g| &g.name == group));
        self.members = members;

        self.full_perm = 0;
        self.ra_permissions = self.registered_ra;
        for (_, value) in &self.permissions {
            self.full_perm |= value;
            self.last_perm = self.last_perm.max(*value);
            if permission_type(*value) == permission_type::RA_ACCESS {
                self.ra_permissions |= value;
            }
        }
        self.refresh_permissions();

        self.config
            .comment_invalid_values()
            .map_err(io_error(&self.config_path()))?;
        if let Some(shared) = &mut self.shared_groups {
            let path = shared.path().map(Path::to_path_buf).unwrap_or_default();
            shared.comment_invalid_values().map_err(io_error(&path))?;
        }
        Ok(())
    }

    /// `PermissionsHandler.RefreshPermissions`: recomputes every group's permission mask from
    /// `Permissions` (and `SharedPermissions`). List entries are matched to group names
    /// exactly, without trimming.
    pub fn refresh_permissions(&mut self) {
        for group in &mut self.groups {
            group.permissions = 0;
        }
        let local = self.config.get_string_dictionary("Permissions");
        let shared = self
            .shared_groups
            .as_ref()
            .map(|c| c.get_string_dictionary("SharedPermissions"));
        let lookup = |dict: &[(String, String)], name: &str| {
            dict.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
        };
        for (name, value) in &self.permissions {
            let mut holders = Vec::new();
            match lookup(&local, name) {
                Some(list) => match parse_comma_separated_string(&list) {
                    Some(list) => holders.extend(list),
                    None => self.warnings.push(format!(
                        "Permission {name} in the Remote Admin config is not a [list]."
                    )),
                },
                None => self.warnings.push(format!(
                    "The Remote Admin config does not define permission {name}."
                )),
            }
            if let Some(shared) = &shared {
                match lookup(shared, name) {
                    Some(list) => {
                        holders.extend(parse_comma_separated_string(&list).unwrap_or_default())
                    }
                    None => self.warnings.push(format!(
                        "The shared groups config does not define permission {name}."
                    )),
                }
            }
            for holder in holders {
                if let Some(group) = self.groups.iter_mut().find(|g| g.name == holder) {
                    group.permissions |= value;
                }
            }
        }
    }

    /// Re-reads every file and rebuilds (the `reload` command and `pm reload`).
    pub fn reload(&mut self) -> Result<(), PermissionsError> {
        let path = self.config_path();
        self.config.reload().map_err(io_error(&path))?;
        self.load_shared()?;
        self.rebuild()
    }

    /// Reloads with a new sharing layout (`ConfigSharing.Reload` changed the shared paths).
    pub fn reload_with_sharing(&mut self, sharing: GroupSharing) -> Result<(), PermissionsError> {
        self.sharing = sharing;
        self.reload()
    }

    /// `PermissionsHandler.RegisterPermission`: adds a permission with the next free bit (for
    /// plugins). Registered permissions survive [`Self::reload`] (the C# loses them whenever the
    /// handler is recreated).
    pub fn register_permission(&mut self, name: &str, remote_admin: bool, refresh: bool) -> u64 {
        if let Some((_, bit)) = self
            .permissions
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
        {
            return *bit;
        }
        let next = self.last_perm.wrapping_shl(1);
        if next == 0 {
            // Bit space exhausted: fail closed instead of wrapping to a dead zero bit.
            return 0;
        }
        self.last_perm = next;
        self.full_perm |= self.last_perm;
        self.permissions.push((name.to_owned(), self.last_perm));
        if remote_admin {
            self.registered_ra |= self.last_perm;
            self.ra_permissions |= self.last_perm;
        }
        if refresh {
            self.refresh_permissions();
        }
        self.last_perm
    }

    /// The Remote Admin config file.
    pub fn config(&self) -> &YamlConfig {
        &self.config
    }

    fn config_path(&self) -> PathBuf {
        self.config
            .path()
            .map(Path::to_path_buf)
            .unwrap_or_default()
    }

    /// What the C# logs while loading (duplicate groups, missing permission entries, ...).
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Sets `CustomNetworkManager.IsVerified`, which several access checks depend on.
    pub fn set_verified(&mut self, verified: bool) {
        self.verified = verified;
    }

    pub fn is_verified(&self) -> bool {
        self.verified
    }

    /// `PermissionsHandler.GetUserGroup`: the group of a member, by exact user id.
    pub fn user_group(&self, user_id: &str) -> Option<&UserGroup> {
        if user_id.is_empty() {
            return None;
        }
        let (_, group) = self.members.iter().find(|(u, _)| u == user_id)?;
        self.group(group)
    }

    /// `PermissionsHandler.GetGroup` (the C# returns a clone; clone it if you need one).
    pub fn group(&self, name: &str) -> Option<&UserGroup> {
        self.groups.iter().find(|g| g.name == name)
    }

    /// `GetAllGroups`, in `Roles` order.
    pub fn groups(&self) -> impl Iterator<Item = &UserGroup> {
        self.groups.iter()
    }

    /// `GetAllGroupsNames`.
    pub fn group_names(&self) -> Vec<&str> {
        self.groups.iter().map(|g| g.name.as_str()).collect()
    }

    /// `Members`: `(user id, group name)` pairs whose group exists.
    pub fn members(&self) -> impl Iterator<Item = (&str, &str)> {
        self.members.iter().map(|(u, g)| (u.as_str(), g.as_str()))
    }

    /// `Permissions`: every permission name with its value (`GetAllPermissions`).
    pub fn permissions(&self) -> &[(String, u64)] {
        &self.permissions
    }

    /// `GetPermissionName`, including registered permissions.
    pub fn get_permission_name(&self, value: u64) -> Option<&str> {
        self.permissions
            .iter()
            .find(|(_, v)| *v == value)
            .map(|(n, _)| n.as_str())
    }

    /// `GetPermissionValue`: 0 for an unknown name, as in C#.
    pub fn get_permission_value(&self, name: &str) -> u64 {
        self.permissions
            .iter()
            .find(|(n, _)| n == name)
            .map_or(0, |(_, v)| *v)
    }

    /// `FullPerm`: every permission bit.
    pub fn full_perm(&self) -> u64 {
        self.full_perm
    }

    /// `IsRaPermitted`: the mask holds at least one `RaAccess` permission.
    pub fn is_ra_permitted(&self, permissions: u64) -> bool {
        permissions & self.ra_permissions != 0
    }

    /// `PermissionsHandler.IsPermitted(ulong, ulong)`: true when the mask shares **any** bit
    /// with `check` (so a combined check passes with one of its permissions).
    pub fn is_permitted(permissions: u64, check: u64) -> bool {
        permissions & check != 0
    }

    /// `IsPermitted(ulong, PlayerPermissions[])`: any of the listed permissions; an empty list
    /// is always permitted.
    pub fn is_permitted_any(permissions: u64, check: &[u64]) -> bool {
        check.is_empty() || Self::is_permitted(permissions, check.iter().fold(0, |a, c| a | c))
    }

    /// `IsPermitted(ulong, string)`: by permission name, false for an unknown name.
    pub fn is_permitted_name(&self, permissions: u64, name: &str) -> bool {
        self.permissions
            .iter()
            .find(|(n, _)| n == name)
            .is_some_and(|(_, v)| Self::is_permitted(permissions, *v))
    }

    /// `IsPermitted(ulong, string[])`: any of the named permissions (unknown names ignored); an
    /// empty list is always permitted.
    pub fn is_permitted_names(&self, permissions: u64, names: &[&str]) -> bool {
        if names.is_empty() {
            return true;
        }
        let check = names
            .iter()
            .map(|n| self.get_permission_value(n))
            .fold(0, |a, v| a | v);
        Self::is_permitted(permissions, check)
    }

    /// PersistentOverwatchTracker reads this from the Remote Admin configuration.
    pub fn persistent_overwatch(&self) -> bool {
        self.config.get_bool("persistent_overwatch", true)
    }

    /// `OverridePassword` (`override_password`, `none` when unset).
    pub fn override_password(&self) -> &str {
        &self.override_password
    }

    /// `OverrideEnabled`: password login is allowed only on unverified servers and with a
    /// password of at least 8 UTF-16 units that mixes upper and lower case and has a character
    /// that is not a letter.
    pub fn override_enabled(&self) -> bool {
        let pw = self.override_password.as_str();
        !(pw.is_empty() || pw == "none") && self.override_refusal().is_none()
    }

    /// Why `OverrideEnabled` refuses a set password: the line the C# logs to the server
    /// console. `None` when the password is accepted or not set.
    pub fn override_refusal(&self) -> Option<&'static str> {
        let pw = self.override_password.as_str();
        if pw.is_empty() || pw == "none" {
            return None;
        }
        if self.verified {
            return Some(
                "Override password refused, Password authentication is disabled for verified servers.",
            );
        }
        if pw.encode_utf16().count() < 8 {
            return Some("Override password refused, because it's too short.");
        }
        if pw.to_lowercase() == pw || pw.to_uppercase() == pw {
            return Some("Override password refused, because it must contain mixed case chars.");
        }
        if pw.chars().any(|c| !c.is_alphabetic()) {
            return None;
        }
        Some("Override password refused, because it must contain digit or special symbol.")
    }

    /// `OverrideGroup`: the `override_password_role` group when password login is enabled.
    pub fn override_group(&self) -> Option<&UserGroup> {
        if !self.override_enabled() {
            return None;
        }
        self.group(&self.override_role)
    }

    /// `StaffAccess` (`enable_staff_access`).
    pub fn staff_access(&self) -> bool {
        self.staff_access
    }

    /// `ManagersAccess`: `enable_manager_access`, staff access, or a verified server.
    pub fn managers_access(&self) -> bool {
        self.manager_access || self.staff_access || self.verified
    }

    /// `BanningTeamAccess`: `enable_banteam_access`, staff access, or a verified server.
    pub fn banning_team_access(&self) -> bool {
        self.ban_team_access || self.staff_access || self.verified
    }

    /// `BanTeamSlots`: `enable_banteam_reserved_slots` or a verified server.
    pub fn ban_team_slots(&self) -> bool {
        self.ban_team_slots || self.verified
    }

    /// `BanTeamBypassGeo`: `enable_banteam_bypass_geoblocking` or a verified server.
    pub fn ban_team_bypass_geo(&self) -> bool {
        self.ban_team_geo_bypass || self.verified
    }

    /// `NorthwoodAccess` (`enable_northwood_access`).
    pub fn northwood_access(&self) -> bool {
        self.northwood_access
    }

    /// Re-reads the Remote Admin config after a writer changed it and rebuilds, as the
    /// commands do with `new PermissionsHandler(...)`.
    fn after_write(&mut self, result: io::Result<()>) -> Result<(), PermissionsError> {
        result.map_err(io_error(&self.config_path()))?;
        self.rebuild()
    }

    fn require_group(&self, group: &str) -> Result<(), PermissionsError> {
        self.group(group)
            .map(|_| ())
            .ok_or(PermissionsError::GroupNotFound)
    }

    /// `SetGroupCommand` (`setgroup <user id> <group|-1>`) persistence: writes
    /// ` - user_id: group` into `Members`, or removes the entry when `group` is `None`.
    /// Fails with [`PermissionsError::GroupNotFound`] for an unknown group.
    pub fn set_member(
        &mut self,
        user_id: &str,
        group: Option<&str>,
    ) -> Result<(), PermissionsError> {
        if let Some(group) = group {
            self.require_group(group)?;
        }
        let result = self
            .config
            .set_string_dictionary_item("Members", user_id, group);
        self.after_write(result)
    }

    /// Reads the group list of one permission from `Permissions` (as the `pm group
    /// grant/revoke` commands do), without the empty item `[]` parses to.
    fn permission_holders(
        &self,
        group: &str,
        permission: &str,
    ) -> Result<Vec<String>, PermissionsError> {
        self.require_group(group)?;
        if !self.permissions.iter().any(|(n, _)| n == permission) {
            return Err(PermissionsError::PermissionNotFound);
        }
        let dict = self.config.get_string_dictionary("Permissions");
        let (_, list) = dict
            .iter()
            .find(|(k, _)| k == permission)
            .ok_or(PermissionsError::PermissionNotInConfig)?;
        let mut list =
            parse_comma_separated_string(list).ok_or(PermissionsError::InvalidPermissionList)?;
        list.retain(|g| !g.is_empty());
        Ok(list)
    }

    fn write_permission_holders(
        &mut self,
        permission: &str,
        mut list: Vec<String>,
    ) -> Result<(), PermissionsError> {
        // `List<string>.Sort()` uses the culture comparer, which orders case-insensitively first.
        list.sort_by(|a, b| {
            a.to_lowercase()
                .cmp(&b.to_lowercase())
                .then_with(|| a.cmp(b))
        });
        let value = format_group_list(&list);
        let result =
            self.config
                .set_string_dictionary_item("Permissions", permission, Some(&value));
        self.after_write(result)
    }

    /// `pm group grant <group> <permission>` (`GrantCommand`): adds the group to the
    /// permission's list, sorted, written as `[a, b]`.
    ///
    /// Difference from C#: the official command checks for and adds the *permission name*
    /// to the list instead of the group name, so it never grants anything. This adds the group.
    pub fn grant_permission(
        &mut self,
        group: &str,
        permission: &str,
    ) -> Result<(), PermissionsError> {
        let mut list = self.permission_holders(group, permission)?;
        if list.iter().any(|g| g == group) {
            return Err(PermissionsError::AlreadyGranted);
        }
        list.push(group.to_owned());
        self.write_permission_holders(permission, list)
    }

    /// `pm group revoke <group> <permission>` (`RevokeCommand`), with the same fix as
    /// [`Self::grant_permission`]: removes the group from the permission's list.
    pub fn revoke_permission(
        &mut self,
        group: &str,
        permission: &str,
    ) -> Result<(), PermissionsError> {
        let mut list = self.permission_holders(group, permission)?;
        let before = list.len();
        list.retain(|g| g != group);
        if list.len() == before {
            return Err(PermissionsError::NotGranted);
        }
        self.write_permission_holders(permission, list)
    }

    /// `pm group settag <group> <text>` (`SetTagCommand`): writes `{group}_badge`.
    pub fn set_badge_text(&mut self, group: &str, text: &str) -> Result<(), PermissionsError> {
        self.require_group(group)?;
        let result = self
            .config
            .set_string(&format!("{group}_badge"), Some(text));
        self.after_write(result)
    }

    /// `pm group setcolor <group> <color>` (`SetColorCommand`): writes `{group}_color`. The
    /// command first checks the name against `ServerRoles.NamedColors` and rejects restricted
    /// colors; that check belongs to the caller.
    pub fn set_badge_color(&mut self, group: &str, color: &str) -> Result<(), PermissionsError> {
        self.require_group(group)?;
        let result = self
            .config
            .set_string(&format!("{group}_color"), Some(color));
        self.after_write(result)
    }

    /// `pm group enablecover`/`disablecover` (`EnableCoverCommand`/`DisableCoverCommand`):
    /// writes `{group}_cover: true|false`.
    pub fn set_cover(&mut self, group: &str, cover: bool) -> Result<(), PermissionsError> {
        self.require_group(group)?;
        let value = if cover { "true" } else { "false" };
        let result = self
            .config
            .set_string(&format!("{group}_cover"), Some(value));
        self.after_write(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fileio::test_dir::TestDir;

    #[test]
    fn tables_cover_every_bit_once() {
        let mut all = 0u64;
        for (i, (value, name)) in PERMISSION_NAMES.iter().enumerate() {
            assert_eq!(*value, 1u64 << i, "{name}");
            assert_eq!(PERMISSION_CODES[i].0, *value);
            all |= value;
        }
        assert_eq!(all, u64::from(u32::MAX));
        assert_eq!(permission_name(perm::AFK_IMMUNITY), Some("AFKImmunity"));
        assert_eq!(permission_value("Vanish"), Some(perm::VANISH));
        assert_eq!(
            permission_code(perm::PLAYER_SENSITIVE_DATA_ACCESS),
            Some("CDA")
        );
        assert_eq!(permission_from_code("NCP"), Some(perm::NOCLIP));
        assert_eq!(
            permission_type(perm::ADMIN_CHAT),
            permission_type::VIEW_ACCESS
        );
        assert_eq!(permission_type(perm::NOCLIP), permission_type::MISC);
        assert_eq!(permission_type(perm::VANISH), permission_type::MISC);
        assert_eq!(
            permission_type(perm::EXECUTE_AS),
            permission_type::RA_ACCESS
        );
        assert_eq!(
            permission_type(perm::EXECUTE_AS | perm::EFFECTS),
            permission_type::MISC
        );
    }

    #[test]
    fn creates_and_loads_default_config() {
        let dir = TestDir::new("perm-default");
        let path = dir.join("sub").join("config_remoteadmin.txt");
        let handler = PermissionsHandler::load(&path).unwrap();
        assert_eq!(
            fileio::read_text(&path).unwrap(),
            DEFAULT_REMOTE_ADMIN_CONFIG
        );
        assert_eq!(handler.group_names(), ["owner", "admin", "moderator"]);
        assert_eq!(handler.members().count(), 0);
        assert!(handler.warnings().is_empty(), "{:?}", handler.warnings());
        let owner = handler.group("owner").unwrap();
        assert_eq!(owner.permissions, handler.full_perm());
        assert_eq!(owner.kick_power, 255);
        assert!(owner.cover && !owner.hidden_by_default && !owner.shared);
        let moderator = handler.group("moderator").unwrap();
        assert!(PermissionsHandler::is_permitted(
            moderator.permissions,
            perm::KICKING_AND_SHORT_TERM_BANNING
        ));
        assert!(!PermissionsHandler::is_permitted(
            moderator.permissions,
            perm::GIVING_ITEMS
        ));
        assert!(handler.is_ra_permitted(moderator.permissions));
        assert!(!handler.is_ra_permitted(perm::NOCLIP | perm::ADMIN_CHAT));
        assert_eq!(handler.override_password(), "none");
        assert!(!handler.override_enabled());
        assert!(!handler.staff_access());
        assert!(handler.managers_access() && handler.banning_team_access());
        assert!(handler.ban_team_slots() && handler.ban_team_bypass_geo());
        assert!(!handler.northwood_access());
    }

    const CUSTOM: &str = "\
Members:
 - 1@steam: boss
 - 2@steam: ghost
 - 3@steam: helper
enable_staff_access: false
enable_manager_access: false
enable_banteam_access: false
enable_banteam_reserved_slots: false
enable_banteam_bypass_geoblocking: false
boss_badge: BOSS
boss_color: red
boss_cover: false
boss_hidden: true
boss_kick_power: 10
boss_required_kick_power: x
helper_badge: HELPER
helper_color: silver
helper_cover: default
helper_hidden: default
helper_kick_power: default
helper_required_kick_power: default
nobadge_badge:
nobadge_color: red
nobadge_cover: true
nobadge_hidden: false
nobadge_kick_power: 0
nobadge_required_kick_power: 0
Roles:
 - boss
 - helper
 - nobadge
 - boss
Permissions:
 - Noclip: [boss, helper]
 - GivingItems: [boss,  helper]
 - Broadcasting: helper
override_password: Abcdefg1
override_password_role: boss
";

    fn custom(dir: &TestDir) -> PathBuf {
        let path = dir.join("config_remoteadmin.txt");
        fileio::write_string(&path, CUSTOM).unwrap();
        path
    }

    #[test]
    fn parses_groups_members_and_permissions() {
        let dir = TestDir::new("perm-custom");
        let path = custom(&dir);
        let mut handler = PermissionsHandler::load(&path).unwrap();
        // `nobadge` has an empty badge; the second `boss` is a duplicate.
        assert_eq!(handler.group_names(), ["boss", "helper"]);
        assert!(
            handler
                .warnings()
                .iter()
                .any(|w| w.contains("defined twice"))
        );
        assert!(
            handler
                .warnings()
                .iter()
                .any(|w| w.contains("Broadcasting"))
        );
        let boss = handler.group("boss").unwrap();
        assert!(!boss.cover && boss.hidden_by_default);
        assert_eq!((boss.kick_power, boss.required_kick_power), (10, 0));
        // `[boss,  helper]` leaves " helper" untrimmed, which is not a group.
        assert_eq!(boss.permissions, perm::NOCLIP | perm::GIVING_ITEMS);
        let helper = handler.group("helper").unwrap();
        assert!(helper.cover && !helper.hidden_by_default);
        assert_eq!(helper.permissions, perm::NOCLIP);
        // Member of an unknown group is dropped.
        assert_eq!(
            handler.members().collect::<Vec<_>>(),
            [("1@steam", "boss"), ("3@steam", "helper")]
        );
        assert_eq!(handler.user_group("1@steam").unwrap().name, "boss");
        assert!(handler.user_group("2@steam").is_none());
        assert!(handler.user_group("").is_none());
        assert!(handler.user_group("1@STEAM").is_none());
        // Invalid byte was commented out in the file.
        let text = fileio::read_text(&path).unwrap();
        assert!(text.contains("#INVALID BYTE - boss_required_kick_power: x"));

        assert!(handler.override_enabled());
        assert_eq!(handler.override_group().unwrap().name, "boss");
        assert!(!handler.managers_access() && !handler.ban_team_slots());
        handler.set_verified(true);
        assert!(!handler.override_enabled());
        assert!(handler.managers_access() && handler.banning_team_access());
        assert!(handler.ban_team_slots() && handler.ban_team_bypass_geo());
    }

    #[test]
    fn permission_checks() {
        let dir = TestDir::new("perm-checks");
        let mut handler = PermissionsHandler::load(custom(&dir)).unwrap();
        assert!(PermissionsHandler::is_permitted(
            perm::NOCLIP,
            perm::NOCLIP | perm::VANISH
        ));
        assert!(!PermissionsHandler::is_permitted(0, perm::NOCLIP));
        assert!(PermissionsHandler::is_permitted_any(0, &[]));
        assert!(PermissionsHandler::is_permitted_any(
            perm::VANISH,
            &[perm::NOCLIP, perm::VANISH]
        ));
        assert!(handler.is_permitted_name(perm::NOCLIP, "Noclip"));
        assert!(!handler.is_permitted_name(perm::NOCLIP, "Nope"));
        assert!(handler.is_permitted_names(perm::NOCLIP, &["Nope", "Noclip"]));
        assert_eq!(handler.get_permission_value("Nope"), 0);
        let custom = handler.register_permission("plugin.thing", true, true);
        assert_eq!(custom, perm::VANISH << 1);
        assert_eq!(handler.get_permission_name(custom), Some("plugin.thing"));
        assert!(handler.is_ra_permitted(custom));
        assert_eq!(handler.full_perm(), u64::from(u32::MAX) | custom);
    }

    #[test]
    fn override_password_rules() {
        let dir = TestDir::new("perm-override");
        let path = custom(&dir);
        let mut handler = PermissionsHandler::load(&path).unwrap();
        for (pw, ok) in [
            ("Abcdefg1", true),
            ("Abcdef1", false),
            ("abcdefg1", false),
            ("ABCDEFG1", false),
            ("Abcdefgh", false),
            ("Abcdefg!", true),
            ("none", false),
        ] {
            handler.override_password = pw.to_owned();
            assert_eq!(handler.override_enabled(), ok, "{pw}");
            assert_eq!(
                handler.override_refusal().is_none(),
                ok || pw == "none",
                "{pw}"
            );
        }
        handler.override_password = "Abcdef1".to_owned();
        assert_eq!(
            handler.override_refusal(),
            Some("Override password refused, because it's too short.")
        );
        handler.override_password = "Abcdefgh".to_owned();
        assert_eq!(
            handler.override_refusal(),
            Some("Override password refused, because it must contain digit or special symbol.")
        );
    }

    #[test]
    fn in_memory_handler() {
        let mut handler = PermissionsHandler::from_text(DEFAULT_REMOTE_ADMIN_CONFIG);
        assert_eq!(handler.group_names(), ["owner", "admin", "moderator"]);
        handler.set_member("1@steam", Some("admin")).unwrap();
        assert_eq!(handler.user_group("1@steam").unwrap().name, "admin");
        handler.reload().unwrap();
        assert_eq!(handler.user_group("1@steam").unwrap().name, "admin");
    }

    #[test]
    fn set_member_persists() {
        let dir = TestDir::new("perm-members");
        let path = dir.join("config_remoteadmin.txt");
        let mut handler = PermissionsHandler::load(&path).unwrap();
        handler
            .set_member("76561198000000001@steam", Some("admin"))
            .unwrap();
        handler.set_member("2@discord", Some("moderator")).unwrap();
        assert!(matches!(
            handler.set_member("3@steam", Some("nope")),
            Err(PermissionsError::GroupNotFound)
        ));
        assert_eq!(
            handler.user_group("76561198000000001@steam").unwrap().name,
            "admin"
        );

        let reloaded = PermissionsHandler::load(&path).unwrap();
        assert_eq!(
            reloaded.members().collect::<Vec<_>>(),
            [
                ("76561198000000001@steam", "admin"),
                ("2@discord", "moderator")
            ]
        );
        let lines = fileio::read_lines(&path).unwrap();
        let members = lines.iter().position(|l| l == "Members:").unwrap();
        assert_eq!(lines[members + 1], " - 76561198000000001@steam: admin");

        handler
            .set_member("76561198000000001@steam", Some("owner"))
            .unwrap();
        handler.set_member("2@discord", None).unwrap();
        handler.set_member("never@steam", None).unwrap();
        let reloaded = PermissionsHandler::load(&path).unwrap();
        assert_eq!(
            reloaded.members().collect::<Vec<_>>(),
            [("76561198000000001@steam", "owner")]
        );
        assert!(!fileio::read_text(&path).unwrap().contains("never@steam"));
    }

    #[test]
    fn group_mutations_persist() {
        let dir = TestDir::new("perm-groups");
        let path = dir.join("config_remoteadmin.txt");
        let mut handler = PermissionsHandler::load(&path).unwrap();
        handler
            .grant_permission("moderator", "GivingItems")
            .unwrap();
        assert!(matches!(
            handler.grant_permission("moderator", "GivingItems"),
            Err(PermissionsError::AlreadyGranted)
        ));
        assert!(matches!(
            handler.grant_permission("moderator", "Nope"),
            Err(PermissionsError::PermissionNotFound)
        ));
        assert!(matches!(
            handler.grant_permission("nope", "Noclip"),
            Err(PermissionsError::GroupNotFound)
        ));
        handler.revoke_permission("owner", "Vanish").unwrap();
        assert!(matches!(
            handler.revoke_permission("owner", "Vanish"),
            Err(PermissionsError::NotGranted)
        ));
        handler.set_badge_text("admin", "BIG ADMIN").unwrap();
        handler.set_badge_color("admin", "silver").unwrap();
        handler.set_cover("admin", false).unwrap();

        let reloaded = PermissionsHandler::load(&path).unwrap();
        let moderator = reloaded.group("moderator").unwrap();
        assert!(PermissionsHandler::is_permitted(
            moderator.permissions,
            perm::GIVING_ITEMS
        ));
        assert!(!PermissionsHandler::is_permitted(
            reloaded.group("owner").unwrap().permissions,
            perm::VANISH
        ));
        let admin = reloaded.group("admin").unwrap();
        assert_eq!(admin.badge_text, "BIG ADMIN");
        assert_eq!(admin.badge_color, "silver");
        assert!(!admin.cover);
        let text = fileio::read_text(&path).unwrap();
        assert!(text.contains(" - GivingItems: [admin, moderator, owner]"));
        assert!(text.contains(" - Vanish: []"));
        // Revoking down to nothing and granting again starts from an empty list.
        let mut handler = reloaded;
        handler.grant_permission("admin", "Vanish").unwrap();
        assert!(
            fileio::read_text(&path)
                .unwrap()
                .contains(" - Vanish: [admin]")
        );
    }

    #[test]
    fn shared_groups() {
        let dir = TestDir::new("perm-shared");
        let local = dir.join("config_remoteadmin.txt");
        fileio::write_string(
            &local,
            "Members:\n - 1@steam: sys\nRoles:\n - loc\nloc_badge: L\nloc_color: red\n\
             sys_color: silver\nPermissions:\n - Noclip: [loc, sys]\n",
        )
        .unwrap();
        let groups = dir.join("shared").join("shared_groups.txt");
        fs::create_dir_all(groups.parent().unwrap()).unwrap();
        fileio::write_string(
            &groups,
            "SharedRoles:\n - sys\n - vip\nsys_badge: SYS\nsys_color: red\nsys_kick_power: 9\n\
             vip_badge: VIP\nvip_color: red\nSharedPermissions:\n - Vanish: [sys]\n",
        )
        .unwrap();
        let members = dir.join("shared").join("shared_groups_members.txt");
        fileio::write_string(
            &members,
            "SharedMembers:\n - 1@steam: loc\n - 2@steam: vip\n",
        )
        .unwrap();

        let sharing = GroupSharing {
            groups: Some(groups.clone()),
            members: Some(members.clone()),
            mode: GroupsSharingMode::OptOut(vec!["vip".to_owned()]),
        };
        let handler = PermissionsHandler::load_with(&local, sharing, true).unwrap();
        assert_eq!(handler.group_names(), ["loc", "sys"]);
        let sys = handler.group("sys").unwrap();
        assert!(sys.shared);
        assert_eq!(sys.badge_text, "SYS");
        // A key defined locally wins over the shared one.
        assert_eq!(sys.badge_color, "silver");
        assert_eq!(sys.kick_power, 9);
        assert_eq!(sys.permissions, perm::NOCLIP | perm::VANISH);
        // Local membership wins; vip is opted out so 2@steam is dropped.
        assert_eq!(handler.members().collect::<Vec<_>>(), [("1@steam", "sys")]);
        assert!(handler.warnings().iter().any(|w| w.contains("1@steam")));

        let all = GroupSharing {
            groups: Some(groups),
            members: Some(members),
            mode: GroupsSharingMode::All,
        };
        let handler = PermissionsHandler::load_with(&local, all, true).unwrap();
        assert_eq!(handler.group_names(), ["loc", "sys", "vip"]);
        assert_eq!(handler.user_group("2@steam").unwrap().name, "vip");
    }
}
