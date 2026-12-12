//! Hot reload of the server configuration (`ConfigFile.ReloadGameConfigs` and SLRusted's
//! file watching).
//!
//! The reload is atomic: both files are read, parsed and validated into a [`Candidate`]
//! before anything is applied. A parse or validation error leaves the running configuration
//! untouched. Settings are split into those that apply live and those that need a restart
//! ([`Change::restart_required`]); applying a candidate never regenerates the map or breaks
//! network sessions.
//!
//! Filesystem events are debounced ([`Watcher`]): editors write a file in several steps
//! (truncate, write, rename), so a change is acted on only after the file has been quiet for
//! a moment and its observed identity has stopped changing. Polling compares mtime, size and
//! contents; the reload also compares bytes around the read. A partially written file that fails
//! to parse is retried on the next event; the previous settings stay in force.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use sl_admin::YamlConfig;

use crate::gameplay::{self, GameplaySettings};
use crate::{Config, ConfigError};

/// How long a file must be quiet before a reload runs (`FileSystemWatcher` events arrive in
/// bursts; this collapses them and waits out a half-written file).
pub const DEBOUNCE: Duration = Duration::from_millis(400);

/// The files a reload reads.
#[derive(Clone, Debug)]
pub struct Sources {
    /// `slrusted.toml` (or `--config`).
    pub toml: PathBuf,
    /// `config/<port>/config_gameplay.txt`; `None` when the game file is not used.
    pub gameplay: Option<PathBuf>,
    /// `config/<port>/config_sharing.txt`.
    pub sharing: Option<PathBuf>,
}

impl Sources {
    /// The paths to poll, in the order a reload reads them. Built once at startup so the
    /// per-tick poll does not clone them.
    pub fn paths(&self) -> Vec<PathBuf> {
        let mut paths = vec![self.toml.clone()];
        paths.extend(self.gameplay.iter().cloned());
        paths.extend(self.sharing.iter().cloned());
        paths
    }
}

/// The mtimes of the watched files (missing files count as `None`). The paths are supplied by
/// the caller so it can reuse one allocation across polls.
pub fn mtimes(files: &[PathBuf]) -> Vec<Option<SystemTime>> {
    stamps(files)
        .into_iter()
        .map(|stamp| stamp.modified)
        .collect()
}

/// A file's observed identity, sampled at 10 Hz in the main loop. Comparing contents also
/// detects same-size rewrites that preserve modification time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceStamp {
    pub modified: Option<SystemTime>,
    pub len: Option<u64>,
    pub contents: Option<Vec<u8>>,
}

fn stamp(path: &Path) -> SourceStamp {
    match std::fs::metadata(path) {
        Ok(meta) => SourceStamp {
            modified: meta.modified().ok(),
            len: Some(meta.len()),
            contents: std::fs::read(path).ok(),
        },
        Err(_) => SourceStamp::default(),
    }
}

/// Stamps in the same order as [`Sources::paths`] (missing files use the default stamp).
pub fn stamps(files: &[PathBuf]) -> Vec<SourceStamp> {
    files.iter().map(|p| stamp(p)).collect()
}

/// A fully parsed and validated configuration, ready to apply.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub settings: GameplaySettings,
    pub sharing: crate::sharing::Sharing,
    /// The TOML fields present in the file (they win over the game file).
    pub toml_keys: HashSet<String>,
}

/// The result of a stability-checked reload attempt.
#[derive(Clone, Debug)]
pub enum StableLoad {
    /// A consistent snapshot was read and can be applied. Boxed because `Candidate` is much
    /// larger than the changed-stamp variant.
    Loaded(Box<Candidate>),
    /// A source changed between the poll and the read (or while it was read). The stamps are
    /// the newest observation; the caller should re-note the watcher and retry later.
    Changed(Vec<SourceStamp>),
}

/// What changed between the running configuration and a [`Candidate`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Change {
    /// Settings that apply at once (server name, slots, friendly fire, waves, idle, query...).
    pub live: Vec<&'static str>,
    /// Settings that only take effect after a restart (bind address, port, data dir, online
    /// mode, seed policy...). Changing them mid-round would break sessions or the map.
    pub restart_required: Vec<&'static str>,
}

impl Change {
    pub fn is_empty(&self) -> bool {
        self.live.is_empty() && self.restart_required.is_empty()
    }
}

/// Reads and validates every source. Errors name the file and leave nothing applied.
pub fn load_candidate(
    sources: &Sources,
    app_folder: &Path,
    port: u16,
    config_folder: Option<&Path>,
    validate: bool,
) -> Result<Candidate, ConfigError> {
    let (toml_config, toml_keys) = read_toml(&sources.toml)?;
    load_candidate_with(
        sources,
        &toml_config,
        &toml_keys,
        app_folder,
        port,
        config_folder,
        validate,
    )
}

/// The TOML file and its explicitly set fields. A missing file uses the defaults.
fn read_toml(path: &Path) -> Result<(Config, HashSet<String>), ConfigError> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let sections = Config::keys(&text);
            let config = Config::parse(&text, &path.display().to_string())?;
            Ok((config, sections))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok((Config::default(), HashSet::new()))
        }
        Err(e) => Err(ConfigError::Io(path.display().to_string(), e)),
    }
}

/// Like [`load_candidate`], with an already loaded TOML base (the startup path passes the
/// config with the command line overrides applied).
#[allow(clippy::too_many_arguments)]
pub fn load_candidate_with(
    sources: &Sources,
    toml_config: &Config,
    toml_keys: &HashSet<String>,
    app_folder: &Path,
    port: u16,
    config_folder: Option<&Path>,
    validate: bool,
) -> Result<Candidate, ConfigError> {
    let settings = match &sources.gameplay {
        Some(path) => gameplay::load_overlay(toml_config, path, toml_keys, validate)?,
        None => {
            let mut settings =
                gameplay::overlay(toml_config, &sl_admin::YamlConfig::new(), toml_keys);
            if !toml_keys.contains("lobby.player_list_title") {
                settings.config.lobby.player_list_title = settings.server_name.clone();
            }
            settings
        }
    };
    let sharing = match &sources.sharing {
        Some(path) => {
            let yaml = sl_admin::YamlConfig::load_with(path, validate)
                .map_err(|e| ConfigError::Io(path.display().to_string(), e))?;
            crate::sharing::Sharing::load(&yaml, app_folder, port, config_folder)
                .map_err(|e| ConfigError::Io(path.display().to_string(), e))?
        }
        None => crate::sharing::Sharing::default(),
    };
    Ok(Candidate {
        settings,
        sharing,
        toml_keys: toml_keys.clone(),
    })
}

/// A text snapshot of every watched file. `None` means the file is absent, as in
/// [`read_toml`] and `load_overlay`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SourceTexts {
    toml: Option<String>,
    gameplay: Option<String>,
    sharing: Option<String>,
}

enum ReadText {
    Missing,
    Text(String),
    Changed,
}

/// Reads a file twice with stamps around both reads. Editing tools rewrite files in place as
/// well as by rename; comparing bytes as well as stamps catches both a same-size replacement
/// and a change that happened while the reload was reading the file.
fn read_stable_text(path: &Path, vanilla: bool) -> Result<ReadText, ConfigError> {
    let before = stamp(path);
    let name = path.display().to_string();
    let first = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(if before == SourceStamp::default() {
                ReadText::Missing
            } else {
                ReadText::Changed
            });
        }
        Err(e) => return Err(ConfigError::Io(name, e)),
    };
    let middle = stamp(path);
    let second = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ReadText::Changed),
        Err(e) => return Err(ConfigError::Io(name, e)),
    };
    if before != middle || middle != stamp(path) || first != second {
        return Ok(ReadText::Changed);
    }
    let text = if vanilla {
        sl_admin::fileio::decode(&first)
    } else {
        String::from_utf8(first)
            .map_err(|_| ConfigError::Invalid(name, "file is not UTF-8".into()))?
    };
    Ok(ReadText::Text(text))
}

fn read_snapshots(sources: &Sources) -> Result<Option<SourceTexts>, ConfigError> {
    let toml = match read_stable_text(&sources.toml, false)? {
        ReadText::Missing => None,
        ReadText::Text(text) => Some(text),
        ReadText::Changed => return Ok(None),
    };
    let gameplay = match (
        &sources.gameplay,
        read_stable_text_opt(sources.gameplay.as_deref())?,
    ) {
        (_, ReadText::Text(text)) => Some(text),
        (_, ReadText::Missing) => None,
        (Some(_), ReadText::Changed) => return Ok(None),
        (None, ReadText::Changed) => None,
    };
    let sharing = match (
        &sources.sharing,
        read_stable_text_opt(sources.sharing.as_deref())?,
    ) {
        (_, ReadText::Text(text)) => Some(text),
        (_, ReadText::Missing) => None,
        (Some(_), ReadText::Changed) => return Ok(None),
        (None, ReadText::Changed) => None,
    };
    Ok(Some(SourceTexts {
        toml,
        gameplay,
        sharing,
    }))
}

fn read_stable_text_opt(path: Option<&Path>) -> Result<ReadText, ConfigError> {
    match path {
        Some(path) => read_stable_text(path, true),
        None => Ok(ReadText::Missing),
    }
}

fn load_candidate_from_texts(
    sources: &Sources,
    texts: &SourceTexts,
    app_folder: &Path,
    port: u16,
    config_folder: Option<&Path>,
    _validate: bool,
) -> Result<Candidate, ConfigError> {
    let (toml_config, toml_keys) = match &texts.toml {
        Some(text) => {
            let sections = Config::keys(text);
            let config = Config::parse(text, &sources.toml.display().to_string())?;
            (config, sections)
        }
        None => (Config::default(), HashSet::new()),
    };
    let yaml = match &texts.gameplay {
        Some(text) => YamlConfig::from_text(text),
        None => YamlConfig::new(),
    };
    let mut settings = gameplay::overlay(&toml_config, &yaml, &toml_keys);
    let name = sources
        .gameplay
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| sources.toml.display().to_string());
    settings
        .config
        .validate()
        .map_err(|e| ConfigError::Invalid(name, e))?;
    if sources.gameplay.is_none() && !toml_keys.contains("lobby.player_list_title") {
        settings.config.lobby.player_list_title = settings.server_name.clone();
    }
    let sharing = match &texts.sharing {
        Some(text) => {
            let yaml = YamlConfig::from_text(text);
            crate::sharing::Sharing::load(&yaml, app_folder, port, config_folder)
                .map_err(|e| ConfigError::Io(sources.toml.display().to_string(), e))?
        }
        None => crate::sharing::Sharing::default(),
    };
    Ok(Candidate {
        settings,
        sharing,
        toml_keys,
    })
}

/// Loads a candidate only when none of the watched files changed around the read. A change
/// returns [`StableLoad::Changed`] instead of applying settings read from a half-written file.
/// The paths must be in the same order as the `before` stamps (see [`Sources::paths`]).
/// `validate` is accepted for parity with [`load_candidate`], but this in-memory reload path
/// intentionally does not let validators rewrite files on disk.
pub fn load_candidate_if_stable(
    sources: &Sources,
    app_folder: &Path,
    port: u16,
    config_folder: Option<&Path>,
    _validate: bool,
    before: &[SourceStamp],
) -> Result<StableLoad, ConfigError> {
    load_candidate_if_stable_inner(
        sources,
        app_folder,
        port,
        config_folder,
        _validate,
        before,
        || {},
    )
}

/// `on_snapshot` runs after the stable read and before parsing, so tests can deterministically
/// simulate an edit concurrent with the reload.
fn load_candidate_if_stable_inner(
    sources: &Sources,
    app_folder: &Path,
    port: u16,
    config_folder: Option<&Path>,
    _validate: bool,
    before: &[SourceStamp],
    on_snapshot: impl FnOnce(),
) -> Result<StableLoad, ConfigError> {
    let paths = sources.paths();
    if stamps(&paths) != before {
        return Ok(StableLoad::Changed(stamps(&paths)));
    }
    let Some(snapshots) = read_snapshots(sources)? else {
        return Ok(StableLoad::Changed(stamps(&paths)));
    };
    on_snapshot();
    let candidate = load_candidate_from_texts(
        sources,
        &snapshots,
        app_folder,
        port,
        config_folder,
        _validate,
    )?;
    let after = stamps(&paths);
    if after != before {
        return Ok(StableLoad::Changed(after));
    }
    let Some(again) = read_snapshots(sources)? else {
        return Ok(StableLoad::Changed(after));
    };
    if again != snapshots {
        return Ok(StableLoad::Changed(after));
    }
    Ok(StableLoad::Loaded(Box::new(candidate)))
}

/// Classifies the difference between the running config and a candidate. The comparison is
/// on the effective values, so a rewritten file with the same values is a no-op.
///
/// Restart-required: the listening socket (`bind`, `port`), the data directory, online mode
/// (the authentication pipeline is built once), the seed policy of the current map, and the
/// app folder. Everything else the original applies through `OnConfigReloaded` is live.
pub fn classify(running: &Config, next: &Config) -> Change {
    let mut change = Change::default();
    let mut live = |name: &'static str, changed: bool| {
        if changed {
            change.live.push(name);
        }
    };
    let mut restart = |name: &'static str, changed: bool| {
        if changed {
            change.restart_required.push(name);
        }
    };

    restart("network.bind", running.network.bind != next.network.bind);
    restart("network.port", running.network.port != next.network.port);
    restart(
        "network.online",
        running.network.online != next.network.online,
    );
    restart("world.data", running.world.data != next.world.data);
    restart(
        "central_server",
        running.central_server != next.central_server,
    );
    restart("slforge", running.slforge != next.slforge);
    restart(
        "admin.app_folder",
        running.admin.app_folder != next.admin.app_folder,
    );
    live("network.slots", running.network.slots != next.network.slots);
    live(
        "network.tickrate",
        running.network.tickrate != next.network.tickrate,
    );
    live(
        "lobby.player_list_title",
        running.lobby.player_list_title != next.lobby.player_list_title,
    );
    live(
        "lobby.waiting_time",
        running.lobby.waiting_time != next.lobby.waiting_time,
    );
    // The seed only matters for the next map; the current facility is never regenerated.
    live("world.seed", running.world.seed != next.world.seed);
    live("roles", running.roles != next.roles);
    live("gameplay", running.gameplay != next.gameplay);
    live(
        "authentication",
        running.authentication != next.authentication,
    );
    live("respawning", running.respawning != next.respawning);
    live("idle", running.idle != next.idle);
    live("warhead", running.warhead != next.warhead);
    live("admin", running.admin != next.admin);
    live("inventory", running.inventory != next.inventory);
    change
}

/// Limits how often a caller stats the watched files. The first check is immediate; after
/// that a check runs only once per interval. A long stall does not cause catch-up checks:
/// the next check is simply the first one after the interval elapsed.
#[derive(Debug)]
pub struct PollGate {
    interval: Duration,
    last: Option<Instant>,
}

impl PollGate {
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            last: None,
        }
    }

    /// Start the gate after an initial snapshot has already been scheduled.
    pub fn after_initial_poll(interval: Duration, started_at: Instant) -> Self {
        Self {
            interval,
            last: Some(started_at),
        }
    }

    /// Whether it is time to stat the files again.
    pub fn due(&mut self, now: Instant) -> bool {
        if self
            .last
            .is_some_and(|last| now.duration_since(last) < self.interval)
        {
            return false;
        }
        self.last = Some(now);
        true
    }
}

/// Debounces filesystem events for the watched files. Feed it every event (or poll tick)
/// with [`Watcher::note`]; [`Watcher::due`] says when a reload should run. A file that is
/// still growing (size changed between two checks) postpones the reload, so a half-written
/// file is never loaded.
#[derive(Debug)]
pub struct Watcher {
    quiet_for: Duration,
    last_event: Option<Instant>,
    last_sizes: Vec<(PathBuf, Option<u64>)>,
}

impl Watcher {
    pub fn new(quiet_for: Duration) -> Self {
        Self {
            quiet_for,
            last_event: None,
            last_sizes: Vec::new(),
        }
    }

    /// A file changed (or a poll noticed a new mtime). Resets the debounce timer.
    pub fn note(&mut self, now: Instant) {
        self.last_event = Some(now);
        self.last_sizes.clear();
    }

    /// Whether a reload is due: the quiet period passed and every watched file's size is
    /// stable across two consecutive checks. `files` are the paths to stat.
    pub fn due(&mut self, now: Instant, files: &[PathBuf]) -> bool {
        let Some(last) = self.last_event else {
            return false;
        };
        if now.duration_since(last) < self.quiet_for {
            return false;
        }
        let sizes: Vec<(PathBuf, Option<u64>)> = files
            .iter()
            .map(|p| (p.clone(), std::fs::metadata(p).ok().map(|m| m.len())))
            .collect();
        if sizes != self.last_sizes {
            // First check after the event, or the file is still being written: record the
            // sizes and wait out another quiet period.
            self.last_sizes = sizes;
            self.last_event = Some(now);
            return false;
        }
        self.last_event = None;
        self.last_sizes.clear();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "slrusted-reload-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sources(dir: &Path) -> Sources {
        Sources {
            toml: dir.join("slrusted.toml"),
            gameplay: Some(dir.join("config_gameplay.txt")),
            sharing: None,
        }
    }

    #[test]
    fn reload_uses_the_same_bom_decoding_as_startup() {
        let dir = temp_dir("bom");
        let gameplay = dir.join("config_gameplay.txt");
        let sources = Sources {
            toml: dir.join("missing.toml"),
            gameplay: Some(gameplay.clone()),
            sharing: None,
        };
        let mut contents = vec![0xef, 0xbb, 0xbf];
        contents.extend_from_slice("max_players: 31\r\n".as_bytes());
        std::fs::write(gameplay, contents).unwrap();
        let before = stamps(&sources.paths());
        let StableLoad::Loaded(candidate) =
            load_candidate_if_stable(&sources, &dir, 7777, None, false, &before).unwrap()
        else {
            panic!("files were stable");
        };
        assert_eq!(candidate.settings.config.network.slots, 31);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn candidate_parses_both_files_and_validates() {
        let dir = temp_dir("candidate");
        let s = sources(&dir);
        std::fs::write(&s.toml, "[network]\nslots = 30\n").unwrap();
        std::fs::write(
            s.gameplay.as_ref().unwrap(),
            "server_name: Test\nfriendly_fire: true\nmax_players: 99\n",
        )
        .unwrap();
        let candidate = load_candidate(&s, &dir, 7777, None, true).unwrap();
        // The TOML [network] section wins over max_players.
        assert_eq!(candidate.settings.config.network.slots, 30);
        assert!(candidate.settings.config.gameplay.friendly_fire);
        assert_eq!(candidate.settings.server_name, "Test");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn first_start_and_legacy_template_allow_gameplay_reload() {
        let dir = temp_dir("generated-template");
        let sources = sources(&dir);
        let (_, created) = Config::load_or_create(&sources.toml).unwrap();
        assert!(created);
        let game = sources.gameplay.as_ref().unwrap();
        std::fs::write(game, "server_name: First\r\nmax_players: 31\r\nfriendly_fire: true\r\nserver_tickrate: 40\r\nlobby_waiting_time: 17\r\nauto_round_restart_time: 12\r\nmap_seed: 1234\r\n").unwrap();
        let first = load_candidate(&sources, &dir, 7777, None, true).unwrap();
        assert_eq!(first.settings.server_name, "First");
        assert_eq!(first.settings.config.lobby.player_list_title, "First");
        assert_eq!(first.settings.config.network.slots, 31);
        assert_eq!(first.settings.config.network.tickrate, 40);
        assert!(first.settings.config.gameplay.friendly_fire);
        assert_eq!(first.settings.config.lobby.waiting_time, 17);
        assert_eq!(first.settings.config.gameplay.auto_round_restart_time, 12);
        assert_eq!(first.settings.config.world.seed, 1234);

        // A previous release's untouched generated file must behave the same way.
        std::fs::write(&sources.toml, crate::TEMPLATE).unwrap();
        std::fs::write(game, "max_players: 22\nfriendly_fire: false\n").unwrap();
        let second = load_candidate(&sources, &dir, 7777, None, true).unwrap();
        assert_eq!(second.settings.config.network.slots, 22);
        assert!(!second.settings.config.gameplay.friendly_fire);
        assert!(
            classify(&first.settings.config, &second.settings.config)
                .live
                .contains(&"network.slots")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_update_is_rejected_and_running_config_survives() {
        let dir = temp_dir("invalid");
        let s = sources(&dir);
        std::fs::write(&s.toml, "[network]\nslots = 20\n").unwrap();
        std::fs::write(s.gameplay.as_ref().unwrap(), "friendly_fire: true\n").unwrap();
        let good = load_candidate(&s, &dir, 7777, None, true).unwrap();
        // A half-written TOML (truncated mid-value) fails to parse.
        std::fs::write(&s.toml, "[network]\nslots = ").unwrap();
        assert!(load_candidate(&s, &dir, 7777, None, true).is_err());
        // The previously loaded candidate is untouched.
        assert_eq!(good.settings.config.network.slots, 20);
        assert!(good.settings.config.gameplay.friendly_fire);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_gameplay_value_falls_back_not_fails() {
        let dir = temp_dir("badvalue");
        let s = sources(&dir);
        std::fs::write(&s.toml, "").unwrap();
        // YamlConfig semantics: a bad typed value falls back to the default and is reported.
        std::fs::write(
            s.gameplay.as_ref().unwrap(),
            "max_players: banana\nfriendly_fire: true\n",
        )
        .unwrap();
        let candidate = load_candidate(&s, &dir, 7777, None, true).unwrap();
        assert_eq!(candidate.settings.config.network.slots, 20);
        assert!(
            candidate
                .settings
                .invalid
                .contains(&"max_players".to_owned())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn classify_splits_live_and_restart_settings() {
        let running = Config::default();
        let mut next = running.clone();
        next.lobby.player_list_title = "New".into();
        next.gameplay.friendly_fire = true;
        next.network.port = 7778;
        next.network.online = false;
        let change = classify(&running, &next);
        assert!(change.live.contains(&"lobby.player_list_title"));
        assert!(change.live.contains(&"gameplay"));
        assert!(change.restart_required.contains(&"network.port"));
        assert!(change.restart_required.contains(&"network.online"));
        assert!(!change.live.contains(&"network.port"));
        // No change at all.
        assert!(classify(&running, &running).is_empty());
    }

    #[test]
    fn sources_paths_keep_reload_order_and_skip_absent_files() {
        let dir = temp_dir("paths");
        let s = sources(&dir);
        assert_eq!(s.paths(), vec![s.toml.clone(), s.gameplay.clone().unwrap()]);
        let with_sharing = Sources {
            sharing: Some(dir.join("config_sharing.txt")),
            ..s
        };
        assert_eq!(
            with_sharing.paths(),
            vec![
                with_sharing.toml.clone(),
                with_sharing.gameplay.clone().unwrap(),
                with_sharing.sharing.clone().unwrap()
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn polling_detects_same_size_rewrite_with_unchanged_mtime() {
        let dir = temp_dir("same_stamp_content");
        let path = dir.join("config.toml");
        std::fs::write(&path, b"value = 1\n").unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let before = stamps(std::slice::from_ref(&path));
        std::fs::write(&path, b"value = 2\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(modified))
            .unwrap();
        let after = stamps(std::slice::from_ref(&path));
        assert_eq!(before[0].modified, after[0].modified);
        assert_eq!(before[0].len, after[0].len);
        assert_ne!(before, after, "content changes must trigger a reload");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn poll_gate_checks_immediately_then_at_most_once_per_interval() {
        let mut gate = PollGate::new(Duration::from_millis(100));
        let start = Instant::now();
        assert!(gate.due(start));
        assert!(!gate.due(start + Duration::from_millis(99)));
        assert!(gate.due(start + Duration::from_millis(100)));
        assert!(!gate.due(start + Duration::from_millis(199)));
        // A long stall must not create a burst of catch-up polls.
        assert!(gate.due(start + Duration::from_secs(10)));
        assert!(!gate.due(start + Duration::from_secs(10) + Duration::from_millis(1)));
    }

    #[test]
    fn poll_gate_counts_the_initial_snapshot_as_a_poll() {
        let start = Instant::now();
        let mut gate = PollGate::after_initial_poll(Duration::from_millis(100), start);
        assert!(!gate.due(start));
        assert!(!gate.due(start + Duration::from_millis(99)));
        assert!(gate.due(start + Duration::from_millis(100)));
    }

    #[test]
    fn watcher_debounces_and_waits_for_stable_size() {
        let dir = temp_dir("watch");
        let file = dir.join("config_gameplay.txt");
        std::fs::write(&file, "a: 1\n").unwrap();
        let mut watcher = Watcher::new(Duration::from_millis(50));
        let start = Instant::now();
        watcher.note(start);
        // Too early.
        assert!(!watcher.due(
            start + Duration::from_millis(10),
            std::slice::from_ref(&file)
        ));
        // Quiet period passed: first check records sizes, does not fire yet.
        assert!(!watcher.due(
            start + Duration::from_millis(60),
            std::slice::from_ref(&file)
        ));
        // The file is still being written: size changed, postpone.
        std::fs::write(&file, "a: 1\nb: 2\n").unwrap();
        assert!(!watcher.due(
            start + Duration::from_millis(120),
            std::slice::from_ref(&file)
        ));
        // Stable across two checks a quiet period apart: fire.
        assert!(watcher.due(
            start + Duration::from_millis(180),
            std::slice::from_ref(&file)
        ));
        // Fired once; no event pending.
        assert!(!watcher.due(
            start + Duration::from_millis(400),
            std::slice::from_ref(&file)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_toml_is_defaults_not_error() {
        let dir = temp_dir("missing");
        let s = sources(&dir);
        let candidate = load_candidate(&s, &dir, 7777, None, true).unwrap();
        // No TOML and no game file: the game's getter defaults apply (the player list title
        // falls back to server_name, unlike SLRusted's own default).
        let mut expected = Config::default();
        expected.lobby.player_list_title = "My Server Name".into();
        assert_eq!(candidate.settings.config, expected);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stable_load_reads_a_consistent_snapshot() {
        let dir = temp_dir("stable-load");
        let s = sources(&dir);
        std::fs::write(&s.toml, "[network]\nslots = 20\n").unwrap();
        let paths = s.paths();
        let before = stamps(&paths);
        match load_candidate_if_stable(&s, &dir, 7777, None, true, &before).unwrap() {
            StableLoad::Loaded(candidate) => {
                assert_eq!(candidate.settings.config.network.slots, 20)
            }
            StableLoad::Changed(_) => panic!("unchanged files must load"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_size_replacement_is_not_treated_as_stable() {
        use std::fs::{FileTimes, OpenOptions};
        use std::time::SystemTime;

        let dir = temp_dir("same-size");
        let s = sources(&dir);
        let path = s.toml.clone();
        std::fs::write(&path, "[network]\nslots = 20\n").unwrap();
        let paths = s.paths();
        let before = stamps(&paths);
        // A rename with the same length still changes the mtime; force a known new one so the
        // assertion does not depend on the host's timestamp granularity.
        std::fs::write(&path, "[network]\nslots = 21\n").unwrap();
        let modified =
            before[0].modified.unwrap_or(SystemTime::UNIX_EPOCH) + Duration::from_secs(2);
        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(modified))
            .unwrap();
        let after = stamps(&paths);
        assert_eq!(before[0].len, after[0].len, "same size");
        assert_ne!(before, after, "the stamp includes the new mtime");
        match load_candidate_if_stable(&s, &dir, 7777, None, true, &before).unwrap() {
            StableLoad::Changed(observed) => assert_eq!(observed, after),
            StableLoad::Loaded(_) => panic!("a replaced file must not be applied"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn content_change_during_read_is_detected_even_without_a_stamp_change() {
        let dir = temp_dir("changed-during-read");
        let s = sources(&dir);
        std::fs::write(&s.toml, "[network]\nslots = 20\n").unwrap();
        let paths = s.paths();
        let before = stamps(&paths);
        let path = s.toml.clone();
        let result = load_candidate_if_stable_inner(&s, &dir, 7777, None, true, &before, || {
            std::fs::write(path, "[network]\nslots = 21\n").unwrap()
        })
        .unwrap();
        assert!(matches!(result, StableLoad::Changed(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
