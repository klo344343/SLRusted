//! File helpers that behave like the game's `FileManager`.
//!
//! The official server reads text with `StreamReader.ReadLine` (BOM detection; `\r\n`, `\r` and
//! `\n` all end a line; no empty line after a trailing newline) and writes it with
//! `File.WriteAllLines` (UTF-8 without BOM, every line followed by `Environment.NewLine`).

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// `Environment.NewLine` on the platform the server runs on.
pub const NEWLINE: &str = if cfg!(windows) { "\r\n" } else { "\n" };

/// `FileManager.ReadAllLines`.
pub fn read_lines(path: &Path) -> io::Result<Vec<String>> {
    Ok(split_lines(&read_text(path)?))
}

/// `File.ReadAllText`: the whole file, decoded the way `StreamReader` does.
pub fn read_text(path: &Path) -> io::Result<String> {
    Ok(decode(&fs::read(path)?))
}

/// Decodes bytes like `StreamReader` with BOM detection (UTF-8 by default, UTF-16 when the file
/// starts with a UTF-16 BOM). Invalid UTF-8 becomes U+FFFD, as in .NET.
pub fn decode(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    let utf16 = |rest: &[u8], little: bool| {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| {
                if little {
                    u16::from_le_bytes([c[0], c[1]])
                } else {
                    u16::from_be_bytes([c[0], c[1]])
                }
            })
            .collect();
        String::from_utf16_lossy(&units)
    };
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return utf16(rest, true);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return utf16(rest, false);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// Splits text into lines with `StreamReader.ReadLine` rules.
pub fn split_lines(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut chars = text.chars().peekable();
    let mut pending = false;
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                lines.push(std::mem::take(&mut current));
                pending = false;
            }
            '\n' => {
                lines.push(std::mem::take(&mut current));
                pending = false;
            }
            _ => {
                current.push(c);
                pending = true;
            }
        }
    }
    if pending {
        lines.push(current);
    }
    lines
}

/// `FileManager.WriteToFile` / `File.WriteAllLines`.
pub fn write_lines<I, S>(path: &Path, lines: I) -> io::Result<()>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut text = String::new();
    for line in lines {
        text.push_str(line.as_ref());
        text.push_str(NEWLINE);
    }
    fs::write(path, text)
}

/// Installs defaults without truncating an existing file, including when two ports
/// initialize the same path concurrently. The caller creates the parent directory.
pub fn create_file(path: &Path, contents: &[u8]) -> io::Result<bool> {
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => {
            file.write_all(contents)?;
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_file() => Ok(false),
        Err(error) => Err(error),
    }
}

/// `FileManager.WriteStringToFile` / `File.WriteAllText`.
pub fn write_string(path: &Path, text: &str) -> io::Result<()> {
    fs::write(path, text)
}

/// `File.AppendAllText`: creates the file when it is missing.
pub fn append_string(path: &Path, text: &str) -> io::Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(text.as_bytes())
}

/// The predicate of `FileManager.RemoveEmptyLines`: a line that is empty once spaces are removed
/// and nothing but whitespace is left.
pub fn is_blank_line(line: &str) -> bool {
    line.replace(' ', "").chars().all(char::is_whitespace)
}

/// `FileManager.RemoveEmptyLines`: rewrites the file without blank lines.
pub fn remove_empty_lines(path: &Path) -> io::Result<()> {
    let lines = read_lines(path)?;
    write_lines(path, lines.iter().filter(|l| !is_blank_line(l)))
}

/// A line-based text file, or its in-memory stand-in for tests (bans, whitelist, reserved
/// slots, mutes).
#[derive(Debug, Clone)]
pub enum LineStore {
    File(PathBuf),
    /// The file's text.
    Memory(String),
}

impl LineStore {
    /// The file, or `None` in memory.
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::File(path) => Some(path),
            Self::Memory(_) => None,
        }
    }

    /// Whether the file exists (always true in memory).
    pub fn exists(&self) -> bool {
        match self {
            Self::File(path) => path.exists(),
            Self::Memory(_) => true,
        }
    }

    /// [`read_lines`].
    pub fn read(&self) -> io::Result<Vec<String>> {
        match self {
            Self::File(path) => read_lines(path),
            Self::Memory(text) => Ok(split_lines(text)),
        }
    }

    /// [`write_lines`].
    pub fn write<I, S>(&mut self, lines: I) -> io::Result<()>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        match self {
            Self::File(path) => write_lines(path, lines),
            Self::Memory(stored) => {
                stored.clear();
                for line in lines {
                    stored.push_str(line.as_ref());
                    stored.push_str(NEWLINE);
                }
                Ok(())
            }
        }
    }

    /// [`write_string`] (creates the file with this text).
    pub fn write_string(&mut self, text: &str) -> io::Result<()> {
        match self {
            Self::File(path) => {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                write_string(path, text)
            }
            Self::Memory(stored) => {
                *stored = text.to_owned();
                Ok(())
            }
        }
    }

    /// [`append_string`] of raw text.
    pub fn append(&mut self, text: &str) -> io::Result<()> {
        match self {
            Self::File(path) => append_string(path, text),
            Self::Memory(stored) => {
                stored.push_str(text);
                Ok(())
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod test_dir {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A unique scratch directory under the system temp dir, removed on drop.
    pub struct TestDir(PathBuf);

    impl TestDir {
        pub fn new(name: &str) -> Self {
            static COUNTER: AtomicU32 = AtomicU32::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("slrusted-admin-{name}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create test dir");
            Self(dir)
        }

        pub fn path(&self) -> &Path {
            &self.0
        }

        pub fn join(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_like_stream_reader() {
        assert_eq!(split_lines("a\r\nb\rc\nd"), ["a", "b", "c", "d"]);
        assert_eq!(split_lines("a\n"), ["a"]);
        assert_eq!(split_lines("a\n\n"), ["a", ""]);
        assert!(split_lines("").is_empty());
    }

    #[test]
    fn strips_bom() {
        assert_eq!(decode(&[0xEF, 0xBB, 0xBF, b'x']), "x");
        assert_eq!(decode(&[0xFF, 0xFE, b'y', 0]), "y");
    }

    #[test]
    fn memory_store_appends_like_a_file() {
        let mut store = LineStore::Memory(String::new());
        store.append("a").unwrap();
        store
            .append(
                "
b",
            )
            .unwrap();
        assert_eq!(store.read().unwrap(), ["a", "b"]);
        store.write(["x", "", "y"]).unwrap();
        assert_eq!(store.read().unwrap(), ["x", "", "y"]);
    }

    #[test]
    fn blank_lines() {
        assert!(is_blank_line(""));
        assert!(is_blank_line("   \t"));
        assert!(!is_blank_line(" a "));
    }
}
