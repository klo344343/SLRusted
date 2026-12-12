//! `YamlConfig`: the game's line-based config format (`config_gameplay.txt`,
//! `config_remoteadmin.txt`, `config_sharing.txt`, the shared group files).
//!
//! Despite the name it is not YAML. Every rule here follows the C# class:
//!
//! - `key: value` lines; the value is everything after the first `key: ` (no trimming);
//! - lists are either a `key:` line followed by ` - item` lines, or an inline `key: [a, b]`;
//!   a `key: []` line (or any line that starts with the key and ends with `[]`) is empty;
//! - dictionaries are lists whose items are `subkey: value`;
//! - lines starting with `#` are comments; empty lines and lines that are neither ` - ` items
//!   nor contain `:` are ignored when reading;
//! - the literal value `default` makes a getter return its default.
//!
//! Writers (`SetString`, `SetStringListItem`, `SetStringDictionaryItem`) reload the file, edit
//! its raw lines in place and write it back, so comments and layout are kept.

use std::cell::RefCell;
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use crate::fileio;
use crate::permissions::PERMISSION_NAMES;
use crate::time;

/// `GameCore.Version.VersionString` of the game this server ports (written by the config
/// validator into the files it amends).
pub const GAME_VERSION: &str = "15.0.0";

/// `YamlConfig._rolevars`: per-group keys the validator adds as `default` when missing.
pub const ROLE_VARS: [&str; 6] = [
    "color",
    "badge",
    "cover",
    "hidden",
    "kick_power",
    "required_kick_power",
];

/// File name the validator treats as the Remote Admin config (`Path.EndsWith`).
const REMOTE_ADMIN_FILE: &str = "config_remoteadmin.txt";

/// The game's config file reader and editor (`YamlConfig`).
#[derive(Debug, Default)]
pub struct YamlConfig {
    path: Option<PathBuf>,
    /// `_rawDataUnfiltered`: every line of the file.
    raw_unfiltered: Vec<String>,
    /// `_rawData`: the lines `Filter` keeps.
    raw: Vec<String>,
    /// `!ServerStatic.DisableConfigValidation` (`-disableconfigvalidation`).
    validate: bool,
    /// `_afteradding`: the missing permissions were already added once.
    after_adding: bool,
    /// Keys whose values failed to parse, with the type name `CommentInvalid` writes. The C#
    /// getters comment such lines out immediately; here [`YamlConfig::comment_invalid_values`]
    /// applies them, so getters can stay `&self`.
    invalid: RefCell<Vec<(String, &'static str)>>,
}

impl Clone for YamlConfig {
    fn clone(&self) -> Self {
        Self {
            path: self.path.clone(),
            raw_unfiltered: self.raw_unfiltered.clone(),
            raw: self.raw.clone(),
            validate: self.validate,
            after_adding: self.after_adding,
            invalid: RefCell::new(self.invalid.borrow().clone()),
        }
    }
}

/// `YamlConfig.Filter`.
fn filter(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .filter(|l| {
            !l.is_empty() && !l.starts_with('#') && (l.starts_with(" - ") || l.contains(':'))
        })
        .cloned()
        .collect()
}

/// `YamlConfig.ParseCommaSeparatedString`: `[a, b,c]` into `a`, `b`, `c`. Returns `None` when
/// the trimmed text is not wrapped in brackets. Like C#, `[]` yields one empty item and items
/// are not trimmed beyond collapsing `", "` to `","`.
pub fn parse_comma_separated_string(data: &str) -> Option<Vec<String>> {
    let data = data.trim();
    let inner = data.strip_prefix('[')?.strip_suffix(']')?;
    Some(
        inner
            .replace(", ", ",")
            .split(',')
            .map(str::to_owned)
            .collect(),
    )
}

/// Whitespace `NumberStyles.AllowLeadingWhite`/`AllowTrailingWhite` accept.
fn is_number_white(c: char) -> bool {
    matches!(c, '\u{09}'..='\u{0D}' | ' ')
}

/// A number split by `NumberStyles.Any` rules (invariant culture): sign, digits, fraction and
/// exponent. Group separators (`,`) are allowed in the integer part, the currency symbol `¤`
/// and parentheses for negatives are accepted.
struct NumberParts {
    negative: bool,
    int_digits: String,
    frac_digits: String,
    exponent: i64,
    special: Option<f64>,
}

fn split_number_any(text: &str) -> Option<NumberParts> {
    let mut s = text.trim_matches(is_number_white);
    let mut negative = false;
    if let Some(inner) = s.strip_prefix('(').and_then(|x| x.strip_suffix(')')) {
        negative = true;
        s = inner;
    }
    s = s.strip_prefix('\u{A4}').unwrap_or(s);
    let mut signed = false;
    if let Some(rest) = s.strip_prefix('-') {
        negative = !negative;
        signed = true;
        s = rest;
    } else if let Some(rest) = s.strip_prefix('+') {
        signed = true;
        s = rest;
    }
    s = s.strip_prefix('\u{A4}').unwrap_or(s);
    s = s.strip_suffix('\u{A4}').unwrap_or(s);
    if !signed {
        if let Some(rest) = s.strip_suffix('-') {
            negative = !negative;
            s = rest;
        } else if let Some(rest) = s.strip_suffix('+') {
            s = rest;
        }
        s = s.strip_suffix('\u{A4}').unwrap_or(s);
    }
    let lower = s.to_ascii_lowercase();
    if lower == "infinity" || s == "\u{221E}" {
        return Some(NumberParts {
            negative,
            int_digits: String::new(),
            frac_digits: String::new(),
            exponent: 0,
            special: Some(f64::INFINITY),
        });
    }
    if lower == "nan" {
        return Some(NumberParts {
            negative: false,
            int_digits: String::new(),
            frac_digits: String::new(),
            exponent: 0,
            special: Some(f64::NAN),
        });
    }
    let (mantissa, exponent) = match s.find(['e', 'E']) {
        Some(i) => {
            let exp = &s[i + 1..];
            let digits = exp.strip_prefix(['+', '-']).unwrap_or(exp);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let value: i64 = digits.parse().unwrap_or(i64::MAX / 2);
            (&s[..i], if exp.starts_with('-') { -value } else { value })
        }
        None => (s, 0),
    };
    let (int_part, frac_part) = match mantissa.split_once('.') {
        Some((a, b)) => (a, b),
        None => (mantissa, ""),
    };
    if !int_part.bytes().all(|b| b.is_ascii_digit() || b == b',')
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let int_digits: String = int_part.chars().filter(|c| *c != ',').collect();
    if int_digits.is_empty() && frac_part.is_empty() {
        return None;
    }
    if int_part.starts_with(',') {
        return None;
    }
    Some(NumberParts {
        negative,
        int_digits,
        frac_digits: frac_part.to_owned(),
        exponent,
        special: None,
    })
}

/// `{integer}.TryParse(text, NumberStyles.Any, CultureInfo.InvariantCulture)`: the value must be
/// integral (`1.0` and `1e3` are fine, `1.5` is not) and fit the target type.
fn parse_integer_any<T: TryFrom<i128>>(text: &str) -> Option<T> {
    let parts = split_number_any(text)?;
    if parts.special.is_some() {
        return None;
    }
    let mut digits = format!("{}{}", parts.int_digits, parts.frac_digits);
    let mut scale = parts.exponent - parts.frac_digits.len() as i64;
    while scale < 0 {
        if !digits.ends_with('0') {
            if digits.bytes().all(|b| b == b'0') {
                break;
            }
            return None;
        }
        digits.pop();
        scale += 1;
    }
    let trimmed = digits.trim_start_matches('0');
    let mut value: i128 = if trimmed.is_empty() {
        0
    } else {
        trimmed.parse().ok()?
    };
    if value != 0 {
        for _ in 0..scale {
            value = value.checked_mul(10)?;
        }
    }
    if parts.negative {
        value = -value;
    }
    T::try_from(value).ok()
}

/// `{float}.TryParse(text.Replace(',', '.'), NumberStyles.Any, CultureInfo.InvariantCulture)`.
/// Out-of-range values become infinities (modern .NET behaviour).
fn parse_float_any<T: FromStr + From<f32>>(text: &str) -> Option<T> {
    let replaced = text.replace(',', ".");
    let parts = split_number_any(&replaced)?;
    let sign = if parts.negative { "-" } else { "" };
    let normalized = match parts.special {
        Some(v) if v.is_nan() => "NaN".to_owned(),
        Some(_) => format!("{sign}inf"),
        None => {
            let int = if parts.int_digits.is_empty() {
                "0"
            } else {
                &parts.int_digits
            };
            let frac = if parts.frac_digits.is_empty() {
                "0"
            } else {
                &parts.frac_digits
            };
            format!("{sign}{int}.{frac}e{}", parts.exponent)
        }
    };
    normalized.parse().ok()
}

/// `bool.TryParse`: `true`/`false` in any case, surrounding whitespace and NULs ignored.
fn parse_bool(text: &str) -> Option<bool> {
    let t = text.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    if t.eq_ignore_ascii_case("true") {
        Some(true)
    } else if t.eq_ignore_ascii_case("false") {
        Some(false)
    } else {
        None
    }
}

/// The static `YamlConfig.GetStringList(key, path)` the validator uses: works on unfiltered
/// lines, does not trim items and accepts `key:[a]`.
fn file_string_list(lines: &[String], key: &str) -> Vec<String> {
    let mut in_list = false;
    let mut list = Vec::new();
    let key_colon = format!("{key}:");
    for line in lines {
        if line.starts_with(key) && line.ends_with("[]") {
            break;
        }
        if let Some(rest) = line.strip_prefix(&key_colon) {
            if rest.contains('[') && rest.contains(']') {
                return parse_comma_separated_string(rest).unwrap_or_default();
            }
            in_list = true;
        } else if in_list {
            if let Some(item) = line.strip_prefix(" - ") {
                list.push(item.to_owned());
            } else if !line.starts_with('#') {
                break;
            }
        }
    }
    list
}

impl YamlConfig {
    /// An empty in-memory config (`new YamlConfig()`).
    pub fn new() -> Self {
        Self {
            validate: true,
            ..Self::default()
        }
    }

    /// An in-memory config parsed from text, not bound to a file. Writers only change memory.
    pub fn from_text(text: &str) -> Self {
        let raw_unfiltered = fileio::split_lines(text);
        Self {
            raw: filter(&raw_unfiltered),
            raw_unfiltered,
            validate: true,
            ..Self::default()
        }
    }

    /// `new YamlConfig(path)` with config validation enabled.
    pub fn load(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::load_with(path, true)
    }

    /// `new YamlConfig(path)`; `validate: false` is the game's `-disableconfigvalidation`.
    pub fn load_with(path: impl AsRef<Path>, validate: bool) -> io::Result<Self> {
        let mut config = Self {
            validate,
            ..Self::default()
        };
        config.load_config_file(path.as_ref())?;
        Ok(config)
    }

    /// `YamlConfig.LoadConfigFile`: validates the file (comments out invalid lines, and for
    /// `config_remoteadmin.txt` adds missing group keys and permissions), then reads it.
    ///
    /// Not ported: the `config_gameplay.txt` branch that adds keys missing from the game's
    /// `ConfigTemplates` copy, since this server does not ship Northwood's templates.
    pub fn load_config_file(&mut self, path: &Path) -> io::Result<()> {
        self.path = Some(path.to_path_buf());
        if self.validate {
            remove_invalid(path)?;
            if path.to_string_lossy().ends_with(REMOTE_ADMIN_FILE) && !self.after_adding {
                add_missing_role_vars(path)?;
                add_missing_perms(path)?;
                self.after_adding = true;
            }
        }
        self.raw_unfiltered = fileio::read_lines(path)?;
        self.raw = filter(&self.raw_unfiltered);
        self.invalid.borrow_mut().clear();
        Ok(())
    }

    /// `YamlConfig.Reload`: re-reads the file. `Ok(false)` for an in-memory config.
    pub fn reload(&mut self) -> io::Result<bool> {
        match self.path.clone() {
            Some(path) => {
                self.load_config_file(&path)?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// The file this config was loaded from.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// `RawData`: the lines getters look at.
    pub fn raw_data(&self) -> &[String] {
        &self.raw
    }

    /// Every line of the file, comments included.
    pub fn raw_data_unfiltered(&self) -> &[String] {
        &self.raw_unfiltered
    }

    /// `YamlConfig.TryGetString`: the text after the first `key: ` line.
    pub fn try_get_string(&self, key: &str) -> Option<&str> {
        let prefix = format!("{key}: ");
        self.raw.iter().find_map(|l| l.strip_prefix(&prefix))
    }

    /// `YamlConfig.GetRawString`: like [`Self::try_get_string`], `"default"` when missing.
    pub fn get_raw_string(&self, key: &str) -> &str {
        self.try_get_string(key).unwrap_or("default")
    }

    /// `YamlConfig.GetString`: the value, or `def` when the key is missing or set to `default`
    /// (case-sensitive here, unlike the typed getters).
    pub fn get_string(&self, key: &str, def: &str) -> String {
        match self.get_raw_string(key) {
            "default" => def.to_owned(),
            value => value.to_owned(),
        }
    }

    /// Shared body of the typed getters: lowercases the value, returns `def` for `default`,
    /// otherwise parses it and records the key as invalid when that fails.
    fn get_parsed<T>(
        &self,
        key: &str,
        def: T,
        kind: &'static str,
        parse: impl FnOnce(&str) -> Option<T>,
    ) -> T {
        let text = self.get_raw_string(key).to_lowercase();
        if text == "default" {
            return def;
        }
        match parse(&text) {
            Some(value) => value,
            None => {
                self.invalid.borrow_mut().push((key.to_owned(), kind));
                def
            }
        }
    }

    /// `YamlConfig.GetBool`.
    pub fn get_bool(&self, key: &str, def: bool) -> bool {
        self.get_parsed(key, def, "BOOL", parse_bool)
    }

    /// `YamlConfig.GetByte`.
    pub fn get_byte(&self, key: &str, def: u8) -> u8 {
        self.get_parsed(key, def, "BYTE", parse_integer_any)
    }

    /// `YamlConfig.GetSByte`.
    pub fn get_sbyte(&self, key: &str, def: i8) -> i8 {
        self.get_parsed(key, def, "SBYTE", parse_integer_any)
    }

    /// `YamlConfig.GetShort`.
    pub fn get_short(&self, key: &str, def: i16) -> i16 {
        self.get_parsed(key, def, "SHORT", parse_integer_any)
    }

    /// `YamlConfig.GetUShort`.
    pub fn get_ushort(&self, key: &str, def: u16) -> u16 {
        self.get_parsed(key, def, "USHORT", parse_integer_any)
    }

    /// `YamlConfig.GetInt`.
    pub fn get_int(&self, key: &str, def: i32) -> i32 {
        self.get_parsed(key, def, "INT", parse_integer_any)
    }

    /// `YamlConfig.GetUInt`.
    pub fn get_uint(&self, key: &str, def: u32) -> u32 {
        self.get_parsed(key, def, "UINT", parse_integer_any)
    }

    /// `YamlConfig.GetLong`.
    pub fn get_long(&self, key: &str, def: i64) -> i64 {
        self.get_parsed(key, def, "LONG", parse_integer_any)
    }

    /// `YamlConfig.GetULong`.
    pub fn get_ulong(&self, key: &str, def: u64) -> u64 {
        self.get_parsed(key, def, "ULONG", parse_integer_any)
    }

    /// `YamlConfig.GetFloat` (a `,` decimal separator is accepted).
    pub fn get_float(&self, key: &str, def: f32) -> f32 {
        self.get_parsed(key, def, "FLOAT", parse_float_any)
    }

    /// `YamlConfig.GetDouble` (a `,` decimal separator is accepted).
    pub fn get_double(&self, key: &str, def: f64) -> f64 {
        self.get_parsed(key, def, "DOUBLE", parse_float_any)
    }

    /// `YamlConfig.GetChar`: exactly one UTF-16 unit, not lowercased.
    pub fn get_char(&self, key: &str, def: char) -> char {
        let raw = self.get_raw_string(key);
        if raw == "default" {
            return def;
        }
        let mut chars = raw.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) if c.len_utf16() == 1 => c,
            _ => {
                self.invalid.borrow_mut().push((key.to_owned(), "CHAR"));
                def
            }
        }
    }

    /// `YamlConfig.GetStringCollection`: list items of `key`, in file order.
    ///
    /// Quirks kept from C#: any line that starts with `key` (even a longer key) and ends with
    /// `[]` stops the search with an empty result, and ` - ` items are right-trimmed. An inline
    /// value containing `[` and `]` that is not wrapped in them makes the C# throw; here it
    /// yields an empty list.
    pub fn get_string_list(&self, key: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut in_list = false;
        let key_colon = format!("{key}:");
        let key_colon_space = format!("{key}: ");
        for line in &self.raw {
            if line.starts_with(key) && line.trim_end().ends_with("[]") {
                break;
            }
            if line.starts_with(&key_colon) {
                if let Some(value) = line.strip_prefix(&key_colon_space)
                    && value.contains('[')
                    && value.contains(']')
                {
                    out.extend(parse_comma_separated_string(value).unwrap_or_default());
                    break;
                }
                in_list = true;
            } else if in_list {
                if let Some(item) = line.strip_prefix(" - ") {
                    out.push(item.trim_end().to_owned());
                } else if !line.starts_with('#') {
                    break;
                }
            }
        }
        out
    }

    /// `YamlConfig.Get{Int,Float,...}List`: the items of [`Self::get_string_list`] parsed with
    /// `T::Parse` (whitespace around an item is allowed). The C# throws on a bad item; this
    /// returns the first item that failed.
    pub fn get_parsed_list<T: FromStr>(&self, key: &str) -> Result<Vec<T>, String> {
        self.get_string_list(key)
            .into_iter()
            .map(|item| item.trim().parse().map_err(|_| item))
            .collect()
    }

    /// `YamlConfig.GetStringDictionary`: items of the form `subkey: value`, in file order.
    /// Items without `": "` are skipped; for a repeated subkey the first one wins.
    pub fn get_string_dictionary(&self, key: &str) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        for item in self.get_string_list(key) {
            let Some((sub, value)) = item.split_once(": ") else {
                continue;
            };
            if !out.iter().any(|(k, _)| k == sub) {
                out.push((sub.to_owned(), value.to_owned()));
            }
        }
        out
    }

    /// `YamlConfig.GetKeys`: the text before the first `:` of every read line (list items
    /// included, as in C#).
    pub fn get_keys(&self) -> Vec<String> {
        self.raw
            .iter()
            .filter(|l| l.contains(':'))
            .map(|l| l.split(':').next().unwrap_or_default().to_owned())
            .collect()
    }

    /// `YamlConfig.IsList`: `key:` is followed by at least one ` - ` item.
    pub fn is_list(&self, key: &str) -> bool {
        let key_colon = format!("{key}:");
        let mut in_list = false;
        for line in &self.raw {
            if line.starts_with(&key_colon) {
                in_list = true;
            } else if in_list {
                if line.starts_with(" - ") {
                    return true;
                }
                if !line.starts_with('#') {
                    break;
                }
            }
        }
        false
    }

    /// `YamlConfig.StringListToText`.
    pub fn string_list_to_text(key: &str, list: &[String]) -> Vec<String> {
        std::iter::once(format!("{key}:"))
            .chain(list.iter().map(|item| format!(" - {item}")))
            .collect()
    }

    /// Writes the raw lines back to the file (no-op in memory) and re-reads it.
    fn commit(&mut self, lines: Vec<String>) -> io::Result<()> {
        match self.path.clone() {
            Some(path) => {
                fileio::write_lines(&path, &lines)?;
                self.load_config_file(&path)
            }
            None => {
                self.raw = filter(&lines);
                self.raw_unfiltered = lines;
                Ok(())
            }
        }
    }

    /// `YamlConfig.SetString`: replaces the first `key: ` line, removes it when `value` is
    /// `None`, or appends `key: value` at the end of the file when the key is missing.
    ///
    /// Difference from C#: removing a key that does not exist leaves the file alone (the C#
    /// appends an empty `key: ` line).
    pub fn set_string(&mut self, key: &str, value: Option<&str>) -> io::Result<()> {
        self.reload()?;
        let prefix = format!("{key}: ");
        let mut lines = self.raw_unfiltered.clone();
        match lines.iter().position(|l| l.starts_with(&prefix)) {
            Some(i) => match value {
                Some(v) => lines[i] = format!("{key}: {v}"),
                None => {
                    lines.remove(i);
                }
            },
            None => match value {
                Some(v) => lines.push(format!("{key}: {v}")),
                None => return Ok(()),
            },
        }
        self.commit(lines)
    }

    /// Finds the ` - ` item lines of `key` in the raw lines: returns the index of the `key:`
    /// line and the index where the list ends (first line after it that is neither an item
    /// nor a comment), as the C# writers scan it.
    fn list_bounds(&self, key: &str) -> Option<(usize, usize)> {
        let key_colon = format!("{key}:");
        let start = self
            .raw_unfiltered
            .iter()
            .position(|l| l.starts_with(&key_colon))?;
        let end = self.raw_unfiltered[start + 1..]
            .iter()
            .position(|l| !l.starts_with(" - ") && !l.starts_with('#'))
            .map_or(self.raw_unfiltered.len(), |p| start + 1 + p);
        Some((start, end))
    }

    /// Makes `key:` able to hold ` - ` items: an inline `key: []` (which the reader treats as
    /// empty whatever follows it) becomes `key:`. When the key is missing it is appended.
    /// Returns the list bounds.
    fn open_list(&self, lines: &mut Vec<String>, key: &str) -> (usize, usize) {
        let key_colon = format!("{key}:");
        if let Some((start, end)) = self.list_bounds(key) {
            if lines[start].trim_end().ends_with("[]") {
                lines[start] = key_colon;
            }
            return (start, end);
        }
        lines.push(key_colon);
        (lines.len() - 1, lines.len())
    }

    /// `YamlConfig.SetStringListItem`: replaces the item ` - value` of `key` with
    /// ` - new_value`, removes it when `new_value` is `None`, or inserts ` - new_value` at the
    /// end of the list when `value` is not in it.
    ///
    /// Difference from C#: when `key` does not exist it is created (the C# does nothing), and an
    /// inline `key: []` is opened up so the new item is readable.
    pub fn set_string_list_item(
        &mut self,
        key: &str,
        value: Option<&str>,
        new_value: Option<&str>,
    ) -> io::Result<()> {
        self.reload()?;
        let mut lines = self.raw_unfiltered.clone();
        let existing = self.list_bounds(key).and_then(|(start, end)| {
            let target = format!(" - {}", value?);
            (start + 1..end).find(|&i| lines[i] == target)
        });
        match (existing, new_value) {
            (Some(i), Some(new)) => lines[i] = format!(" - {new}"),
            (Some(i), None) => {
                lines.remove(i);
            }
            (None, Some(new)) if value.is_some() => {
                let (_, end) = self.open_list(&mut lines, key);
                lines.insert(end, format!(" - {new}"));
            }
            (None, _) => return Ok(()),
        }
        self.commit(lines)
    }

    /// `YamlConfig.SetStringDictionaryItem`: sets ` - subkey: value` in the `key` list,
    /// removes it when `value` is `None`, or inserts it at the end of the list.
    ///
    /// Differences from C#: removing a missing subkey leaves the file alone (the C# appends a
    /// stray ` - subkey: ` line at the end of the file), a missing `key` is created instead of
    /// appending a bare item at the end of the file, and an inline `key: []` is opened up.
    pub fn set_string_dictionary_item(
        &mut self,
        key: &str,
        subkey: &str,
        value: Option<&str>,
    ) -> io::Result<()> {
        self.reload()?;
        let mut lines = self.raw_unfiltered.clone();
        let item_prefix = format!(" - {subkey}: ");
        let existing = self.list_bounds(key).and_then(|(start, end)| {
            (start + 1..end).find(|&i| lines[i].starts_with(&item_prefix))
        });
        match (existing, value) {
            (Some(i), Some(v)) => lines[i] = format!("{item_prefix}{v}"),
            (Some(i), None) => {
                lines.remove(i);
            }
            (None, Some(v)) => {
                let (_, end) = self.open_list(&mut lines, key);
                lines.insert(end, format!("{item_prefix}{v}"));
            }
            (None, None) => return Ok(()),
        }
        self.commit(lines)
    }

    /// Keys whose value a typed getter failed to parse since the last load (the C# comments
    /// such lines out on the spot; see [`Self::comment_invalid_values`]).
    pub fn invalid_keys(&self) -> Vec<String> {
        let mut keys = Vec::new();
        for (key, _) in self.invalid.borrow().iter() {
            if !keys.contains(key) {
                keys.push(key.clone());
            }
        }
        keys
    }

    /// `YamlConfig.CommentInvalid`: prefixes every `key: ` line with `#INVALID {kind} - ` and,
    /// when validation is enabled, writes the file.
    pub fn comment_invalid(&mut self, key: &str, kind: &str) -> io::Result<()> {
        let prefix = format!("{key}: ");
        for line in &mut self.raw_unfiltered {
            if line.starts_with(&prefix) {
                *line = format!("#INVALID {kind} - {line}");
            }
        }
        match (&self.path, self.validate) {
            (Some(path), true) => fileio::write_lines(path, &self.raw_unfiltered),
            _ => Ok(()),
        }
    }

    /// Applies [`Self::comment_invalid`] to every value a getter failed to parse since the last
    /// load, as the C# getters do on the spot. Returns the keys that were commented out.
    pub fn comment_invalid_values(&mut self) -> io::Result<Vec<String>> {
        let invalid = std::mem::take(&mut *self.invalid.borrow_mut());
        let mut keys = Vec::new();
        for (key, kind) in invalid {
            if !keys.contains(&key) {
                self.comment_invalid(&key, kind)?;
                keys.push(key);
            }
        }
        Ok(keys)
    }
}

/// `YamlConfig.RemoveInvalid`: comments out lines that are not comments, list items or
/// `key: value` lines.
fn remove_invalid(path: &Path) -> io::Result<()> {
    let mut lines = fileio::read_lines(path)?;
    let mut changed = false;
    for line in &mut lines {
        if !line.starts_with('#')
            && !line.starts_with(" -")
            && !line.contains(':')
            && !line.replace(' ', "").is_empty()
        {
            *line = format!("#INVALID - {line}");
            changed = true;
        }
    }
    if changed {
        fileio::write_lines(path, &lines)?;
    }
    Ok(())
}

/// `YamlConfig.Write`: appends a block of lines under a validator header.
fn append_validator_block(path: &Path, lines: &[String]) -> io::Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    let stamp = time::format_time("yyyy/MM/dd HH:mm:ss", &time::local_now());
    let newline = fileio::NEWLINE;
    fileio::append_string(
        path,
        &format!(
            "{newline}{newline}#ADDED BY CONFIG VALIDATOR - {stamp} Game version: {GAME_VERSION}{newline}{}",
            lines.join(newline)
        ),
    )
}

/// `YamlConfig.AddMissingRoleVars`: appends `{group}_{var}: default` for every group in
/// `Roles` that lacks one of [`ROLE_VARS`].
fn add_missing_role_vars(path: &Path) -> io::Result<()> {
    let lines = fileio::read_lines(path)?;
    let text = fileio::read_text(path)?;
    let mut missing = Vec::new();
    for role in file_string_list(&lines, "Roles") {
        for var in ROLE_VARS {
            if !text.contains(&format!("{role}_{var}:")) {
                missing.push(format!("{role}_{var}: default"));
            }
        }
    }
    append_validator_block(path, &missing)
}

/// `YamlConfig.AddMissingPerms`: when `Permissions` does not list every `PlayerPermissions`
/// member, inserts ` - {name}: []` for the missing ones right after each `Permissions:` line.
fn add_missing_perms(path: &Path) -> io::Result<()> {
    let mut lines = fileio::read_lines(path)?;
    let present = file_string_list(&lines, "Permissions");
    if present.len() == PERMISSION_NAMES.len() {
        return Ok(());
    }
    let missing: Vec<String> = PERMISSION_NAMES
        .iter()
        .filter(|(_, name)| !present.iter().any(|p| p.starts_with(name)))
        .map(|(_, name)| format!(" - {name}: []"))
        .collect();
    let mut i = 0;
    while i < lines.len() {
        if lines[i] == "Permissions:" {
            for (j, item) in missing.iter().enumerate() {
                lines.insert(i + 1 + j, item.clone());
            }
            i += missing.len();
        }
        i += 1;
    }
    fileio::write_lines(path, &lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fileio::test_dir::TestDir;

    const SAMPLE: &str = "\
# comment
name: My Server
flag: TRUE
dflt: Default
number: 1,000
fraction: 2.0
bad: 1.5
float: 0,5
empty:
inline: [a, b,  c]
none: []
list:
 - one
# inside
 - two
after: x
padded:
 - x   
dict:
 - a: 1
 - b: 2
 - a: 3
 - nocolon
";

    #[test]
    fn scalar_getters() {
        let c = YamlConfig::from_text(SAMPLE);
        assert_eq!(c.get_string("name", "x"), "My Server");
        assert_eq!(c.get_string("missing", "x"), "x");
        assert_eq!(c.get_string("dflt", "x"), "Default");
        assert!(c.get_bool("flag", false));
        // Typed getters lowercase first, so "Default" counts as default.
        assert_eq!(c.get_int("dflt", 7), 7);
        assert_eq!(c.get_int("number", 0), 1000);
        assert_eq!(c.get_int("fraction", 0), 2);
        assert_eq!(c.get_int("bad", 9), 9);
        assert!((c.get_float("float", 0.0) - 0.5).abs() < 1e-6);
        // `empty:` has no space after the colon, so it has no string value.
        assert_eq!(c.get_raw_string("empty"), "default");
        assert_eq!(c.get_byte("number", 3), 3);
        assert_eq!(c.invalid.borrow().len(), 2);
    }

    #[test]
    fn number_styles_any() {
        assert_eq!(parse_integer_any::<i32>(" -12 "), Some(-12));
        assert_eq!(parse_integer_any::<i32>("12-"), Some(-12));
        assert_eq!(parse_integer_any::<i32>("(12)"), Some(-12));
        assert_eq!(parse_integer_any::<i32>("1e3"), Some(1000));
        assert_eq!(parse_integer_any::<i32>("1.50e1"), Some(15));
        assert_eq!(parse_integer_any::<u8>("256"), None);
        assert_eq!(parse_integer_any::<u8>("-1"), None);
        assert_eq!(parse_integer_any::<i32>("abc"), None);
        assert_eq!(parse_integer_any::<i32>(""), None);
        assert_eq!(parse_float_any::<f64>("1e-2"), Some(0.01));
        assert_eq!(parse_float_any::<f64>(".5"), Some(0.5));
        assert_eq!(parse_float_any::<f64>("-infinity"), Some(f64::NEG_INFINITY));
        assert_eq!(parse_float_any::<f64>("1.0.0"), None);
    }

    #[test]
    fn lists_and_dictionaries() {
        let c = YamlConfig::from_text(SAMPLE);
        assert_eq!(c.get_string_list("inline"), ["a", "b", " c"]);
        assert!(c.get_string_list("none").is_empty());
        assert_eq!(c.get_string_list("list"), ["one", "two"]);
        assert_eq!(c.get_string_list("padded"), ["x"]);
        assert!(c.is_list("list"));
        assert!(!c.is_list("inline"));
        assert_eq!(
            c.get_string_dictionary("dict"),
            [
                ("a".to_owned(), "1".to_owned()),
                ("b".to_owned(), "2".to_owned())
            ]
        );
        assert!(c.get_string_list("missing").is_empty());
        assert_eq!(
            parse_comma_separated_string("[]"),
            Some(vec![String::new()])
        );
        assert_eq!(parse_comma_separated_string("a, b"), None);
    }

    #[test]
    fn prefix_ending_in_brackets_stops_search() {
        // C# quirk: `listx: []` starts with `list` and ends with `[]`, which ends the search.
        let c = YamlConfig::from_text("listx: []\nlist:\n - a\n");
        assert!(c.get_string_list("list").is_empty());
    }

    #[test]
    fn writers_keep_layout() {
        let dir = TestDir::new("yaml-writers");
        let path = dir.join("config_gameplay.txt");
        fileio::write_string(&path, SAMPLE).unwrap();
        let mut c = YamlConfig::load(&path).unwrap();
        c.set_string("name", Some("Other")).unwrap();
        c.set_string("added", Some("1")).unwrap();
        c.set_string("after", None).unwrap();
        c.set_string("nothing", None).unwrap();
        assert_eq!(c.get_string("name", ""), "Other");
        assert_eq!(c.get_int("added", 0), 1);
        assert_eq!(c.try_get_string("after"), None);
        assert_eq!(c.try_get_string("nothing"), None);

        c.set_string_list_item("list", Some("one"), Some("uno"))
            .unwrap();
        c.set_string_list_item("list", Some("zzz"), Some("three"))
            .unwrap();
        c.set_string_list_item("list", Some("two"), None).unwrap();
        assert_eq!(c.get_string_list("list"), ["uno", "three"]);

        c.set_string_dictionary_item("dict", "b", Some("20"))
            .unwrap();
        c.set_string_dictionary_item("dict", "c", Some("30"))
            .unwrap();
        c.set_string_dictionary_item("dict", "a", None).unwrap();
        c.set_string_dictionary_item("dict", "nope", None).unwrap();
        let dict = c.get_string_dictionary("dict");
        // The second ` - a: 3` was shadowed before and is now the visible one.
        assert!(dict.contains(&("b".to_owned(), "20".to_owned())));
        assert!(dict.contains(&("c".to_owned(), "30".to_owned())));
        assert!(dict.contains(&("a".to_owned(), "3".to_owned())));

        let reread = YamlConfig::load(&path).unwrap();
        assert_eq!(reread.raw_data_unfiltered()[0], "# comment");
        assert!(
            reread
                .raw_data_unfiltered()
                .contains(&"# inside".to_owned())
        );
        assert_eq!(reread.get_string_dictionary("dict"), dict);
    }

    #[test]
    fn dictionary_item_into_inline_empty_or_missing_list() {
        let mut c = YamlConfig::from_text("Members: []\nother: 1\n");
        c.set_string_dictionary_item("Members", "id@steam", Some("owner"))
            .unwrap();
        assert_eq!(
            c.get_string_dictionary("Members"),
            [("id@steam".to_owned(), "owner".to_owned())]
        );
        let mut c = YamlConfig::from_text("other: 1");
        c.set_string_dictionary_item("Members", "id@steam", Some("owner"))
            .unwrap();
        assert_eq!(c.get_string_dictionary("Members").len(), 1);
        assert_eq!(c.get_int("other", 0), 1);
    }

    #[test]
    fn validation_comments_invalid_lines() {
        let dir = TestDir::new("yaml-invalid");
        let path = dir.join("some.txt");
        fileio::write_string(&path, "good: 1\njunk line\n   \nnum: x\n").unwrap();
        let mut c = YamlConfig::load(&path).unwrap();
        assert_eq!(c.raw_data_unfiltered()[1], "#INVALID - junk line");
        assert_eq!(c.get_int("num", 4), 4);
        assert_eq!(c.comment_invalid_values().unwrap(), ["num"]);
        let lines = fileio::read_lines(&path).unwrap();
        assert_eq!(lines[3], "#INVALID INT - num: x");

        let mut unvalidated = YamlConfig::load_with(&path, false).unwrap();
        unvalidated.comment_invalid("good", "INT").unwrap();
        assert_eq!(fileio::read_lines(&path).unwrap()[0], "good: 1");
    }

    #[test]
    fn remote_admin_validation_adds_missing_keys() {
        let dir = TestDir::new("yaml-ra");
        let path = dir.join(REMOTE_ADMIN_FILE);
        fileio::write_string(
            &path,
            "g_badge: G\nRoles:\n - g\nPermissions:\n - Noclip: [g]\n",
        )
        .unwrap();
        let c = YamlConfig::load(&path).unwrap();
        assert_eq!(c.get_string("g_color", "x"), "x");
        assert!(c.try_get_string("g_kick_power").is_some());
        assert!(c.try_get_string("g_badge").is_some());
        let perms = c.get_string_dictionary("Permissions");
        assert_eq!(perms.len(), PERMISSION_NAMES.len());
        assert_eq!(
            perms[0],
            ("KickingAndShortTermBanning".to_owned(), "[]".to_owned())
        );
        assert!(perms.contains(&("Noclip".to_owned(), "[g]".to_owned())));
        let text = fileio::read_text(&path).unwrap();
        assert!(text.contains(&format!("Game version: {GAME_VERSION}{}", fileio::NEWLINE)));
        // A second load finds nothing to add.
        let before = fileio::read_text(&path).unwrap();
        YamlConfig::load(&path).unwrap();
        assert_eq!(fileio::read_text(&path).unwrap(), before);
    }
}
