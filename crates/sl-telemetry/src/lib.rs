//! Versioned, read-only runtime telemetry for the SLRusted monitor.
//!
//! The server builds a [`Snapshot`] at most once per second on the game thread and publishes it
//! to a loopback HTTP endpoint. `sl-monitor` polls that endpoint. Nothing here writes game
//! state, accepts commands or binds a non-loopback address.
//!
//! [`schema::Snapshot`] is the only contract between the two processes. Every field is
//! optional on purpose: a missing measurement must stay missing instead of becoming a
//! fabricated zero.

pub mod schema;
pub mod server;

pub use schema::*;
pub use server::TelemetryServer;

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Wall-clock milliseconds since the Unix epoch, if the system clock is sane.
pub fn now_unix_ms() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
}

/// Bounded, thread-safe ring of recent server console lines for the Logs tab.
///
/// The game thread pushes; the telemetry builder copies. A line is truncated to
/// [`LogRing::MAX_TEXT`] bytes on a UTF-8 boundary so an adversarial or accidental multi-megabyte
/// message cannot grow the ring. Total retained memory is therefore `capacity * MAX_TEXT`.
pub struct LogRing {
    entries: Mutex<VecDeque<LogEntry>>,
    capacity: usize,
    next_seq: Mutex<u64>,
}

impl LogRing {
    pub const MAX_TEXT: usize = 512;

    pub fn new(capacity: usize) -> Self {
        Self {
            entries: Mutex::new(VecDeque::with_capacity(capacity.clamp(1, 4096))),
            capacity: capacity.clamp(1, 4096),
            next_seq: Mutex::new(1),
        }
    }

    /// Appends one line, dropping the oldest entry when full. Never panics on a poisoned lock.
    pub fn push(&self, text: &str) -> u64 {
        let text = truncate_utf8(text, Self::MAX_TEXT);
        let seq = {
            let mut next = match self.next_seq.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            let seq = *next;
            *next = next.wrapping_add(1);
            seq
        };
        let entry = LogEntry {
            seq,
            unix_ms: now_unix_ms(),
            level: classify_level(text),
            text: text.to_owned(),
        };
        let mut entries = match self.entries.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        while entries.len() >= self.capacity {
            entries.pop_front();
        }
        entries.push_back(entry);
        seq
    }

    /// Oldest-first copy, bounded by the ring capacity.
    pub fn snapshot(&self) -> Vec<LogEntry> {
        match self.entries.lock() {
            Ok(guard) => guard.iter().cloned().collect(),
            Err(poisoned) => poisoned.into_inner().iter().cloned().collect(),
        }
    }

    pub fn len(&self) -> usize {
        match self.entries.lock() {
            Ok(guard) => guard.len(),
            Err(poisoned) => poisoned.into_inner().len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Truncates at a UTF-8 boundary.
fn truncate_utf8(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn classify_level(text: &str) -> String {
    let trimmed = text.trim_start();
    for (prefix, level) in [
        ("error", "ERROR"),
        ("err", "ERROR"),
        ("warn", "WARN"),
        ("warning", "WARN"),
        ("info", "INFO"),
        ("debug", "INFO"),
    ] {
        if trimmed
            .get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        {
            return level.to_owned();
        }
    }
    "RAW".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_is_bounded_and_oldest_entries_are_dropped() {
        let ring = LogRing::new(3);
        for index in 0..10 {
            ring.push(&format!("line {index}"));
        }
        let entries = ring.snapshot();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].text, "line 7");
        assert_eq!(entries[2].text, "line 9");
        assert!(entries[0].seq < entries[2].seq);
    }

    #[test]
    fn long_lines_are_truncated_on_a_utf8_boundary() {
        let ring = LogRing::new(2);
        let long = format!("{}ж", "a".repeat(LogRing::MAX_TEXT - 1));
        ring.push(&long);
        let entry = &ring.snapshot()[0];
        assert!(entry.text.len() <= LogRing::MAX_TEXT);
        assert!(std::str::from_utf8(entry.text.as_bytes()).is_ok());
    }

    #[test]
    fn levels_are_classified_conservatively() {
        let ring = LogRing::new(8);
        ring.push("error: failed");
        ring.push("Warning: careful");
        ring.push("listening on UDP");
        let entries = ring.snapshot();
        let levels: Vec<&str> = entries.iter().map(|entry| entry.level.as_str()).collect();
        assert_eq!(levels, ["ERROR", "WARN", "RAW"]);
    }
}
