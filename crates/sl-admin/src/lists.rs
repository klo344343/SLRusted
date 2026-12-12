//! User id lists: `WhiteList` (`UserIDWhitelist.txt`), `ReservedSlot`
//! (`UserIDReservedSlots.txt`) and `VoiceChatMutes` (`mutes.txt`).

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use crate::fileio::LineStore;

/// Written into a missing whitelist or reserved slot file (the C# writes its own one-line
/// comment; this is SLRusted's wording).
pub const USER_ID_LIST_HEADER: &str = "# One user id per line, for example 76561198000000000@steam or 100000000000000000@discord. Lines starting with # are ignored.";

/// `VcMuteFlags` (flags, `byte`), values from `schema.json` `enums`.
pub mod vc_mute_flags {
    pub const NONE: u8 = 0;
    pub const LOCAL_REGULAR: u8 = 1;
    pub const LOCAL_INTERCOM: u8 = 2;
    pub const GLOBAL_REGULAR: u8 = 4;
    pub const GLOBAL_INTERCOM: u8 = 8;
}

/// The id-list reading shared by `WhiteList.Reload` and `ReservedSlot.Reload`: non-blank lines
/// that do not start with `#` (after leading whitespace) and contain `@`, trimmed.
fn parse_user_ids(lines: &[String]) -> HashSet<String> {
    lines
        .iter()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#') && l.contains('@'))
        .map(|l| l.trim().to_owned())
        .collect()
}

/// A user id file (whitelist or reserved slots): one id per line, comments kept on edits.
#[derive(Debug, Clone)]
struct UserIdFile {
    store: LineStore,
    users: HashSet<String>,
}

impl UserIdFile {
    /// Reads the file, creating it with [`USER_ID_LIST_HEADER`] when missing (then empty).
    fn load(store: LineStore) -> io::Result<Self> {
        let mut file = Self {
            store,
            users: HashSet::new(),
        };
        file.reload()?;
        Ok(file)
    }

    fn reload(&mut self) -> io::Result<()> {
        self.users.clear();
        if let Some(path) = self.store.path() {
            crate::fileio::create_file(path, USER_ID_LIST_HEADER.as_bytes())?;
        }
        self.users = parse_user_ids(&self.store.read()?);
        Ok(())
    }

    /// Appends `user_id` on its own line. `Ok(false)` if it is already listed or not an id.
    fn add(&mut self, user_id: &str) -> io::Result<bool> {
        let id = user_id.trim();
        if !id.contains('@') || id.contains(['\r', '\n']) || self.users.contains(id) {
            return Ok(false);
        }
        let mut lines = self.store.read()?;
        lines.push(id.to_owned());
        self.store.write(&lines)?;
        self.users.insert(id.to_owned());
        Ok(true)
    }

    /// Removes every line holding `user_id`. `Ok(false)` if it was not listed.
    fn remove(&mut self, user_id: &str) -> io::Result<bool> {
        let id = user_id.trim();
        if !self.users.remove(id) {
            return Ok(false);
        }
        let lines = self.store.read()?;
        self.store.write(
            lines
                .iter()
                .filter(|l| l.trim_start().starts_with('#') || l.trim() != id),
        )?;
        Ok(true)
    }
}

/// `WhiteList`: who may join while the whitelist is enabled.
#[derive(Debug, Clone)]
pub struct WhiteList {
    /// `WhitelistEnabled` (`enable_whitelist` in the gameplay config).
    pub enabled: bool,
    file: UserIdFile,
}

impl WhiteList {
    /// `WhiteList.Reload`: reads `UserIDWhitelist.txt`, creating it when missing.
    pub fn load(path: impl Into<PathBuf>, enabled: bool) -> io::Result<Self> {
        Ok(Self {
            enabled,
            file: UserIdFile::load(LineStore::File(path.into()))?,
        })
    }

    /// An empty whitelist kept in memory (for tests).
    pub fn in_memory(enabled: bool) -> Self {
        Self {
            enabled,
            file: UserIdFile {
                store: LineStore::Memory(String::new()),
                users: HashSet::new(),
            },
        }
    }

    /// `WhiteList.Reload` (keeps [`Self::enabled`]).
    pub fn reload(&mut self) -> io::Result<()> {
        self.file.reload()
    }

    pub fn path(&self) -> Option<&Path> {
        self.file.store.path()
    }

    /// `WhiteList.IsOnWhitelist`: listed, by exact id.
    pub fn is_on_whitelist(&self, user_id: &str) -> bool {
        self.file.users.contains(user_id)
    }

    /// `WhiteList.IsWhitelisted`: allowed to join (everyone while the whitelist is disabled).
    pub fn is_whitelisted(&self, user_id: &str) -> bool {
        !self.enabled || self.is_on_whitelist(user_id)
    }

    pub fn users(&self) -> impl Iterator<Item = &str> {
        self.file.users.iter().map(String::as_str)
    }

    /// Adds an id to the file (the game has no command for this; admins edit the file).
    pub fn add(&mut self, user_id: &str) -> io::Result<bool> {
        self.file.add(user_id)
    }

    /// Removes an id from the file, keeping comments.
    pub fn remove(&mut self, user_id: &str) -> io::Result<bool> {
        self.file.remove(user_id)
    }
}

/// `ReservedSlot`: users who may join a full server.
#[derive(Debug, Clone)]
pub struct ReservedSlots {
    file: UserIdFile,
}

impl ReservedSlots {
    /// `ReservedSlot.Reload`: reads `UserIDReservedSlots.txt`, creating it when missing.
    pub fn load(path: impl Into<PathBuf>) -> io::Result<Self> {
        Ok(Self {
            file: UserIdFile::load(LineStore::File(path.into()))?,
        })
    }

    /// An empty list kept in memory (for tests).
    pub fn in_memory() -> Self {
        Self {
            file: UserIdFile {
                store: LineStore::Memory(String::new()),
                users: HashSet::new(),
            },
        }
    }

    pub fn reload(&mut self) -> io::Result<()> {
        self.file.reload()
    }

    pub fn path(&self) -> Option<&Path> {
        self.file.store.path()
    }

    /// Listed, by trimmed id.
    pub fn is_listed(&self, user_id: &str) -> bool {
        self.file.users.contains(user_id.trim())
    }

    /// `ReservedSlot.HasReservedSlot`: listed, or the server runs in offline mode
    /// (`PlayerAuthenticationManager.OnlineMode` false), where everyone counts as reserved.
    pub fn has_reserved_slot(&self, user_id: &str, online_mode: bool) -> bool {
        self.is_listed(user_id) || !online_mode
    }

    pub fn users(&self) -> impl Iterator<Item = &str> {
        self.file.users.iter().map(String::as_str)
    }

    pub fn add(&mut self, user_id: &str) -> io::Result<bool> {
        self.file.add(user_id)
    }

    pub fn remove(&mut self, user_id: &str) -> io::Result<bool> {
        self.file.remove(user_id)
    }
}

/// `VoiceChatMutes.IntercomPrefix`: intercom mutes are stored as `ICOM-<user id>`.
pub const INTERCOM_PREFIX: &str = "ICOM-";

/// `VoiceChatMutes.TryValidateId`: the trimmed id (with the intercom prefix), `None` for an
/// empty one. A whitespace-only id is accepted and becomes empty, as in C#.
fn validate_mute_id(raw: &str, intercom: bool) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    let id = raw.trim();
    Some(if intercom {
        format!("{INTERCOM_PREFIX}{id}")
    } else {
        id.to_owned()
    })
}

/// `VoiceChatMutes.GetLocalFlag`.
pub fn local_mute_flag(intercom: bool) -> u8 {
    if intercom {
        vc_mute_flags::LOCAL_INTERCOM
    } else {
        vc_mute_flags::LOCAL_REGULAR
    }
}

/// `VoiceChatMutes.IsMuted` on a player's flags: with `check_intercom` any flag counts,
/// otherwise only the regular (local or global) voice chat mutes.
pub fn is_muted(flags: u8, check_intercom: bool) -> bool {
    if check_intercom {
        flags != vc_mute_flags::NONE
    } else {
        flags & (vc_mute_flags::LOCAL_REGULAR | vc_mute_flags::GLOBAL_REGULAR) != 0
    }
}

/// `VoiceChatMutes`: persistent local mutes (`mutes.txt`). The per-player flags themselves
/// belong to the player state; this type stores the file and computes them.
#[derive(Debug, Clone)]
pub struct Mutes {
    store: LineStore,
    /// `Mutes`, in insertion order (the C# `HashSet` writes in its own order).
    entries: Vec<String>,
}

impl Mutes {
    /// `VoiceChatMutes.LoadMutes`: reads every non-empty line. A missing file is not an error
    /// and is not created (the first mute creates it).
    pub fn load(path: impl Into<PathBuf>) -> io::Result<Self> {
        let mut mutes = Self {
            store: LineStore::File(path.into()),
            entries: Vec::new(),
        };
        mutes.reload()?;
        Ok(mutes)
    }

    /// No mutes, kept in memory (for tests).
    pub fn in_memory() -> Self {
        Self {
            store: LineStore::Memory(String::new()),
            entries: Vec::new(),
        }
    }

    /// `LoadMutes` on config reload. Like C#, entries are only added: ids removed from the file
    /// by hand stay muted until restart. Comments are not special (`#` lines are ids too).
    pub fn reload(&mut self) -> io::Result<()> {
        if !self.store.exists() {
            return Ok(());
        }
        for line in self.store.read()? {
            if let Some(id) = validate_mute_id(&line, false)
                && !self.entries.contains(&id)
            {
                self.entries.push(id);
            }
        }
        Ok(())
    }

    pub fn path(&self) -> Option<&Path> {
        self.store.path()
    }

    /// Every stored entry (intercom ones carry [`INTERCOM_PREFIX`]).
    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    /// `VoiceChatMutes.QueryLocalMute`.
    pub fn query_local_mute(&self, user_id: &str, intercom: bool) -> bool {
        validate_mute_id(user_id, intercom).is_some_and(|id| self.entries.contains(&id))
    }

    /// `VoiceChatMutes.IssueLocalMute` storage: appends `\r\n<id>` to the file. Returns
    /// whether the mute is new; the caller then adds [`local_mute_flag`] to an online player.
    pub fn issue_local_mute(&mut self, user_id: &str, intercom: bool) -> io::Result<bool> {
        let Some(id) = validate_mute_id(user_id, intercom) else {
            return Ok(false);
        };
        if self.entries.contains(&id) || id.contains(['\r', '\n']) {
            return Ok(false);
        }
        self.store.append(&format!("\r\n{id}"))?;
        self.entries.push(id);
        Ok(true)
    }

    /// `VoiceChatMutes.RevokeLocalMute` storage: rewrites the file without the id. Returns
    /// whether it was muted; the caller then clears [`local_mute_flag`] on an online player.
    pub fn revoke_local_mute(&mut self, user_id: &str, intercom: bool) -> io::Result<bool> {
        let Some(id) = validate_mute_id(user_id, intercom) else {
            return Ok(false);
        };
        let Some(index) = self.entries.iter().position(|e| *e == id) else {
            return Ok(false);
        };
        self.entries.remove(index);
        self.store.write(&self.entries)?;
        Ok(true)
    }

    /// The flags `PlayerAuthenticationManager` gives a player once authenticated: local mutes
    /// from this file, global mutes from the auth token's `GlobalBan` (`M1` voice chat, `M2`
    /// intercom, honoured when `global_mutes_voicechat`/`global_mutes_intercom` are on, both
    /// default true, or on a verified server). A local intercom mute takes the place of the
    /// global one. Players with `BypassBans` get no flags.
    pub fn flags_on_auth(
        &self,
        user_id: &str,
        global_ban: &str,
        global_mutes_voicechat: bool,
        global_mutes_intercom: bool,
        verified: bool,
        bypass_bans: bool,
    ) -> u8 {
        if bypass_bans {
            return vc_mute_flags::NONE;
        }
        let mut flags = vc_mute_flags::NONE;
        if self.query_local_mute(user_id, false) {
            flags |= vc_mute_flags::LOCAL_REGULAR;
        }
        if (global_mutes_voicechat || verified) && global_ban == "M1" {
            flags |= vc_mute_flags::GLOBAL_REGULAR;
        }
        if self.query_local_mute(user_id, true) {
            flags |= vc_mute_flags::LOCAL_INTERCOM;
        } else if (global_mutes_intercom || verified) && global_ban == "M2" {
            flags |= vc_mute_flags::GLOBAL_INTERCOM;
        }
        flags
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fileio;
    use crate::fileio::test_dir::TestDir;

    #[test]
    fn whitelist_reads_and_edits() {
        let dir = TestDir::new("whitelist");
        let path = dir.join("UserIDWhitelist.txt");
        let mut list = WhiteList::load(&path, true).unwrap();
        assert_eq!(fileio::read_text(&path).unwrap(), USER_ID_LIST_HEADER);
        assert!(!list.is_whitelisted("1@steam"));

        fileio::write_string(&path, "# c\n  1@steam  \n   # 2@steam\nnoat\n\n3@discord\n").unwrap();
        list.reload().unwrap();
        assert!(list.is_on_whitelist("1@steam"));
        assert!(!list.is_on_whitelist("2@steam"));
        assert!(!list.is_on_whitelist("noat"));
        assert!(list.is_whitelisted("3@discord"));
        assert!(!list.is_whitelisted(" 3@discord"));
        list.enabled = false;
        assert!(list.is_whitelisted("anyone@steam"));

        assert!(list.add("4@steam").unwrap());
        assert!(!list.add("4@steam").unwrap());
        assert!(!list.add("bad").unwrap());
        assert!(list.remove("1@steam").unwrap());
        assert!(!list.remove("1@steam").unwrap());
        let reread = WhiteList::load(&path, true).unwrap();
        let mut users: Vec<&str> = reread.users().collect();
        users.sort_unstable();
        assert_eq!(users, ["3@discord", "4@steam"]);
        assert!(fileio::read_text(&path).unwrap().starts_with("# c"));
    }

    #[test]
    fn reserved_slots() {
        let dir = TestDir::new("reserved");
        let path = dir.join("UserIDReservedSlots.txt");
        fileio::write_string(&path, "1@steam\n").unwrap();
        let slots = ReservedSlots::load(&path).unwrap();
        assert!(slots.has_reserved_slot(" 1@steam ", true));
        assert!(!slots.has_reserved_slot("2@steam", true));
        assert!(slots.has_reserved_slot("2@steam", false));
        let mut memory = ReservedSlots::in_memory();
        assert!(memory.add("5@steam").unwrap());
        assert!(memory.is_listed("5@steam"));
    }

    #[test]
    fn mutes_file_format() {
        let dir = TestDir::new("mutes");
        let path = dir.join("mutes.txt");
        let mut mutes = Mutes::load(&path).unwrap();
        assert!(!path.exists());
        assert!(mutes.issue_local_mute("1@steam", false).unwrap());
        assert!(mutes.issue_local_mute(" 1@steam ", true).unwrap());
        assert!(!mutes.issue_local_mute("1@steam", false).unwrap());
        assert!(!mutes.issue_local_mute("", false).unwrap());
        assert_eq!(
            fileio::read_text(&path).unwrap(),
            "\r\n1@steam\r\nICOM-1@steam"
        );
        assert!(mutes.query_local_mute("1@steam", true));

        let reread = Mutes::load(&path).unwrap();
        assert_eq!(reread.entries(), ["1@steam", "ICOM-1@steam"]);

        assert!(mutes.revoke_local_mute("1@steam", false).unwrap());
        assert!(!mutes.revoke_local_mute("1@steam", false).unwrap());
        assert_eq!(fileio::read_lines(&path).unwrap(), ["ICOM-1@steam"]);
        assert!(!mutes.query_local_mute("1@steam", false));

        // Reload only adds.
        fileio::write_string(&path, "2@steam\n").unwrap();
        mutes.reload().unwrap();
        assert!(mutes.query_local_mute("1@steam", true));
        assert!(mutes.query_local_mute("2@steam", false));
    }

    #[test]
    fn mute_flags() {
        let mut mutes = Mutes::in_memory();
        mutes.issue_local_mute("1@steam", false).unwrap();
        mutes.issue_local_mute("2@steam", true).unwrap();
        use vc_mute_flags::*;
        assert_eq!(
            mutes.flags_on_auth("1@steam", "", true, true, false, false),
            LOCAL_REGULAR
        );
        assert_eq!(
            mutes.flags_on_auth("1@steam", "M1", true, true, false, false),
            LOCAL_REGULAR | GLOBAL_REGULAR
        );
        assert_eq!(
            mutes.flags_on_auth("3@steam", "M1", false, true, false, false),
            NONE
        );
        assert_eq!(
            mutes.flags_on_auth("3@steam", "M1", false, true, true, false),
            GLOBAL_REGULAR
        );
        assert_eq!(
            mutes.flags_on_auth("3@steam", "M2", true, true, false, false),
            GLOBAL_INTERCOM
        );
        assert_eq!(
            mutes.flags_on_auth("2@steam", "M2", true, true, false, false),
            LOCAL_INTERCOM
        );
        assert_eq!(
            mutes.flags_on_auth("1@steam", "M1", true, true, false, true),
            NONE
        );
        assert!(is_muted(LOCAL_REGULAR, false));
        assert!(is_muted(GLOBAL_REGULAR, false));
        assert!(!is_muted(LOCAL_INTERCOM, false));
        assert!(is_muted(LOCAL_INTERCOM, true));
        assert!(!is_muted(NONE, true));
        assert_eq!(local_mute_flag(true), LOCAL_INTERCOM);
    }
}
