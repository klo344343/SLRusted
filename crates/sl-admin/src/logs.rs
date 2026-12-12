//! `ServerLogs`: the per-round admin log files, `ServerLogs/<port>/Round <start>.txt`.
//!
//! Each entry is one line:
//!
//! ```text
//! 2026-11-14 12:00:00.123 +03:00 | Remote Admin        | Administrative | text
//! ```
//!
//! the local time (`TimeBehaviour.Rfc3339Time`), the type and module names padded with spaces
//! to the longest name of their table, and the text. The C# queues entries and a background
//! thread appends them to the file every 100 ms when something non-initial was logged; here
//! [`ServerLogs::flush`] does that write and the caller decides the cadence.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chrono::{DateTime, FixedOffset, Local, Utc};

use crate::config_file::GAME_VERSION;
use crate::fileio::{self, NEWLINE};
use crate::time;

/// `ServerLogs.Modules` (`byte`), values from `schema.json` `enums`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Module {
    Warhead = 0,
    Networking = 1,
    ClassChange = 2,
    Permissions = 3,
    Administrative = 4,
    GameLogic = 5,
    DataAccess = 6,
    Detector = 7,
    Throwable = 8,
    Door = 9,
    Elevator = 10,
}

/// `ServerLogs.Modulestxt`, indexed by [`Module`].
const MODULE_NAMES: [&str; 11] = [
    "Warhead",
    "Networking",
    "Class change",
    "Permissions",
    "Administrative",
    "Game logic",
    "Data access",
    "FF Detector",
    "Throwable",
    "Door",
    "Elevator",
];

impl Module {
    /// The text written to the log.
    pub fn name(self) -> &'static str {
        MODULE_NAMES[self as usize]
    }
}

/// `ServerLogs.ServerLogType` (`byte`), values from `schema.json` `enums`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum LogType {
    ConnectionUpdate = 0,
    RemoteAdminActivityGameChanging = 1,
    RemoteAdminActivityMisc = 2,
    KillLog = 3,
    GameEvent = 4,
    InternalMessage = 5,
    AuthRateLimit = 6,
    Teamkill = 7,
    Suicide = 8,
    AdminChat = 9,
    Query = 10,
}

/// `ServerLogs.Txt`, indexed by [`LogType`].
const LOG_TYPE_NAMES: [&str; 11] = [
    "Connection update",
    "Remote Admin",
    "Remote Admin - Misc",
    "Kill",
    "Game Event",
    "Internal",
    "Auth Rate Limit",
    "Teamkill",
    "Suicide",
    "AdminChat",
    "Query",
];

impl LogType {
    /// The text written to the log.
    pub fn name(self) -> &'static str {
        LOG_TYPE_NAMES[self as usize]
    }
}

/// Longest name in a table (`_maxlen`/`_modulemaxlen`), in UTF-16 units like `string.Length`.
fn max_len(names: &[&str]) -> usize {
    names
        .iter()
        .map(|n| n.encode_utf16().count())
        .max()
        .unwrap_or(0)
}

/// `ServerLogs.ToMax`: pads with spaces to `max` UTF-16 units.
fn to_max(text: &str, max: usize) -> String {
    let len = text.encode_utf16().count();
    format!("{text}{}", " ".repeat(max.saturating_sub(len)))
}

/// `ServerLogs.ServerLog`: one queued entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerLog {
    pub content: String,
    pub kind: LogType,
    pub module: Module,
    /// `Rfc3339Time` of when it was logged.
    pub time: String,
}

impl ServerLog {
    /// The line written to the file and shown on live log outputs.
    pub fn line(&self) -> String {
        format!(
            "{} | {} | {} | {}",
            self.time,
            to_max(self.kind.name(), max_len(&LOG_TYPE_NAMES)),
            to_max(self.module.name(), max_len(&MODULE_NAMES)),
            self.content
        )
    }
}

/// What `AppendLog` writes when a log file starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogStartInfo {
    /// `GameCore.Version.VersionString`.
    pub version: String,
    /// `GameCore.Version.BuildType` member name.
    pub build_type: String,
    /// The build timestamp compiled into `ServerLogs.AppendLog`.
    pub build_timestamp: String,
    /// `PlatformInfo.IsHeadless`.
    pub headless: bool,
}

impl Default for LogStartInfo {
    /// The values of the official 14.2.9 dedicated server (`VersionType.Release`, headless).
    fn default() -> Self {
        Self {
            version: GAME_VERSION.to_owned(),
            build_type: "Release".to_owned(),
            build_timestamp: "2026-11-04 22:12:14Z".to_owned(),
            headless: true,
        }
    }
}

/// `ServerLogs`.
#[derive(Debug, Clone)]
pub struct ServerLogs {
    /// `ServerLogs/<port>`; `None` keeps everything in memory.
    dir: Option<PathBuf>,
    /// `Round <start>.txt` of the current log, once [`Self::start_logging`] ran.
    file_name: Option<String>,
    queue: Vec<ServerLog>,
    /// `LoggingState.Write`: something other than the start messages was logged.
    pending_write: bool,
    /// Entries dropped because the queue stayed full (a failing disk must not grow memory
    /// without bound). Reported once per overflow streak.
    dropped: usize,
}

/// The most entries kept queued while the writer cannot flush (a full disk, a removed
/// directory). At ~200 bytes per line this caps the queue around a few megabytes.
const MAX_QUEUED: usize = 10_000;

impl ServerLogs {
    /// Logs written under `dir` (`ServerLogs/<port>`, see `AdminPaths::server_logs_dir`).
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: Some(dir.into()),
            file_name: None,
            queue: Vec::new(),
            pending_write: false,
            dropped: 0,
        }
    }

    /// Logs that are formatted but never written (for tests).
    pub fn in_memory() -> Self {
        Self {
            dir: None,
            file_name: None,
            queue: Vec::new(),
            pending_write: false,
            dropped: 0,
        }
    }

    /// The file of the current log.
    pub fn current_file(&self) -> Option<PathBuf> {
        Some(self.dir.as_ref()?.join(self.file_name.as_ref()?))
    }

    /// `ServerLogs.StartLogging` (called on every round start): opens a new file named after
    /// `now` (`Round yyyy-MM-dd HH.mm.ss.txt`, local time) and queues the start messages.
    ///
    /// Difference from C#: entries queued but not yet written go to the previous file first
    /// (the C# thread clears its queue on restart, losing up to 100 ms of entries).
    pub fn start_logging(
        &mut self,
        now: DateTime<FixedOffset>,
        info: &LogStartInfo,
    ) -> io::Result<Vec<String>> {
        let flushed = if self.file_name.is_some() {
            self.flush()?
        } else {
            Vec::new()
        };
        self.queue.clear();
        self.pending_write = false;
        self.file_name = Some(format!(
            "Round {}.txt",
            time::format_time("yyyy-MM-dd HH.mm.ss", &now)
        ));
        for text in [
            "Started logging.".to_owned(),
            format!("Game version: {}.", info.version),
            format!("Build type: {}.", info.build_type),
            format!("Build timestamp: {}.", info.build_timestamp),
            format!(
                "Headless: {}.",
                if info.headless { "True" } else { "False" }
            ),
        ] {
            self.enqueue(Module::GameLogic, text, LogType::InternalMessage, &now);
        }
        Ok(flushed)
    }

    fn enqueue(
        &mut self,
        module: Module,
        content: String,
        kind: LogType,
        now: &DateTime<FixedOffset>,
    ) {
        // A writer that cannot flush (full disk, removed directory) must not grow the queue
        // without bound: keep the newest entries, count the dropped ones.
        if self.queue.len() >= MAX_QUEUED {
            let excess = self.queue.len() - MAX_QUEUED + 1;
            self.queue.drain(..excess);
            self.dropped += excess;
        }
        self.queue.push(ServerLog {
            content,
            kind,
            module,
            time: time::rfc3339_time(now),
        });
    }

    /// `ServerLogs.AddLog` at a UTC instant, written in the machine's local time like the C#.
    pub fn add(&mut self, module: Module, text: &str, kind: LogType, utc: DateTime<Utc>) {
        self.add_at(module, text, kind, utc.with_timezone(&Local).fixed_offset());
    }

    /// `ServerLogs.AddLog` with an explicit local time (deterministic in tests).
    pub fn add_at(
        &mut self,
        module: Module,
        text: &str,
        kind: LogType,
        local: DateTime<FixedOffset>,
    ) {
        self.enqueue(module, text.to_owned(), kind, &local);
        self.pending_write = true;
    }

    /// Entries waiting to be written.
    pub fn queued(&self) -> &[ServerLog] {
        &self.queue
    }

    /// One pass of `AppendLog`: when something was logged since the last write, appends every
    /// queued line to the current file (creating `ServerLogs/<port>`) and returns the lines
    /// for the live log outputs (`ServerLogLiveFeed`). Does nothing before
    /// [`Self::start_logging`], like the C# writer that is not running yet.
    ///
    /// A write failure keeps the queue (bounded by [`MAX_QUEUED`]) so the next pass retries;
    /// the error is returned for the caller to log once, not swallowed.
    pub fn flush(&mut self) -> io::Result<Vec<String>> {
        if !self.pending_write || self.file_name.is_none() {
            return Ok(Vec::new());
        }
        let target = self.current_file();
        if let Some(path) = &target
            && let Some(dir) = path.parent()
        {
            fs::create_dir_all(dir)?;
        }
        let mut lines: Vec<String> = self.queue.iter().map(ServerLog::line).collect();
        if self.dropped > 0 {
            lines.push(format!(
                "{} | {} | {} | {} log entries dropped: the log writer could not keep up",
                time::rfc3339_time(&Local::now().fixed_offset()),
                to_max(LogType::InternalMessage.name(), max_len(&LOG_TYPE_NAMES)),
                to_max(Module::GameLogic.name(), max_len(&MODULE_NAMES)),
                self.dropped
            ));
        }
        if let Some(path) = &target {
            let mut text = String::new();
            for line in &lines {
                text.push_str(line);
                text.push_str(NEWLINE);
            }
            fileio::append_string(path, &text)?;
        }
        self.queue.clear();
        self.dropped = 0;
        self.pending_write = false;
        Ok(lines)
    }

    /// The directory logs go to.
    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fileio::test_dir::TestDir;
    use chrono::TimeZone;

    fn at(secs: u32) -> DateTime<FixedOffset> {
        FixedOffset::east_opt(3 * 3600)
            .unwrap()
            .with_ymd_and_hms(2026, 11, 14, 12, 0, secs)
            .unwrap()
    }

    #[test]
    fn line_format() {
        let log = ServerLog {
            content: "Admin banned Bob.".to_owned(),
            kind: LogType::RemoteAdminActivityGameChanging,
            module: Module::Administrative,
            time: time::rfc3339_time(&at(0)),
        };
        assert_eq!(
            log.line(),
            "2026-11-14 12:00:00.000 +03:00 | Remote Admin        | Administrative | Admin banned Bob."
        );
        assert_eq!(Module::Detector.name(), "FF Detector");
        assert_eq!(LogType::AdminChat.name(), "AdminChat");
        assert_eq!(max_len(&LOG_TYPE_NAMES), 19);
        assert_eq!(max_len(&MODULE_NAMES), 14);
    }

    #[test]
    fn writes_round_files() {
        let dir = TestDir::new("logs");
        let logs_dir = dir.join("ServerLogs").join("7777");
        let mut logs = ServerLogs::new(&logs_dir);
        logs.add_at(
            Module::Networking,
            "early",
            LogType::ConnectionUpdate,
            at(0),
        );
        assert!(logs.flush().unwrap().is_empty());

        logs.start_logging(at(1), &LogStartInfo::default()).unwrap();
        // The start messages alone do not trigger a write.
        assert!(logs.flush().unwrap().is_empty());
        logs.add_at(Module::Door, "opened", LogType::GameEvent, at(2));
        let written = logs.flush().unwrap();
        assert_eq!(written.len(), 6);
        assert!(written[0].ends_with("| Game logic     | Started logging."));
        assert!(written[1].ends_with("Game version: 15.0.0."));
        assert!(written[4].ends_with("Headless: True."));
        assert!(written[5].ends_with("| Door           | opened"));
        let first = logs_dir.join("Round 2026-11-14 12.00.01.txt");
        assert_eq!(logs.current_file().unwrap(), first);
        assert_eq!(fileio::read_lines(&first).unwrap(), written);

        logs.add_at(Module::Door, "closed", LogType::GameEvent, at(3));
        logs.start_logging(at(9), &LogStartInfo::default()).unwrap();
        assert_eq!(fileio::read_lines(&first).unwrap().len(), 7);
        logs.add_at(Module::Warhead, "boom", LogType::GameEvent, at(10));
        logs.flush().unwrap();
        let second = logs_dir.join("Round 2026-11-14 12.00.09.txt");
        assert_eq!(fileio::read_lines(&second).unwrap().len(), 6);
    }

    #[test]
    fn in_memory_logs() {
        let mut logs = ServerLogs::in_memory();
        logs.start_logging(at(0), &LogStartInfo::default()).unwrap();
        logs.add(
            Module::Permissions,
            "x",
            LogType::RemoteAdminActivityMisc,
            Utc::now(),
        );
        assert_eq!(logs.queued().len(), 6);
        assert_eq!(logs.flush().unwrap().len(), 6);
        assert!(logs.queued().is_empty());
    }

    #[test]
    fn failed_flush_keeps_the_queue_and_retries() {
        let dir = TestDir::new("logs-retry");
        // A file where the directory should be: create_dir_all fails on every flush.
        let blocker = dir.join("blocked");
        fileio::write_string(&blocker, "not a directory").unwrap();
        let mut logs = ServerLogs::new(blocker.join("7777"));
        logs.start_logging(at(0), &LogStartInfo::default()).unwrap();
        logs.add_at(Module::Door, "one", LogType::GameEvent, at(1));
        assert!(logs.flush().is_err());
        // The entry survives for the next pass; nothing is silently lost.
        assert_eq!(logs.queued().len(), 6);
        assert!(logs.flush().is_err());
        assert_eq!(logs.queued().len(), 6);
        // Once the path works, everything queued is written.
        std::fs::remove_file(&blocker).unwrap();
        let written = logs.flush().unwrap();
        assert_eq!(written.len(), 6);
        assert!(logs.queued().is_empty());
    }

    #[test]
    fn queue_is_bounded_when_the_writer_cannot_flush() {
        let dir = TestDir::new("logs-bound");
        let blocker = dir.join("blocked");
        fileio::write_string(&blocker, "not a directory").unwrap();
        let mut logs = ServerLogs::new(blocker.join("7777"));
        logs.start_logging(at(0), &LogStartInfo::default()).unwrap();
        // The 5 start messages are queued too, so the overflow begins 5 entries early.
        for i in 0..(MAX_QUEUED + 500) {
            logs.add_at(
                Module::Door,
                &format!("line {i}"),
                LogType::GameEvent,
                at(1),
            );
            let _ = logs.flush();
        }
        assert!(logs.queued().len() <= MAX_QUEUED);
        assert_eq!(logs.dropped, 505);
        std::fs::remove_file(&blocker).unwrap();
        let written = logs.flush().unwrap();
        // The overflow is reported once in the written lines.
        assert!(written.last().unwrap().contains("505 log entries dropped"));
        assert_eq!(logs.dropped, 0);
    }
}
