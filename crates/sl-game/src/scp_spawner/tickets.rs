//! ScpTicketsLoader's server-local text database.
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const EXPIRATION_SECONDS: i64 = 1_296_000;
pub(super) const DEFAULT_TICKETS: i64 = 10;

#[derive(Clone, Copy)]
struct Entry {
    count: i64,
    updated_at: i64,
}

impl Entry {
    fn is_current(self, now: i64) -> bool {
        self.updated_at.saturating_add(EXPIRATION_SECONDS) >= now
    }

    fn from_line(line: &str) -> Option<(&str, Self)> {
        let mut fields = line.split(';');
        let id = fields.next()?;
        let count = fields.next()?.trim().parse::<i32>().ok()?.into();
        let updated_at = fields.next()?.trim().parse().ok()?;
        (fields.next().is_none() && persistable(id)).then_some((id, Self { count, updated_at }))
    }
}

fn persistable(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with("ID_Offline_")
        && id != crate::auth::DUMMY_USER_ID
        && !id.contains([';', '\r', '\n', '\0'])
}

#[derive(Default)]
pub(super) struct Ledger {
    entries: BTreeMap<String, Entry>,
    file: Option<PathBuf>,
}

impl Ledger {
    pub fn set_file(&mut self, file: Option<PathBuf>) {
        self.file = file;
    }

    pub fn count(&self, id: &str) -> i64 {
        self.entries.get(id).map_or(DEFAULT_TICKETS, |t| t.count)
    }

    pub fn set(&mut self, id: &str, count: i64, now: i64) {
        self.entries.insert(
            id.to_owned(),
            Entry {
                count: count.min(i64::from(i32::MAX)),
                updated_at: now,
            },
        );
    }

    /// The stock picker reloads the file on each round start, so configured
    /// shared ports can observe changes without a process restart.
    pub fn begin(&mut self, now: i64) -> io::Result<()> {
        self.entries.retain(|_, entry| entry.is_current(now));
        let Some(file) = &self.file else {
            return Ok(());
        };
        let lines = match sl_admin::fileio::read_lines(file) {
            Ok(lines) => lines,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        self.entries.retain(|id, _| !persistable(id));
        self.entries.extend(lines.iter().filter_map(|line| {
            let (id, entry) = Entry::from_line(line)?;
            entry.is_current(now).then(|| (id.to_owned(), entry))
        }));
        Ok(())
    }

    pub fn save(&self) -> io::Result<()> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        write_replacing(file, |out| {
            for (id, entry) in self.entries.iter().filter(|(id, _)| persistable(id)) {
                write!(
                    out,
                    "{id};{};{}{}",
                    entry.count,
                    entry.updated_at,
                    sl_admin::fileio::NEWLINE,
                )?;
            }
            Ok(())
        })
    }
}

/// Write beside the database and replace it only after the new contents are
/// complete. A failed write must not truncate an existing operator's file.
fn write_replacing(
    file: &Path,
    write: impl FnOnce(&mut BufWriter<fs::File>) -> io::Result<()>,
) -> io::Result<()> {
    static NONCE: AtomicU64 = AtomicU64::new(0);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let tmp = file.with_extension(format!(
        "tmp-{}-{stamp}-{}",
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed),
    ));
    let mut out = BufWriter::new(OpenOptions::new().write(true).create_new(true).open(&tmp)?);
    let written = write(&mut out)
        .and_then(|_| out.flush())
        .and_then(|_| out.get_ref().sync_all());
    drop(out);
    let result = written.and_then(|_| fs::rename(&tmp, file));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_ticket_file_survives_reload_and_expires_old_entries() {
        let scratch = std::env::temp_dir().join(format!(
            "slrusted-ticket-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        fs::create_dir(&scratch).unwrap();
        struct RemoveScratch(PathBuf);
        impl Drop for RemoveScratch {
            fn drop(&mut self) {
                let _ = fs::remove_file(self.0.join("ScpTickets.txt"));
                let _ = fs::remove_dir(&self.0);
            }
        }
        let _scratch = RemoveScratch(scratch.clone());
        let file = scratch.join("ScpTickets.txt");
        let now = 2_000_000;
        fs::write(
            &file,
            format!(
                "active@steam;33;{now}\nedge@steam;18;{}\nexpired@steam;99;{}\ninvalid row\n",
                now - EXPIRATION_SECONDS,
                now - EXPIRATION_SECONDS - 1,
            ),
        )
        .unwrap();

        let mut writer = Ledger::default();
        writer.set_file(Some(file.clone()));
        writer.begin(now).unwrap();
        assert_eq!(writer.count("active@steam"), 33);
        assert_eq!(writer.count("edge@steam"), 18);
        assert_eq!(writer.count("expired@steam"), DEFAULT_TICKETS);
        writer.set("active@steam", 35, now);
        writer.set("ID_Offline_42", 25, now);
        writer.save().unwrap();
        let mut reader = Ledger::default();
        reader.set_file(Some(file.clone()));
        reader.begin(now + 1).unwrap();
        assert_eq!(reader.count("active@steam"), 35);
        assert_eq!(reader.count("edge@steam"), DEFAULT_TICKETS);
        assert_eq!(reader.count("ID_Offline_42"), DEFAULT_TICKETS);
        assert!(!fs::read_to_string(&file).unwrap().contains("expired@steam"));
    }
}
