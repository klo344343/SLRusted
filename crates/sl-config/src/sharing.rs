//! `GameCore.ConfigSharing`: sharing administrative files between server ports.
//!
//! `config_sharing.txt` names a share group per file kind; `disable` (the default) keeps the
//! file in the per-port folder. Any other value puts it under `config/<group>/`, so several
//! ports read and write the same bans, mutes, whitelist, reserved slots or groups.
//! The `gameplay_database` share is used for the round-start SCP ticket file.

use std::path::{Path, PathBuf};

use sl_admin::permissions::{GroupSharing, GroupsSharingMode};
use sl_admin::{AdminPaths, YamlConfig};

/// `ConfigSharing.ConfigShare` indices.
const SHARES: [&str; 7] = [
    "bans",
    "mutes",
    "whitelist",
    "reserved_slots",
    "groups",
    "groups_members",
    "gameplay_database",
];

/// `ConfigSharing.Paths`: the directory of each share (`None` for a disabled groups share,
/// which has no per-port fallback in the C#).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sharing {
    /// Per-kind directories; index matches [`SHARES`]. `None` only for disabled groups.
    pub paths: [Option<PathBuf>; 7],
    /// `groups_sharing_mode` with its opt-in/opt-out lists.
    pub groups_mode: GroupsSharingMode,
}

/// `ConfigFile.GetConfigPath("config_sharing")`: the per-port sharing config. SLRusted writes
/// its own default file (the game's template values) when missing; an existing file is kept.
pub fn config_sharing_path(
    app_folder: &Path,
    port: u16,
    config_folder: Option<&Path>,
) -> std::io::Result<PathBuf> {
    let dir = match config_folder {
        Some(folder) => folder.to_path_buf(),
        None => app_folder.join("config").join(port.to_string()),
    };
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("config_sharing.txt");
    // Default configuration for a standalone port.
    let default = "\
# Sharing of administrative files between server ports on this machine (SLRusted default,
# the same format as the official config_sharing.txt).
# Put a share group name to share that data, or \"disable\" to keep it per-port.

bans: disable
mutes: disable
whitelist: disable
reserved_slots: disable
groups: disable
groups_members: disable
gameplay_database: disable

# Groups sharing mode: all, opt-in (share only selected), opt-out (share all without selected)
groups_sharing_mode: all

# Only for groups_sharing_mode opt-in:
groups_opt_in_list: []

# Only for groups_sharing_mode opt-out:
groups_opt_out_list: []
";
    sl_admin::fileio::create_file(&path, default.as_bytes())?;
    Ok(path)
}

impl Sharing {
    /// `ConfigSharing.Reload`: reads the shares from `config_sharing.txt` and creates the
    /// shared directories (and, for groups, the shared files) as the C# does.
    pub fn load(
        config: &YamlConfig,
        app_folder: &Path,
        port: u16,
        config_folder: Option<&Path>,
    ) -> std::io::Result<Self> {
        let per_port = match config_folder {
            Some(folder) => folder.to_path_buf(),
            None => app_folder.join("config").join(port.to_string()),
        };
        let mut paths: [Option<PathBuf>; 7] = Default::default();
        for (i, key) in SHARES.iter().enumerate() {
            let share = config.get_string(key, "disable");
            if share == "disable" || share == "default" {
                // Groups and their members have no per-port fallback in the C#.
                paths[i] = if i == 4 || i == 5 {
                    None
                } else {
                    Some(per_port.clone())
                };
            } else {
                let dir = app_folder.join("config").join(&share);
                std::fs::create_dir_all(&dir)?;
                if i == 4 {
                    let groups = dir.join("shared_groups.txt");
                    sl_admin::fileio::create_file(
                        &groups,
                        b"# Shared groups: SharedRoles, SharedPermissions and group keys.\n",
                    )?;
                }
                if i == 5 {
                    let members = dir.join("shared_groups_members.txt");
                    sl_admin::fileio::create_file(&members, b"# Shared members: SharedMembers.\n")?;
                }
                paths[i] = Some(dir);
            }
        }
        Ok(Self {
            paths,
            groups_mode: GroupsSharingMode::from_sharing_config(config),
        })
    }

    /// The [`AdminPaths`] with each file kind moved to its share directory.
    pub fn admin_paths(&self, base: &AdminPaths) -> AdminPaths {
        let mut paths = base.clone();
        if let Some(dir) = &self.paths[0] {
            paths.bans_dir = Some(dir.clone());
        }
        if let Some(dir) = &self.paths[1] {
            paths.mutes_dir = Some(dir.clone());
        }
        if let Some(dir) = &self.paths[2] {
            paths.whitelist_dir = Some(dir.clone());
        }
        if let Some(dir) = &self.paths[3] {
            paths.reserved_slots_dir = Some(dir.clone());
        }
        paths
    }

    /// ScpTicketsLoader lives in the optional gameplay database share.
    pub fn scp_tickets_file(&self, per_port: &Path) -> PathBuf {
        self.paths[6]
            .as_deref()
            .unwrap_or(per_port)
            .join("ScpTickets.txt")
    }

    /// The [`GroupSharing`] for `PermissionsHandler::load_with`.
    pub fn group_sharing(&self) -> GroupSharing {
        GroupSharing {
            groups: self.paths[4].as_ref().map(|d| d.join("shared_groups.txt")),
            members: self.paths[5]
                .as_ref()
                .map(|d| d.join("shared_groups_members.txt")),
            mode: self.groups_mode.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "slrusted-sharing-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn disabled_shares_keep_the_per_port_folder() {
        let dir = temp_dir("disabled");
        let config = YamlConfig::from_text("bans: disable\ngroups: disable\n");
        let sharing = Sharing::load(&config, &dir, 7777, None).unwrap();
        let per_port = dir.join("config").join("7777");
        assert_eq!(sharing.paths[0].as_deref(), Some(per_port.as_path()));
        assert_eq!(sharing.paths[4], None);
        assert_eq!(sharing.paths[5], None);
        let base = AdminPaths::new(&dir, 7777);
        let paths = sharing.admin_paths(&base);
        assert_eq!(
            paths.bans(sl_admin::BanType::Ip),
            base.bans(sl_admin::BanType::Ip)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn named_shares_move_files_and_create_group_templates() {
        let dir = temp_dir("named");
        let config = YamlConfig::from_text(
            "bans: global\nmutes: global\nwhitelist: disable\ngroups: staff\ngroups_members: staff\ngroups_sharing_mode: opt-in\ngroups_opt_in_list:\n - vip\n",
        );
        let sharing = Sharing::load(&config, &dir, 7777, None).unwrap();
        let global = dir.join("config").join("global");
        let staff = dir.join("config").join("staff");
        assert_eq!(sharing.paths[0].as_deref(), Some(global.as_path()));
        assert!(staff.join("shared_groups.txt").exists());
        assert!(staff.join("shared_groups_members.txt").exists());
        let base = AdminPaths::new(&dir, 7777);
        let paths = sharing.admin_paths(&base);
        assert_eq!(
            paths.bans(sl_admin::BanType::UserId),
            global.join("UserIdBans.txt")
        );
        assert_eq!(paths.mutes(), global.join("mutes.txt"));
        assert_eq!(paths.whitelist(), base.whitelist());
        let groups = sharing.group_sharing();
        assert_eq!(groups.groups, Some(staff.join("shared_groups.txt")));
        assert_eq!(
            groups.mode,
            GroupsSharingMode::OptIn(vec!["vip".to_owned()])
        );
        // A second load keeps the created files.
        let before = std::fs::read_to_string(staff.join("shared_groups.txt")).unwrap();
        Sharing::load(&config, &dir, 7778, None).unwrap();
        assert_eq!(
            std::fs::read_to_string(staff.join("shared_groups.txt")).unwrap(),
            before
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sharing_file_is_created_once() {
        let dir = temp_dir("create");
        let path = config_sharing_path(&dir, 7777, None).unwrap();
        assert!(path.exists());
        std::fs::write(&path, "bans: mine\n").unwrap();
        let again = config_sharing_path(&dir, 7777, None).unwrap();
        assert_eq!(std::fs::read_to_string(again).unwrap(), "bans: mine\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
