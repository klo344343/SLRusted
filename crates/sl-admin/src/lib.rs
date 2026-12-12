//! Remote Admin data: permissions and groups, bans, the whitelist, reserved slots, mutes and
//! the server logs.
//!
//! The files are laid out like the official server's app folder (`FileManager.GetAppFolder`):
//!
//! ```text
//! <app>/config/<port>/config_remoteadmin.txt   PermissionsHandler (ServerStatic.RolesConfig)
//! <app>/config/<port>/UserIdBans.txt           BanHandler, ConfigSharing.Paths[0]
//! <app>/config/<port>/IpBans.txt               BanHandler, ConfigSharing.Paths[0]
//! <app>/config/<port>/mutes.txt                VoiceChatMutes, ConfigSharing.Paths[1]
//! <app>/config/<port>/UserIDWhitelist.txt      WhiteList, ConfigSharing.Paths[2]
//! <app>/config/<port>/UserIDReservedSlots.txt  ReservedSlot, ConfigSharing.Paths[3]
//! <app>/ServerLogs/<port>/Round <start>.txt    ServerLogs
//! ```
//!
//! Config sharing (`config_sharing.txt`) is applied by `sl-config::sharing`: it moves each
//! file kind to its share directory through the optional dirs below. With no sharing every
//! list lives in the per-port folder, which is the game's default.

pub mod bans;
pub mod config_file;
pub mod fileio;
pub mod lists;
pub mod logs;
pub mod permissions;
pub mod time;

use std::io;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};

pub use bans::{BanDetails, BanHandler, BanType};
pub use config_file::YamlConfig;
pub use lists::{Mutes, ReservedSlots, WhiteList};
pub use logs::{LogType, Module, ServerLogs};
pub use permissions::{GroupSharing, PermissionsError, PermissionsHandler, UserGroup};

/// Where each file lives (see the crate docs). The optional dirs are the `ConfigSharing`
/// share directories; `None` keeps the file in the per-port config folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminPaths {
    /// `FileManager.GetAppFolder(serverConfig: true)`: `<app>/config/<port>`.
    pub config: PathBuf,
    /// `<app>/ServerLogs/<port>`.
    pub server_logs: PathBuf,
    /// `ConfigSharing.Paths[0]` (bans), when shared.
    pub bans_dir: Option<PathBuf>,
    /// `ConfigSharing.Paths[1]` (mutes), when shared.
    pub mutes_dir: Option<PathBuf>,
    /// `ConfigSharing.Paths[2]` (whitelist), when shared.
    pub whitelist_dir: Option<PathBuf>,
    /// `ConfigSharing.Paths[3]` (reserved slots), when shared.
    pub reserved_slots_dir: Option<PathBuf>,
}

impl AdminPaths {
    pub fn new(app_folder: &Path, port: u16) -> Self {
        let port = port.to_string();
        Self {
            config: app_folder.join("config").join(&port),
            server_logs: app_folder.join("ServerLogs").join(&port),
            bans_dir: None,
            mutes_dir: None,
            whitelist_dir: None,
            reserved_slots_dir: None,
        }
    }

    /// `FileManager.GetAppFolder(addSeparator: true, serverConfig: true)`: the displayed
    /// config folder always ends with the platform separator. `-configpath` is stored already
    /// stripped by [`Self::set_config_folder`], just like `FileManager.SetConfigFolder`.
    pub fn config_display(&self) -> String {
        let mut text = self.config.to_string_lossy().into_owned();
        while text.ends_with('/') || text.ends_with('\\') {
            text.pop();
        }
        text.push(std::path::MAIN_SEPARATOR);
        text
    }

    /// `FileManager.SetConfigFolder`: `StripPath` removes every trailing separator.
    pub fn set_config_folder(&mut self, path: &Path) {
        let mut text = path.to_string_lossy().into_owned();
        while text.ends_with('/') || text.ends_with('\\') {
            text.pop();
        }
        self.config = PathBuf::from(text);
    }

    pub fn remote_admin_config(&self) -> PathBuf {
        self.config.join("config_remoteadmin.txt")
    }

    pub fn bans(&self, ban_type: BanType) -> PathBuf {
        self.bans_dir
            .as_ref()
            .unwrap_or(&self.config)
            .join(ban_type.file_name())
    }

    pub fn mutes(&self) -> PathBuf {
        self.mutes_dir
            .as_ref()
            .unwrap_or(&self.config)
            .join("mutes.txt")
    }

    pub fn whitelist(&self) -> PathBuf {
        self.whitelist_dir
            .as_ref()
            .unwrap_or(&self.config)
            .join("UserIDWhitelist.txt")
    }

    pub fn reserved_slots(&self) -> PathBuf {
        self.reserved_slots_dir
            .as_ref()
            .unwrap_or(&self.config)
            .join("UserIDReservedSlots.txt")
    }
}

/// Errors loading [`AdminData`].
#[derive(Debug, thiserror::Error)]
pub enum AdminDataError {
    #[error(transparent)]
    Permissions(#[from] PermissionsError),
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

fn io_at(path: &Path) -> impl FnOnce(io::Error) -> AdminDataError + '_ {
    move |source| AdminDataError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Everything the Remote Admin reads and writes on disk.
#[derive(Debug, Clone)]
pub struct AdminData {
    pub permissions: PermissionsHandler,
    pub bans: BanHandler,
    pub whitelist: WhiteList,
    pub reserved_slots: ReservedSlots,
    pub mutes: Mutes,
    pub logs: ServerLogs,
    /// `None` in memory.
    pub paths: Option<AdminPaths>,
}

impl AdminData {
    /// Loads (and creates where the C# does) every file. `enable_whitelist` is the
    /// `enable_whitelist` gameplay config key.
    pub fn load(
        paths: AdminPaths,
        enable_whitelist: bool,
        now: DateTime<Utc>,
    ) -> Result<Self, AdminDataError> {
        Self::load_with_sharing(paths, GroupSharing::default(), enable_whitelist, true, now)
    }

    /// Like [`Self::load`], with the `ConfigSharing` group files and config validation flag.
    pub fn load_with_sharing(
        paths: AdminPaths,
        sharing: GroupSharing,
        enable_whitelist: bool,
        validate: bool,
        now: DateTime<Utc>,
    ) -> Result<Self, AdminDataError> {
        std::fs::create_dir_all(&paths.config).map_err(io_at(&paths.config))?;
        let permissions =
            PermissionsHandler::load_with(paths.remote_admin_config(), sharing, validate)?;
        let user_bans = paths.bans(BanType::UserId);
        let bans = BanHandler::init(&user_bans, paths.bans(BanType::Ip), now)
            .map_err(io_at(&user_bans))?;
        let whitelist_path = paths.whitelist();
        let whitelist =
            WhiteList::load(&whitelist_path, enable_whitelist).map_err(io_at(&whitelist_path))?;
        let reserved_path = paths.reserved_slots();
        let reserved_slots = ReservedSlots::load(&reserved_path).map_err(io_at(&reserved_path))?;
        let mutes_path = paths.mutes();
        fileio::create_file(&mutes_path, b"").map_err(io_at(&mutes_path))?;
        let mutes = Mutes::load(&mutes_path).map_err(io_at(&mutes_path))?;
        Ok(Self {
            permissions,
            bans,
            whitelist,
            reserved_slots,
            mutes,
            logs: ServerLogs::new(&paths.server_logs),
            paths: Some(paths),
        })
    }

    /// Default groups and empty lists, kept in memory (tests, or when the folder cannot be
    /// used).
    pub fn in_memory() -> Self {
        Self {
            permissions: PermissionsHandler::from_text(permissions::DEFAULT_REMOTE_ADMIN_CONFIG),
            bans: BanHandler::in_memory(),
            whitelist: WhiteList::in_memory(false),
            reserved_slots: ReservedSlots::in_memory(),
            mutes: Mutes::in_memory(),
            logs: ServerLogs::in_memory(),
            paths: None,
        }
    }

    /// `ConfigFile.ReloadGameConfigs`: re-reads the groups and the lists. Returns the
    /// errors, one line each; everything that loaded is kept.
    pub fn reload(&mut self, enable_whitelist: bool, now: DateTime<Utc>) -> Vec<String> {
        let mut errors = Vec::new();
        if let Err(e) = self.permissions.reload() {
            errors.push(e.to_string());
        }
        errors.extend(self.reload_lists(enable_whitelist, now));
        errors
    }

    /// `ConfigSharing.Reload` moved the files: re-point the stores and re-read everything.
    pub fn reload_paths(
        &mut self,
        paths: AdminPaths,
        enable_whitelist: bool,
        now: DateTime<Utc>,
    ) -> Vec<String> {
        let mut errors = Vec::new();
        self.bans =
            match BanHandler::init(paths.bans(BanType::UserId), paths.bans(BanType::Ip), now) {
                Ok(bans) => bans,
                Err(e) => {
                    errors.push(format!("Bans: {e}"));
                    std::mem::replace(&mut self.bans, BanHandler::in_memory())
                }
            };
        self.whitelist = match WhiteList::load(paths.whitelist(), enable_whitelist) {
            Ok(list) => list,
            Err(e) => {
                errors.push(format!("Whitelist: {e}"));
                WhiteList::in_memory(enable_whitelist)
            }
        };
        self.reserved_slots = match ReservedSlots::load(paths.reserved_slots()) {
            Ok(list) => list,
            Err(e) => {
                errors.push(format!("Reserved slots: {e}"));
                ReservedSlots::in_memory()
            }
        };
        let mutes_path = paths.mutes();
        self.mutes =
            match fileio::create_file(&mutes_path, b"").and_then(|_| Mutes::load(mutes_path)) {
                Ok(list) => list,
                Err(e) => {
                    errors.push(format!("Mutes: {e}"));
                    Mutes::in_memory()
                }
            };
        self.paths = Some(paths);
        errors
    }

    fn reload_lists(&mut self, enable_whitelist: bool, now: DateTime<Utc>) -> Vec<String> {
        let mut errors = Vec::new();
        if let Err(e) = self.bans.remove_expired_bans(now) {
            errors.push(format!("Bans: {e}"));
        }
        self.whitelist.enabled = enable_whitelist;
        for (name, result) in [
            ("Whitelist", self.whitelist.reload()),
            ("Reserved slots", self.reserved_slots.reload()),
            ("Mutes", self.mutes.reload()),
        ] {
            if let Err(e) = result {
                errors.push(format!("{name}: {e}"));
            }
        }
        errors
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fileio::test_dir::TestDir;

    #[test]
    fn paths_follow_the_app_folder_layout() {
        let p = AdminPaths::new(Path::new("app"), 7777);
        assert_eq!(
            p.remote_admin_config(),
            Path::new("app/config/7777/config_remoteadmin.txt")
        );
        assert_eq!(p.bans(BanType::Ip), Path::new("app/config/7777/IpBans.txt"));
        assert_eq!(p.server_logs, Path::new("app/ServerLogs/7777"));
    }

    #[test]
    fn load_creates_the_files() {
        let dir = TestDir::new("admin_data_load");
        let paths = AdminPaths::new(dir.path(), 7777);
        let data = AdminData::load(paths.clone(), false, Utc::now()).unwrap();
        assert!(paths.remote_admin_config().exists());
        assert!(paths.bans(BanType::UserId).exists());
        assert!(paths.bans(BanType::Ip).exists());
        assert!(data.permissions.group_names().len() > 1);
        let mut data = data;
        assert!(data.reload(true, Utc::now()).is_empty());
    }
}
