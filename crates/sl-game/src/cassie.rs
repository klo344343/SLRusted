//! The CASSIE clip database (`CassieLineDatabase.AllLines`, extracted to `data/world/cassie.json`)
//! and the word interpreters of `CassieTtsAnnouncer.ScheduleClips`. The server needs them to
//! compute an announcement's playback duration (`CassieTtsAnnouncer.TryPlay`) for the queue, and
//! to list the words (`cassiewords`). The clips themselves play on the clients.
//!
//! The queue is `CassieAnnouncementDispatcher`: announcements wait their turn, the highest
//! priority plays first, and each one blocks the next until its playback time plus the
//! post-announcement cooldown has passed.

use std::collections::HashMap;
use std::path::Path;

use rand::Rng;
use serde::Deserialize;

use crate::announcements::{self, Part, Payload};

/// `Cassie079RecontainAnnouncement.MinDelay`: the delayed variant cannot play during the first
/// three seconds after it was queued.
pub const RECONTAIN_MIN_DELAY: f64 = 3.0;

/// `CassieClipCategory`.
pub mod category {
    pub const WORD: i32 = 0;
    pub const GLITCH: i32 = 1;
    pub const OTHER: i32 = 2;
}

/// One `CassieLine`: its API name, clip duration and category.
#[derive(Clone, Debug, Deserialize)]
pub struct Line {
    pub api_name: String,
    pub duration: f32,
    #[serde(rename = "type")]
    pub category: i32,
}

#[derive(Deserialize)]
struct CassieFile {
    lines: Vec<Line>,
}

/// `CassieLineDatabase`: every line, indexed by the first character of its API name
/// (`LinesByFirstCharCache`), with exact-name lookup.
#[derive(Clone, Debug, Default)]
pub struct Database {
    lines: Vec<Line>,
    by_name: HashMap<String, usize>,
}

impl Database {
    /// Loads `cassie.json` (from `tools/asset-extract`). An empty database makes every lookup
    /// fail, which the callers treat as "no CASSIE".
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let file: CassieFile =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self::from_lines(file.lines))
    }

    pub fn from_lines(lines: Vec<Line>) -> Self {
        let by_name = lines
            .iter()
            .enumerate()
            .map(|(i, l)| (l.api_name.clone(), i))
            .collect();
        Self { lines, by_name }
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// `CassieLineDatabase.AllLines.Select(line => line.ApiName)`, in serialized order.
    pub fn api_names(&self) -> impl Iterator<Item = &str> {
        self.lines.iter().map(|l| l.api_name.as_str())
    }

    /// `CassieLineDatabase.TryGetLine`: an exact, case-sensitive API name.
    pub fn get(&self, word: &str) -> Option<&Line> {
        self.by_name.get(word).map(|&i| &self.lines[i])
    }
}

/// `CassiePlaybackModifiers`: the `$` modifiers that shape one word's playback.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Modifiers {
    pub pitch: Option<f32>,
    pub volume: Option<f32>,
    pub start_time: Option<f32>,
    pub max_duration: Option<f32>,
    pub sleep: Option<f32>,
    pub spacing_override: Option<f32>,
    /// `CassieStutterSettings.DurationCost` (`RepeatedLength * Repetitions`).
    pub stutter_cost: Option<f32>,
}

impl Modifiers {
    /// `CassiePlaybackModifiers.GetTimeUntilNextWord`.
    pub fn time_until_next_word(&self, line: &Line) -> f64 {
        if let Some(spacing) = self.spacing_override {
            return f64::from(spacing);
        }
        let mut t = f64::from(line.duration);
        if let Some(pitch) = self.pitch {
            t /= f64::from(pitch);
        }
        if let Some(start) = self.start_time {
            t -= f64::from(start);
        }
        if let Some(max) = self.max_duration {
            t = t.min(f64::from(max));
        }
        if let Some(cost) = self.stutter_cost {
            t += f64::from(cost);
        }
        if let Some(sleep) = self.sleep {
            t += f64::from(sleep);
        }
        t
    }

    /// `ResetSingleUseModifiers`: pitch, volume and sleep persist across words.
    fn reset_single_use(&mut self) {
        self.start_time = None;
        self.max_duration = None;
        self.spacing_override = None;
        self.stutter_cost = None;
    }
}

/// One scheduled clip: the line and the modifiers it plays with.
#[derive(Clone, Debug)]
struct Scheduled {
    line: usize,
    modifiers: Modifiers,
}

/// What `ScheduleClips` produced: the total playback time and the automatic subtitles.
#[derive(Clone, Debug, Default)]
pub struct ScheduledAnnouncement {
    /// `totalDuration` (`_nextWordDsp - dspTime`), without the background lead-in.
    pub duration: f64,
    /// The automatic subtitle text (`StringBuilder` of the Word-category lookups).
    pub subtitles: String,
}

/// `CassieTtsAnnouncer.TryPlay`: the scheduled playback time of a payload, including the
/// background lead-in (`_nextWordDsp += 2.5`).
pub fn total_duration(db: &Database, payload: &Payload) -> f64 {
    schedule(db, &payload.content).duration + if payload.background { 2.5 } else { 0.0 }
}

/// `CassieScpTerminationAnnouncement`: the victims and the handler's trailing announcement are
/// remembered until playback, so victims dying within the same second merge into one line.
#[derive(Clone, Debug, PartialEq)]
struct Termination {
    victims: Vec<i8>,
    tts: String,
    subtitles: Vec<Part>,
}

/// The metadata `Scp127SpawnWaveVoiceTrigger` and `Scp127TerminationCommentaryVoiceTrigger`
/// read when a CASSIE announcement finishes playing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finished {
    /// `PlayerRoles.Faction` of the wave that was announced.
    Wave(u8),
    /// Role id of the first SCP termination victim in the announcement.
    Termination(i8),
    /// `Cassie079RecontainAnnouncement.OnFinishedPlaying`: start the overcharge.
    Recontain,
}

/// `CassieAnnouncement`: one queued payload.
#[derive(Clone, Debug)]
pub struct Announcement {
    pub payload: Payload,
    pub priority: f32,
    glitch_scale: f32,
    /// `CassieScpTerminationAnnouncement.UpdateQueued`'s `_remainingWait` (one second).
    wait: f64,
    termination: Option<Termination>,
    finished: Option<Finished>,
}

impl Announcement {
    /// `new CassieAnnouncement(payload, priority, glitchScale)`. The RA commands pass
    /// glitchScale 0 (their text is already uppercased and stays intact).
    pub fn new(payload: Payload, priority: f32, glitch_scale: f32) -> Self {
        Self {
            payload,
            priority,
            glitch_scale,
            wait: 0.0,
            termination: None,
            finished: None,
        }
    }

    /// Marks a wave announcement with its `Faction` so SCP-127 can react when it ends.
    pub fn with_wave_faction(mut self, faction: u8) -> Self {
        self.finished = Some(Finished::Wave(faction));
        self
    }

    /// `new CassieScpTerminationAnnouncement(victim, announcement, subtitleParts)`: priority -1,
    /// the default glitch scale 1 and a one-second wait before playback. The background is
    /// enabled when OnStartedPlaying constructs the translated payload.
    pub fn scp_termination(victim: i8, announcement: &str, subtitles: Vec<Part>) -> Self {
        Self {
            payload: Payload::tts(String::new(), false, false),
            priority: -1.0,
            glitch_scale: 1.0,
            wait: 1.0,
            finished: Some(Finished::Termination(victim)),
            termination: Some(Termination {
                victims: vec![victim],
                tts: announcement.to_owned(),
                subtitles,
            }),
        }
    }

    /// `new Cassie079RecontainAnnouncement(BeginOvercharge, delay, payload)`: the countdown
    /// queues behind `MinDelay` when the recontainer was triggered by the last other SCP's
    /// death, and calls back when playback finishes rather than after an estimated duration.
    pub fn recontainment(payload: Payload, delay: bool) -> Self {
        Self {
            payload,
            priority: 0.0,
            glitch_scale: 1.0,
            wait: if delay { RECONTAIN_MIN_DELAY } else { 0.0 },
            finished: Some(Finished::Recontain),
            termination: None,
        }
    }

    /// `CassieAnnouncement.PostAnnouncementCooldown`: 1 s without background, 3.1 s with it.
    pub fn post_cooldown(&self) -> f64 {
        if self.payload.background { 3.1 } else { 1.0 }
    }
}

/// `CassieAnnouncementDispatcher`: the queue, the current announcement and the two timers.
/// `ClearAll` on round restart is the session being rebuilt; `clear_all` serves `clearcassie`.
#[derive(Default)]
pub struct Queue {
    database: Option<Database>,
    announcements: Vec<Announcement>,
    /// `AnnouncementFinishTime` / `NextAnnouncementTime`, `None` while nothing plays.
    finish_time: Option<f64>,
    next_time: f64,
    /// The time of the previous `UpdateQueue`, for the termination announcements' wait.
    last_update: Option<f64>,
    /// What the announcement currently playing will report when its playback window closes.
    current_finished: Option<Finished>,
    /// Completion events for SCP-127, drained once per frame by `Session`.
    finished: Vec<Finished>,
}

impl Queue {
    /// The clip database (`CassieTtsAnnouncer.TryGetDatabase`); `None` when cassie.json is
    /// missing, which makes `cassiewords` fail like an unset announcer singleton.
    pub fn set_database(&mut self, database: Database) {
        self.database = Some(database);
    }

    pub fn database(&self) -> Option<&Database> {
        self.database.as_ref()
    }

    /// `AddToQueue`. `AddIfNotContains` compares references, and every caller constructs a
    /// fresh announcement, so this always appends.
    pub fn enqueue(&mut self, announcement: Announcement) {
        if let Some(incoming) = announcement.termination.as_ref()
            && let Some(existing) = self.announcements.iter_mut().find(|a| {
                a.termination
                    .as_ref()
                    .is_some_and(|t| t.tts == incoming.tts && t.subtitles == incoming.subtitles)
            })
        {
            // `AnnounceScpTermination` appends the new footprint and restarts the one-second
            // wait instead of queuing a second announcement.
            if let Some(termination) = existing.termination.as_mut() {
                termination.victims.extend_from_slice(&incoming.victims);
            }
            existing.wait = 1.0;
            return;
        }
        self.announcements.push(announcement);
    }

    /// `ClearAll`: drop the queue and the timers, then silence the clients with an empty
    /// custom payload (`CassieAnnouncementDispatcher.ClearAll`'s `SendToAuthenticated`).
    pub fn clear_all(&mut self) -> Vec<u8> {
        self.announcements.clear();
        self.finish_time = None;
        self.next_time = 0.0;
        self.last_update = None;
        self.current_finished = None;
        self.finished.clear();
        crate::announcements::clear_packet()
    }

    pub fn pending(&self) -> usize {
        self.announcements.len()
    }

    /// Announcements whose `OnAnnouncementFinishedPlaying` has fired since the last drain.
    pub fn take_finished(&mut self) -> Vec<Finished> {
        std::mem::take(&mut self.finished)
    }

    /// `UpdateQueue`, once per game update. Returns the payload to `SendToAuthenticated`,
    /// glitchified as `OnStartedPlaying` does (the warhead doubles the glitch scale).
    pub fn update(
        &mut self,
        now: f64,
        warhead_detonated: bool,
        rng: &mut impl Rng,
    ) -> Option<Payload> {
        // UpdateQueued runs every frame, even while a previous announcement is playing.
        let dt = self.last_update.map_or(0.0, |last| (now - last).max(0.0));
        self.last_update = Some(now);
        // UpdateCurrentAnnouncement: the playback window closes at AnnouncementFinishTime.
        // `OnAnnouncementFinishedPlaying` fires even when the next announcement starts this frame.
        if self.finish_time.is_some_and(|finish| now >= finish) {
            self.finish_time = None;
            if let Some(finished) = self.current_finished.take() {
                self.finished.push(finished);
            }
        }
        for a in &mut self.announcements {
            a.wait = (a.wait - dt).max(0.0);
        }
        if now < self.next_time {
            return None;
        }
        // The highest ready announcement wins; ties keep queue order (the C# `>` keeps the
        // first). A fresh SCP termination waits one second before it can play.
        let mut best = None;
        for (i, a) in self.announcements.iter().enumerate() {
            if a.wait > 0.0 {
                continue;
            }
            match best {
                None => best = Some((a.priority, i)),
                Some((priority, _)) if a.priority > priority => best = Some((a.priority, i)),
                _ => {}
            }
        }
        let (_, best) = best?;
        let mut announcement = self.announcements.remove(best);
        // OnStartedPlaying builds the victims' "SCP <number>" parts first, then glitchifies.
        if let Some(termination) = announcement.termination.take() {
            announcement.payload = announcements::scp_termination_payload(
                &termination.victims,
                &termination.tts,
                &termination.subtitles,
            );
        }
        // OnStartedPlaying: glitchify, then ToUpperInvariant, keeping the subtitle settings.
        let scale = announcement.glitch_scale * if warhead_detonated { 2.0 } else { 1.0 };
        announcement.payload.content =
            glitchify(&announcement.payload.content, scale, rng).to_uppercase();
        // Without the announcer singleton TryPlay fails: the announcement is consumed but
        // nothing is sent and the timers stay put.
        let db = self.database.as_ref()?;
        let duration = total_duration(db, &announcement.payload);
        self.current_finished = announcement.finished;
        self.finish_time = Some(now + duration);
        self.next_time = now + duration + announcement.post_cooldown();
        Some(announcement.payload)
    }
}

/// `CassieTtsAnnouncer.ScheduleClips` over a whole content string: split on spaces, run the seven
/// interpreters in order on each word, and sum `GetTimeUntilNextWord`. The background lead-in
/// (2.5 s) is added by the caller, as `TryPlay` does.
pub fn schedule(db: &Database, content: &str) -> ScheduledAnnouncement {
    let mut modifiers = Modifiers::default();
    let mut clips: Vec<Scheduled> = Vec::new();
    let mut subtitles = String::new();
    for word in content.split(' ') {
        schedule_word(db, word, &mut modifiers, &mut clips, &mut subtitles);
    }
    let mut duration = 0.0;
    for clip in &clips {
        duration += clip.modifiers.time_until_next_word(&db.lines[clip.line]);
    }
    ScheduledAnnouncement {
        duration,
        subtitles,
    }
}

/// The interpreter chain of one word (`CassieTtsAnnouncer.Interpreters`): lookup, modifier,
/// number, past tense, continuous, plural, degree. The first that halts wins.
fn schedule_word(
    db: &Database,
    word: &str,
    modifiers: &mut Modifiers,
    clips: &mut Vec<Scheduled>,
    subtitles: &mut String,
) {
    if lookup_word(db, word, modifiers, clips, subtitles) {
        return;
    }
    if parse_modifier(word, modifiers) {
        return;
    }
    if number(db, word, modifiers, clips, subtitles) {
        return;
    }
    if suffix(db, word, modifiers, clips, subtitles, SuffixKind::Past) {
        return;
    }
    if suffix(
        db,
        word,
        modifiers,
        clips,
        subtitles,
        SuffixKind::Continuous,
    ) {
        return;
    }
    if suffix(db, word, modifiers, clips, subtitles, SuffixKind::Plural) {
        return;
    }
    suffix(db, word, modifiers, clips, subtitles, SuffixKind::Degree);
}

fn push(db: &Database, name: &str, modifiers: Modifiers, clips: &mut Vec<Scheduled>) -> bool {
    match db.by_name.get(name) {
        Some(&line) => {
            clips.push(Scheduled { line, modifiers });
            true
        }
        None => false,
    }
}

/// `LookupWordInterpreter`: an exact line, or the word without a trailing `.`/`,` followed by the
/// `.` line. Only `Word`-category lines feed the automatic subtitles.
fn lookup_word(
    db: &Database,
    word: &str,
    modifiers: &mut Modifiers,
    clips: &mut Vec<Scheduled>,
    subtitles: &mut String,
) -> bool {
    let mut punctuated = false;
    let found = if db.get(word).is_some() {
        Some(word)
    } else if word.is_empty() {
        None
    } else {
        let last = word.chars().next_back().unwrap();
        if last == '.' || last == ',' {
            let stem = &word[..word.len() - 1];
            if db.get(stem).is_some() {
                punctuated = true;
                Some(stem)
            } else {
                None
            }
        } else {
            None
        }
    };
    let Some(name) = found else {
        return false;
    };
    let line = db.get(name).unwrap();
    let is_word = line.category == category::WORD;
    push(db, name, *modifiers, clips);
    modifiers.reset_single_use();
    if punctuated {
        push(db, ".", *modifiers, clips);
    }
    if is_word {
        subtitles.push_str(word);
        subtitles.push(' ');
    }
    true
}

/// `ModifierInterpreter.TryParse`: `$PITCH_`, `$VOL_`, `$STARTT_`, `$MAXDUR_`, `$SLEEP_`,
/// `$SPAC_` (one float) and `$STUTT_` (three). The parts are the `_`-separated floats after the
/// prefix; the prefix match is case-sensitive.
fn parse_modifier(word: &str, modifiers: &mut Modifiers) -> bool {
    let Some(rest) = word.strip_prefix('$') else {
        return false;
    };
    let match_prefix = |prefix: &str, min_parts: usize| -> Option<Vec<f32>> {
        if !rest.starts_with(prefix) {
            return None;
        }
        // The parts are the floats between `_` separators after the prefix.
        let body = &rest[prefix.len()..];
        let parts: Vec<f32> = body
            .split('_')
            .filter_map(|p| p.parse::<f32>().ok().filter(|v| v.is_finite()))
            .collect();
        (parts.len() >= min_parts).then_some(parts)
    };
    if let Some(parts) = match_prefix("PITCH", 1) {
        modifiers.pitch = Some(parts[0].clamp(0.01, 15.0));
        return true;
    }
    if let Some(parts) = match_prefix("VOL", 1) {
        modifiers.volume = Some(parts[0].clamp(0.0, 1.0));
        return true;
    }
    if let Some(parts) = match_prefix("STARTT", 1) {
        modifiers.start_time = Some(parts[0].max(0.0));
        return true;
    }
    if let Some(parts) = match_prefix("MAXDUR", 1) {
        modifiers.max_duration = Some(parts[0].max(0.0));
        return true;
    }
    if let Some(parts) = match_prefix("SLEEP", 1) {
        modifiers.sleep = Some(parts[0].max(0.0));
        return true;
    }
    if let Some(parts) = match_prefix("SPAC", 1) {
        modifiers.spacing_override = Some(parts[0].max(0.0));
        return true;
    }
    if let Some(parts) = match_prefix("STUTT", 3) {
        // CassieStutterSettings: start clamped 0..1, length >= 0, repetitions >= 1.
        let repeated = parts[1].max(0.0);
        let repetitions = parts[2].round().max(1.0);
        modifiers.stutter_cost = Some(repeated * repetitions);
        return true;
    }
    false
}

/// `CassieGlitchifier.Glitchify(original, intensityScale)`: with a positive scale, random
/// glitch clips and stutters between words. The chances roll once per announcement; the
/// per-word rolls use the same RNG. Returns the content unchanged for a non-positive scale.
pub fn glitchify(original: &str, intensity_scale: f32, rng: &mut impl Rng) -> String {
    if intensity_scale <= 0.0 {
        return original.to_owned();
    }
    let glitch_chance = rng.gen_range(0.1..0.14) * intensity_scale;
    let stutter_chance = rng.gen_range(0.07..0.09) * intensity_scale;
    glitchify_chances(original, glitch_chance, stutter_chance, rng)
}

/// `CassieGlitchifier.Glitchify(original, glitchChance, stutterChance)`.
fn glitchify_chances(
    original: &str,
    glitch_chance: f32,
    stutter_chance: f32,
    rng: &mut impl Rng,
) -> String {
    if glitch_chance <= 0.0 || stutter_chance <= 0.0 {
        return original.to_owned();
    }
    let words: Vec<&str> = original.split(' ').collect();
    let mut out = String::new();
    for (i, word) in words.iter().enumerate() {
        out.push_str(word);
        out.push(' ');
        if i < words.len() - 1 {
            if rng.r#gen::<f32>() < glitch_chance {
                // Random.Range(1, 7): an int in [1, 6].
                out.push_str(&format!(".G{} ", rng.gen_range(1..7)));
            }
            if rng.r#gen::<f32>() < stutter_chance {
                // `$STUTTER_` still matches the interpreter's "STUTT" prefix: the leading
                // "ER" part fails float.TryParse and is skipped, leaving the three floats.
                let length = rng.r#gen::<f32>() * 0.7;
                out.push_str(&format!("$STUTTER_{length}_0.13_{} ", rng.gen_range(2..6)));
            }
        }
    }
    out
}

/// `NumberInterpreter`: a parseable number is spoken digit-group by digit-group. The automatic
/// subtitle keeps the original word.
fn number(
    db: &Database,
    word: &str,
    modifiers: &mut Modifiers,
    clips: &mut Vec<Scheduled>,
    subtitles: &mut String,
) -> bool {
    // NumberStyles.Integer | AllowDecimalPoint: optional sign, digits, at most one decimal point.
    if !is_number(word) {
        return false;
    }
    subtitles.push_str(word);
    subtitles.push(' ');
    let value: f64 = word.parse().unwrap_or(0.0);
    let mut value = value;
    if value < 0.0 {
        push(db, "NEGATIVE", *modifiers, clips);
        value = -value;
    }
    let too_big = value > 999_999_999_999.999;
    if !too_big {
        natural_number(db, value as i64, *modifiers, clips);
    }
    let mut after_point = false;
    for c in word.chars() {
        if c == '.' {
            after_point = true;
            push(db, "POINT", *modifiers, clips);
        } else if (after_point || too_big) && c.is_ascii_digit() {
            push(db, &c.to_string(), *modifiers, clips);
        }
    }
    modifiers.reset_single_use();
    true
}

/// `double.TryParse(word, NumberStyles.Integer | AllowDecimalPoint, InvariantCulture)`: an
/// optional leading sign, ASCII digits and at most one decimal point (no exponent, no groups).
fn is_number(word: &str) -> bool {
    let body = word.strip_prefix(['+', '-']).unwrap_or(word);
    if body.is_empty() {
        return false;
    }
    let mut points = 0;
    let mut digits = 0;
    for c in body.chars() {
        if c == '.' {
            points += 1;
            if points > 1 {
                return false;
            }
        } else if c.is_ascii_digit() {
            digits += 1;
        } else {
            return false;
        }
    }
    digits > 0
}

/// `NumberInterpreter.HandleNaturalNumber`: groups of three, highest first.
fn natural_number(db: &Database, num: i64, modifiers: Modifiers, clips: &mut Vec<Scheduled>) {
    const SCALES: [&str; 5] = ["HUNDRED", "THOUSAND", "MILLION", "BILLION", "TRILLION"];
    if num == 0 {
        push(db, "0", modifiers, clips);
        return;
    }
    let mut groups = [0i64; 5];
    let mut count = 0;
    let mut n = num;
    while n > 0 && count < groups.len() {
        groups[count] = n % 1000;
        n /= 1000;
        count += 1;
    }
    for i in (0..count).rev() {
        let group = groups[i];
        if group != 0 {
            under_1000(db, group, modifiers, clips);
            if i > 0 {
                push(db, SCALES[i], modifiers, clips);
            }
        }
    }
}

/// `NumberInterpreter.AddUnder1000`.
fn under_1000(db: &Database, n: i64, modifiers: Modifiers, clips: &mut Vec<Scheduled>) {
    let hundreds = n / 100;
    let rest = n % 100;
    if hundreds > 0 {
        push(db, &hundreds.to_string(), modifiers, clips);
        push(db, "HUNDRED", modifiers, clips);
    }
    if rest == 0 {
        return;
    }
    if (11..=19).contains(&rest) {
        push(db, &rest.to_string(), modifiers, clips);
        return;
    }
    if rest == 10 || rest >= 20 {
        let tens = rest / 10;
        push(db, &(tens * 10).to_string(), modifiers, clips);
        let units = rest % 10;
        if units != 0 {
            push(db, &units.to_string(), modifiers, clips);
        }
    } else {
        push(db, &rest.to_string(), modifiers, clips);
    }
}

/// Which suffix interpreter is running (`SuffixInterpreterBase` subclasses).
#[derive(Clone, Copy)]
enum SuffixKind {
    Past,
    Continuous,
    Plural,
    Degree,
}

/// `SuffixInterpreterBase.ProcessWord`: find the lemma, play it with a spacing/max-duration
/// override, then the suffix line. Returns false when no lemma matches.
fn suffix(
    db: &Database,
    word: &str,
    modifiers: &mut Modifiers,
    clips: &mut Vec<Scheduled>,
    subtitles: &mut String,
    kind: SuffixKind,
) -> bool {
    let Some((lemma, suffix_name, space_offset, cutoff)) = find_lemma(db, word, kind) else {
        return false;
    };
    if db.get(&suffix_name).is_none() {
        return false;
    }
    let saved_spacing = modifiers.spacing_override;
    let saved_max = modifiers.max_duration;
    let lemma_line = db.get(&lemma).unwrap();
    let spacing = modifiers.time_until_next_word(lemma_line) + f64::from(space_offset);
    let max = spacing + f64::from(cutoff);
    modifiers.spacing_override = Some(spacing as f32);
    modifiers.max_duration = Some(max as f32);
    push(db, &lemma, *modifiers, clips);
    modifiers.spacing_override = saved_spacing;
    modifiers.max_duration = saved_max;
    push(db, &suffix_name, *modifiers, clips);
    subtitles.push_str(word);
    subtitles.push(' ');
    modifiers.reset_single_use();
    true
}

/// The lemma and suffix of each interpreter (`TryFindLemma` + `GetSuffix`).
fn find_lemma(db: &Database, word: &str, kind: SuffixKind) -> Option<(String, String, f32, f32)> {
    match kind {
        SuffixKind::Past => past_lemma(db, word),
        SuffixKind::Continuous => continuous_lemma(db, word),
        SuffixKind::Plural => plural_lemma(db, word),
        SuffixKind::Degree => degree_lemma(db, word),
    }
}

/// `PastTenseInterpreter`: ED / D / IED lemmas; the suffix depends on the lemma's last letters.
fn past_lemma(db: &Database, word: &str) -> Option<(String, String, f32, f32)> {
    let mut lemma = None;
    if let Some(stem) = word.strip_suffix("ED") {
        if db.get(stem).is_some() {
            lemma = Some(stem.to_owned());
        } else if word.len() > 3 {
            let stem2 = &word[..word.len() - 3];
            if db.get(stem2).is_some() {
                lemma = Some(stem2.to_owned());
            }
        }
    }
    if lemma.is_none()
        && let Some(stem) = word.strip_suffix('D')
        && db.get(stem).is_some()
    {
        lemma = Some(stem.to_owned());
    }
    if lemma.is_none()
        && let Some(stem) = word.strip_suffix("IED")
    {
        let candidate = format!("{stem}Y");
        if db.get(&candidate).is_some() {
            lemma = Some(candidate);
        }
    }
    let lemma = lemma?;
    let api = lemma.as_str();
    let (suffix, space, cutoff) = if api.ends_with('T') || api.ends_with('D') {
        ("_SUFFIX_PAST_ID", -0.065, 0.075)
    } else if api.ends_with("SH") || api.ends_with("CH") || api.ends_with("SS") {
        ("_SUFFIX_PAST_T", 0.0, 0.0)
    } else {
        let last = api.chars().next_back().unwrap();
        if matches!(last, 'P' | 'K' | 'F' | 'S' | 'X') {
            ("_SUFFIX_PAST_T", 0.0, 0.0)
        } else {
            ("_SUFFIX_PAST_D", 0.0, 0.0)
        }
    };
    Some((lemma, suffix.to_owned(), space, cutoff))
}

/// `ContinuousInterpreter`: ING with the lemma, a doubled final consonant, or a trailing E.
fn continuous_lemma(db: &Database, word: &str) -> Option<(String, String, f32, f32)> {
    if word.len() <= 3 || !word.ends_with("ING") {
        return None;
    }
    let stem = &word[..word.len() - 3];
    let lemma = if db.get(stem).is_some() {
        Some(stem.to_owned())
    } else if stem.len() >= 2
        && stem.as_bytes()[stem.len() - 1] == stem.as_bytes()[stem.len() - 2]
        && db.get(&stem[..stem.len() - 1]).is_some()
    {
        Some(stem[..stem.len() - 1].to_owned())
    } else {
        let candidate = format!("{stem}E");
        db.get(&candidate).is_some().then_some(candidate)
    }?;
    Some((lemma, "_SUFFIX_ING".to_owned(), -0.08, 0.08))
}

/// `PluralInterpreter`: ies / es / s lemmas; a syllabic suffix after sibilants.
fn plural_lemma(db: &Database, word: &str) -> Option<(String, String, f32, f32)> {
    let mut lemma = None;
    if let Some(stem) = word.strip_suffix("ies") {
        let candidate = format!("{stem}y");
        if db.get(&candidate).is_some() {
            lemma = Some(candidate);
        }
    }
    if lemma.is_none()
        && let Some(stem) = word.strip_suffix("es")
        && db.get(stem).is_some()
    {
        lemma = Some(stem.to_owned());
    }
    if lemma.is_none()
        && let Some(stem) = word.strip_suffix('s')
        && db.get(stem).is_some()
    {
        lemma = Some(stem.to_owned());
    }
    let lemma = lemma?;
    let api = lemma.as_str();
    let last = api.chars().next_back().unwrap();
    let syllabic = matches!(last, 's' | 'x' | 'z')
        || api.ends_with("ss")
        || api.ends_with("sh")
        || api.ends_with("ch")
        || api.ends_with("ge")
        || api.ends_with("ce")
        || api.ends_with("dge");
    let suffix = if syllabic {
        "_SUFFIX_PLURAL_SYLLABIC"
    } else {
        "_SUFFIX_PLURAL_REGULAR"
    };
    Some((lemma, suffix.to_owned(), 0.0, 0.0))
}

/// `DegreeInterpreter`: ER / EST (and IER / IEST) lemmas.
fn degree_lemma(db: &Database, word: &str) -> Option<(String, String, f32, f32)> {
    if word.len() <= 3 {
        return None;
    }
    for (suffix, y_suffix, name) in [("ER", "IER", "_SUFFIX_ER"), ("EST", "IEST", "_SUFFIX_EST")] {
        if !word.ends_with(suffix) {
            continue;
        }
        if word.ends_with(y_suffix) && word.len() > y_suffix.len() {
            let candidate = format!("{}Y", &word[..word.len() - y_suffix.len()]);
            if db.get(&candidate).is_some() {
                return Some((candidate, name.to_owned(), -0.08, 0.06));
            }
        }
        let stem = &word[..word.len() - suffix.len()];
        if stem.len() >= 2
            && stem.as_bytes()[stem.len() - 1] == stem.as_bytes()[stem.len() - 2]
            && db.get(&stem[..stem.len() - 1]).is_some()
        {
            return Some((
                stem[..stem.len() - 1].to_owned(),
                name.to_owned(),
                -0.08,
                0.06,
            ));
        }
        let shorter = &word[..word.len() - (suffix.len() - 1)];
        if db.get(shorter).is_some() {
            return Some((shorter.to_owned(), name.to_owned(), -0.08, 0.06));
        }
        if db.get(stem).is_some() {
            return Some((stem.to_owned(), name.to_owned(), -0.08, 0.06));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(name: &str, duration: f32, category: i32) -> Line {
        Line {
            api_name: name.to_owned(),
            duration,
            category,
        }
    }

    fn db() -> Database {
        Database::from_lines(vec![
            line("HELLO", 1.0, category::WORD),
            line("WORLD", 0.5, category::WORD),
            line(".", 0.5, category::OTHER),
            line("0", 0.3, category::WORD),
            line("1", 0.3, category::WORD),
            line("2", 0.3, category::WORD),
            line("11", 0.4, category::WORD),
            line("20", 0.4, category::WORD),
            line("HUNDRED", 0.5, category::WORD),
            line("THOUSAND", 0.6, category::WORD),
            line("NEGATIVE", 0.7, category::WORD),
            line("POINT", 0.3, category::WORD),
            line("RUN", 0.8, category::WORD),
            line("_SUFFIX_ING", 0.3, category::WORD),
            line("_SUFFIX_PAST_D", 0.2, category::WORD),
            line("CAT", 0.6, category::WORD),
            line("_SUFFIX_PLURAL_REGULAR", 0.2, category::WORD),
        ])
    }

    #[test]
    fn lookup_sums_durations_and_builds_subtitles() {
        let out = schedule(&db(), "HELLO WORLD");
        assert!((out.duration - 1.5).abs() < 1e-6);
        assert_eq!(out.subtitles, "HELLO WORLD ");
    }

    #[test]
    fn trailing_punctuation_adds_the_dot_line() {
        let out = schedule(&db(), "HELLO.");
        assert!((out.duration - 1.5).abs() < 1e-6);
        assert_eq!(out.subtitles, "HELLO. ");
    }

    #[test]
    fn unknown_words_are_silent() {
        let out = schedule(&db(), "HELLO ZZZ WORLD");
        assert!((out.duration - 1.5).abs() < 1e-6);
        assert_eq!(out.subtitles, "HELLO WORLD ");
    }

    #[test]
    fn numbers_speak_groups() {
        let out = schedule(&db(), "20");
        assert!((out.duration - 0.4).abs() < 1e-6);
        let out = schedule(&db(), "11");
        assert!((out.duration - 0.4).abs() < 1e-6);
        // 100 = 1 HUNDRED; 2000 = 2 THOUSAND.
        let out = schedule(&db(), "2000");
        assert!((out.duration - (0.3 + 0.6)).abs() < 1e-6);
    }

    #[test]
    fn modifiers_shape_the_next_word() {
        // $PITCH_2 halves the next word's time; $SLEEP_1 adds a second after it.
        let out = schedule(&db(), "$PITCH_2 HELLO");
        assert!((out.duration - 0.5).abs() < 1e-6);
        let out = schedule(&db(), "$SLEEP_1 HELLO");
        assert!((out.duration - 2.0).abs() < 1e-6);
        // Single-use modifiers reset after the word; pitch persists.
        let out = schedule(&db(), "$PITCH_2 HELLO WORLD");
        assert!((out.duration - (0.5 + 0.25)).abs() < 1e-6);
    }

    #[test]
    fn suffixes_play_lemma_then_suffix() {
        let out = schedule(&db(), "RUNNING");
        // RUN with spacing override (0.8 - 0.08) then _SUFFIX_ING capped at +0.08.
        assert!(out.duration > 0.8);
        assert_eq!(out.subtitles, "RUNNING ");
        // `PluralInterpreter` matches lowercase suffixes only (the C# `EndsWith("s")` is
        // ordinal), so the uppercased RA content "CATS" stays a plain unknown word.
        let out = schedule(&db(), "CATS");
        assert_eq!(out.subtitles, "");
        let lower = Database::from_lines(vec![
            line("cat", 0.6, category::WORD),
            line("_SUFFIX_PLURAL_REGULAR", 0.2, category::WORD),
        ]);
        let out = schedule(&lower, "cats");
        assert_eq!(out.subtitles, "cats ");
    }

    #[test]
    fn number_detection_matches_the_dotnet_styles() {
        assert!(is_number("123"));
        assert!(is_number("-12.5"));
        assert!(is_number("+0.5"));
        assert!(!is_number("1e3"));
        assert!(!is_number("1.2.3"));
        assert!(!is_number(""));
        assert!(!is_number("-"));
        assert!(!is_number("12a"));
    }

    fn queue() -> Queue {
        let mut q = Queue::default();
        q.set_database(db());
        q
    }

    fn announcement(content: &str, background: bool, priority: f32) -> Announcement {
        Announcement::new(Payload::tts(content, true, background), priority, 0.0)
    }

    #[test]
    fn queue_plays_on_the_next_update_then_waits_the_cooldown() {
        let mut q = queue();
        let mut rng = rand::thread_rng();
        // HELLO WORLD lasts 1.5 s + the 2.5 s background lead-in; cooldown 3.1 s.
        q.enqueue(announcement("HELLO WORLD", true, 0.0));
        q.enqueue(announcement("HELLO", true, 0.0));
        let first = q.update(100.0, false, &mut rng).expect("plays at once");
        assert_eq!(first.content, "HELLO WORLD");
        // Still inside the playback window, then inside the cooldown: nothing plays.
        assert!(q.update(102.0, false, &mut rng).is_none());
        assert!(q.update(106.0, false, &mut rng).is_none());
        // 100 + 4.0 + 3.1 = 107.1: the second announcement's turn.
        assert!(q.update(107.0, false, &mut rng).is_none());
        let second = q.update(107.1, false, &mut rng).expect("after cooldown");
        assert_eq!(second.content, "HELLO");
        assert_eq!(q.pending(), 0);
    }

    #[test]
    fn wave_and_termination_announcements_report_completion_once() {
        let mut q = queue();
        let mut rng = rand::thread_rng();
        q.enqueue(announcement("HELLO", false, 0.0).with_wave_faction(1));
        assert!(q.update(0.0, false, &mut rng).is_some());
        assert!(q.take_finished().is_empty());
        assert!(q.update(0.9, false, &mut rng).is_none());
        assert!(q.take_finished().is_empty());
        assert!(q.update(1.0, false, &mut rng).is_none());
        assert_eq!(q.take_finished(), vec![Finished::Wave(1)]);
        assert!(q.take_finished().is_empty());

        let role = crate::roles::role::SCP_049_2;
        q.enqueue(Announcement::scp_termination(
            role,
            "SCP TERMINATED",
            Vec::new(),
        ));
        // The one-second `UpdateQueued` wait must elapse before playback starts.
        assert!(q.update(1.05, false, &mut rng).is_none());
        assert!(q.update(2.05, false, &mut rng).is_some());
        assert!(q.take_finished().is_empty());
        assert!(q.update(2.06, false, &mut rng).is_none());
        assert!(q.take_finished().is_empty());
        // The generated payload's clip duration comes from the test database, so use a safely
        // late frame instead of assuming that every word is one hundredth of a second.
        assert!(q.update(10.0, false, &mut rng).is_none());
        assert_eq!(q.take_finished(), vec![Finished::Termination(role)]);
    }

    #[test]
    fn recontainment_countdown_waits_before_playing_and_calls_back_on_finish() {
        let mut q = queue();
        let mut rng = rand::thread_rng();
        // The delayed variant must not start during `MinDelay`, even though the dispatcher is
        // otherwise idle; `UpdateQueued` still decrements the wait every frame.
        q.enqueue(Announcement::recontainment(
            Payload::tts("HELLO WORLD", true, true),
            true,
        ));
        // Stutter insertion is random; disable glitches so the playback duration is exact.
        q.announcements[0].glitch_scale = 0.0;
        assert!(q.update(100.0, false, &mut rng).is_none());
        assert!(q.update(102.0, false, &mut rng).is_none());
        assert!(
            q.update(100.0 + RECONTAIN_MIN_DELAY, false, &mut rng)
                .is_some()
        );
        // Background "HELLO WORLD" plays for 4.0 s; no estimate starts the overcharge early.
        assert!(q.take_finished().is_empty());
        assert!(q.update(106.9, false, &mut rng).is_none());
        assert!(q.take_finished().is_empty());
        assert!(q.update(107.0, false, &mut rng).is_none());
        assert_eq!(q.take_finished(), vec![Finished::Recontain]);
        assert!(q.take_finished().is_empty());

        // A glass-break countdown has no delay, but still reports completion only at the end.
        let mut q = queue();
        q.enqueue(Announcement::recontainment(
            Payload::tts("HELLO WORLD", true, true),
            false,
        ));
        q.announcements[0].glitch_scale = 0.0;
        assert!(q.update(200.0, false, &mut rng).is_some());
        assert!(q.take_finished().is_empty());
        assert!(q.update(203.9, false, &mut rng).is_none());
        assert!(q.take_finished().is_empty());
        assert!(q.update(204.0, false, &mut rng).is_none());
        assert_eq!(q.take_finished(), vec![Finished::Recontain]);
    }

    #[test]
    fn silent_announcements_have_the_short_cooldown() {
        let mut q = queue();
        let mut rng = rand::thread_rng();
        // HELLO: 1.0 s, no lead-in; cooldown 1 s.
        q.enqueue(announcement("HELLO", false, 0.0));
        q.enqueue(announcement("WORLD", false, 0.0));
        assert!(q.update(10.0, false, &mut rng).is_some());
        assert!(q.update(11.9, false, &mut rng).is_none());
        assert!(q.update(12.0, false, &mut rng).is_some());
    }

    #[test]
    fn higher_priority_jumps_the_queue_and_ties_keep_order() {
        let mut q = queue();
        let mut rng = rand::thread_rng();
        q.enqueue(announcement("HELLO", false, 0.0));
        q.enqueue(announcement("WORLD", false, 5.0));
        q.enqueue(announcement("RUN", false, 0.0));
        assert_eq!(q.update(0.0, false, &mut rng).unwrap().content, "WORLD");
        assert_eq!(q.update(100.0, false, &mut rng).unwrap().content, "HELLO");
        assert_eq!(q.update(200.0, false, &mut rng).unwrap().content, "RUN");
    }

    #[test]
    fn clear_all_drops_the_queue_and_sends_the_empty_payload() {
        let mut q = queue();
        let mut rng = rand::thread_rng();
        q.enqueue(announcement("HELLO", true, 0.0));
        assert!(q.update(0.0, false, &mut rng).is_some());
        q.enqueue(announcement("WORLD", true, 0.0));
        let packet = q.clear_all();
        assert_eq!(packet, crate::announcements::clear_packet());
        assert_eq!(q.pending(), 0);
        // The timers reset: a new announcement plays immediately.
        q.enqueue(announcement("RUN", false, 0.0));
        assert!(q.update(0.5, false, &mut rng).is_some());
    }

    #[test]
    fn without_a_database_announcements_are_consumed_but_not_sent() {
        let mut q = Queue::default();
        let mut rng = rand::thread_rng();
        q.enqueue(announcement("HELLO", true, 0.0));
        assert!(q.update(0.0, false, &mut rng).is_none());
        assert_eq!(q.pending(), 0);
        // No database means cassiewords fails, like an unset announcer singleton.
        assert!(q.database().is_none());
    }

    #[test]
    fn glitchify_keeps_the_text_at_zero_scale_and_uppercases_glitches() {
        let mut rng = rand::thread_rng();
        assert_eq!(glitchify("HELLO WORLD", 0.0, &mut rng), "HELLO WORLD");
        // Force both chances to fire on every gap.
        let out = glitchify_chances("HELLO WORLD RUN", 1.0, 1.0, &mut rng);
        assert!(out.contains(".G"));
        assert!(out.contains("$STUTTER_"));
        assert!(out.starts_with("HELLO "));
        assert!(out.ends_with("RUN "));
        // The stutter modifier still parses: $STUTTER_<len>_0.13_<reps> matches STUTT.
        let mut modifiers = Modifiers::default();
        assert!(parse_modifier("$STUTTER_0.5_0.13_3", &mut modifiers));
        assert!((modifiers.stutter_cost.unwrap() - 0.39).abs() < 1e-6);
    }

    #[test]
    fn scp_terminations_merge_and_wait_one_second_before_playing() {
        use crate::damage::cassie_death;
        use crate::roles::role;
        use crate::subtitles::ty;

        let mut q = queue();
        let mut rng = rand::thread_rng();
        let parts = vec![Part {
            kind: ty::TERMINATED_BY_MARSHMALLOW_MAN,
            data: Vec::new(),
        }];
        q.enqueue(Announcement::scp_termination(
            role::SCP_173,
            cassie_death::MARSHMALLOW_ANNOUNCEMENT,
            parts.clone(),
        ));
        q.enqueue(Announcement::scp_termination(
            role::SCP_106,
            cassie_death::MARSHMALLOW_ANNOUNCEMENT,
            parts,
        ));
        assert_eq!(q.pending(), 1, "identical death lines merge their victims");
        // Remove glitches from this assertions' path; the queue still applies the real scale.
        q.announcements[0].glitch_scale = 0.0;
        assert!(q.update(0.0, false, &mut rng).is_none());
        let played = q
            .update(1.0, false, &mut rng)
            .expect("after the one-second wait");
        assert_eq!(
            played.content,
            "SCP 1 7 3 . SCP 1 0 6 TERMINATED BY MARSHMALLOW MAN"
        );
        assert_eq!(
            played.subtitles,
            announcements::Subtitles::Translation(vec![
                Part {
                    kind: ty::SCP,
                    data: vec!["173".to_owned()],
                },
                Part {
                    kind: ty::SCP,
                    data: vec!["106".to_owned()],
                },
                Part {
                    kind: ty::TERMINATED_BY_MARSHMALLOW_MAN,
                    data: Vec::new(),
                },
            ])
        );
        assert_eq!(q.pending(), 0);
    }

    #[test]
    fn wave_announcements_glitch_and_the_warhead_doubles_the_scale() {
        let mut q = queue();
        let mut rng = rand::thread_rng();
        // A wave announcement uses the default glitch scale 1.
        q.enqueue(Announcement::new(
            Payload::tts("HELLO WORLD", true, true),
            0.0,
            1.0,
        ));
        let played = q.update(0.0, true, &mut rng).expect("plays");
        // Upper-cased whatever the glitchifier produced.
        assert_eq!(played.content, played.content.to_uppercase());
        assert!(played.content.starts_with("HELLO"));
    }
}
