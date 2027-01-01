//! `WaveManager`, `WaveTimer`, primary reinforcement waves and miniwaves.

use mirror_proto::{NetworkWriter, message_id, pack};
use rand::Rng;

use crate::roles::{role, team};

pub const WAVE_UPDATE: &str = "Respawning.WaveUpdateMessage";
pub const INFLUENCE_UPDATE: &str = "Respawning.InfluenceUpdateMessage";
pub const UNIT_NAME: &str = "Respawning.NamingRules.UnitNameMessage";
// NtfSpawnWave/ChaosSpawnWave.InitialSpawnInterval and InitialRespawnTokens.
const INITIAL_INTERVAL: f64 = 330.0;
const INITIAL_TOKENS: i32 = 1;
// MiniWaveBase constants.
const MINI_INTERVAL: f64 = 150.0;
const MINI_WINDOW: f64 = 150.0;
const MINI_INFLUENCE: f32 = 10.0;
const MINI_INFLUENCE_PER_SPECTATOR: f32 = 2.0;
const MINI_PENALTY: f64 = 60.0;
const MINI_DEATH_COMPENSATION: f64 = 5.0;
const MINI_REDUCTION_THRESHOLD: f64 = 120.0;
// TimeBasedWave.AdditionalSecondsPerSpawn and WaveTimer.CountdownPauseThresholdSeconds.
const SECONDS_PER_PLAYER: f64 = 10.0;
const COUNTDOWN_PAUSE_THRESHOLD: f64 = 30.0;
// RespawnTokensManager.InitialTokensPool and DefaultMilestone.
const EXTRA_TOKENS: u8 = 2;
const MILESTONES: [f32; 4] = [40.0, 80.0, 150.0, 200.0];

// Respawning.UpdateMessageFlags.
pub const UPDATE_NONE: u8 = 0;
const TIMER: u8 = 1;
const PAUSE: u8 = 2;
const TRIGGER: u8 = 4;
const TOKENS: u8 = 8;
const SPAWN: u8 = 16;
const MAX: u8 = 32;

/// `NineTailedFoxNamingRule`: unique NATO letter and unit number pairs for one scene.
#[derive(Default)]
pub struct UnitNames {
    names: Vec<[u8; 2]>,
}

/// `NineTailedFoxNamingRule.TranslateToCassie`.
pub fn unit_name_for_cassie(unit: &str) -> String {
    unit.split_once('-')
        .and_then(|(name, number)| Some(format!("NATO_{} {number}", name.chars().next()?)))
        .unwrap_or_else(|| "ERROR".to_owned())
}

impl UnitNames {
    pub fn add(&mut self, rng: &mut impl Rng) -> Option<Vec<u8>> {
        if self.names.len() > usize::from(u8::MAX) {
            return None;
        }
        loop {
            // The integer Random.Range excludes its upper bound (PossibleCodes.Length - 1, 19).
            let name = [rng.gen_range(0..25), rng.gen_range(1..19)];
            if !self.names.contains(&name) {
                self.names.push(name);
                return Some(Self::packet(name));
            }
        }
    }

    fn packet([letter, number]: [u8; 2]) -> Vec<u8> {
        pack(
            message_id(UNIT_NAME),
            &[team::FOUNDATION_FORCES, letter, number],
        )
    }

    pub fn messages(&self) -> impl Iterator<Item = Vec<u8>> + '_ {
        self.names.iter().copied().map(Self::packet)
    }

    /// NineTailedFoxNamingRule.ReadName, using its asset-independent NATO code table.
    pub fn current_name(&self) -> Option<String> {
        self.name_at(self.current_id())
    }

    /// Resolve a captured `Footprint.Unit` even after later waves have been named.
    pub fn name_at(&self, id: u8) -> Option<String> {
        const CODES: [&str; 26] = [
            "ALPHA", "BRAVO", "CHARLIE", "DELTA", "ECHO", "FOXTROT", "GOLF", "HOTEL", "INDIA",
            "JULIETT", "KILO", "LIMA", "MIKE", "NOVEMBER", "OSCAR", "PAPA", "QUEBEC", "ROMEO",
            "SIERRA", "TANGO", "UNIFORM", "VICTOR", "WHISKEY", "XRAY", "YANKEE", "ZULU",
        ];
        let [letter, number] = *self.names.get(usize::from(id))?;
        Some(format!("{}-{number:02}", CODES.get(letter as usize)?))
    }

    pub fn current_id(&self) -> u8 {
        self.names.len().saturating_sub(1) as u8
    }
}

/// The order in `WaveManager.Waves` is also the message index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Wave {
    Ntf = 0,
    Chaos = 1,
    NtfMini = 2,
    ChaosMini = 3,
}

impl Wave {
    pub const ALL: [Self; 4] = [Self::Ntf, Self::Chaos, Self::NtfMini, Self::ChaosMini];

    /// Stable lowercase name for diagnostic output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ntf => "ntf",
            Self::Chaos => "chaos",
            Self::NtfMini => "ntf_mini",
            Self::ChaosMini => "chaos_mini",
        }
    }

    pub fn primary(self) -> Self {
        match self {
            Self::Ntf | Self::NtfMini => Self::Ntf,
            Self::Chaos | Self::ChaosMini => Self::Chaos,
        }
    }

    pub fn is_mini(self) -> bool {
        matches!(self, Self::NtfMini | Self::ChaosMini)
    }

    fn mini(self) -> Self {
        match self.primary() {
            Self::Ntf => Self::NtfMini,
            _ => Self::ChaosMini,
        }
    }

    /// PB1 WaveSpawner.GetSpawnableTeam: allied civilians count for faction
    /// objectives, but not for the previous-team bonus when selecting spectators.
    pub(crate) fn for_spawn_team(team: u8) -> Option<Self> {
        match team {
            team::FOUNDATION_FORCES => Some(Self::Ntf),
            team::CHAOS_INSURGENCY => Some(Self::Chaos),
            _ => None,
        }
    }

    pub fn for_team(team: u8) -> Option<Self> {
        match team {
            team::FOUNDATION_FORCES | team::SCIENTISTS => Some(Self::Ntf),
            team::CHAOS_INSURGENCY | team::CLASS_D => Some(Self::Chaos),
            _ => None,
        }
    }

    fn faction_id(self) -> u8 {
        // PlayerRoles.Faction.FoundationStaff / FoundationEnemy.
        match self.primary() {
            Self::Ntf => 1,
            _ => 2,
        }
    }

    /// `NtfSpawnWave.SpawnFlags` leaves inventory and spawnpoint assignment enabled.
    pub(crate) fn spawn_flags(self, ropes_deployed: bool) -> u8 {
        use crate::roles::spawn_flags;
        if self == Self::Ntf && ropes_deployed {
            spawn_flags::ALL & !spawn_flags::SHOW_INTRO_SCREEN
        } else {
            spawn_flags::ALL
        }
    }

    pub fn animation_duration(self) -> f64 {
        match self {
            // NtfSpawnWave.AnimationDuration is a Single promoted to server time.
            Self::Ntf => f64::from(14.1_f32),
            // NtfMiniWave.AnimationDuration still uses the previous timing.
            Self::NtfMini => f64::from(17.95_f32),
            // PB1 ChaosSpawnWave waits for the car; only ChaosMiniWave uses 13.49 s.
            Self::Chaos => 15.5,
            Self::ChaosMini => f64::from(13.49_f32),
        }
    }

    pub fn capacity(self, hub_count: usize) -> usize {
        // MiniWaveBase.WaveSizeMultiplier / PrimaryWaveConfig.SizePercentage defaults.
        (hub_count as f32 * if self.is_mini() { 0.25 } else { 0.65 }).ceil() as usize
    }

    pub fn roles(self, count: usize) -> impl Iterator<Item = i8> {
        let (top, top_share, mid, low) = match self {
            // NtfSpawnWave.CaptainPercent / ChaosSpawnWave.LogicerPercent.
            Self::Ntf | Self::NtfMini => (
                role::NTF_CAPTAIN,
                0.125,
                role::NTF_SERGEANT,
                role::NTF_PRIVATE,
            ),
            Self::Chaos | Self::ChaosMini => (
                role::CHAOS_REPRESSOR,
                0.2,
                role::CHAOS_MARAUDER,
                role::CHAOS_RIFLEMAN,
            ),
        };
        let top_count = (count as f32 * top_share).floor() as usize;
        // NtfSpawnWave.SergeantPercent / ChaosSpawnWave.ShotgunPercent.
        let mid_count = (count as f32 * 0.3).floor() as usize;
        let roles = if self.is_mini() {
            std::iter::once(mid)
                .take(count)
                .chain(std::iter::repeat_n(low, count.saturating_sub(1)))
                .collect::<Vec<_>>()
        } else {
            std::iter::repeat_n(top, top_count)
                .chain(std::iter::repeat_n(mid, mid_count))
                .chain(std::iter::repeat_n(low, count - top_count - mid_count))
                .collect()
        };
        roles.into_iter()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Trigger(Wave),
    Spawn(Wave),
}

#[derive(Debug, Default)]
enum Phase {
    #[default]
    Idle,
    Waiting(Wave),
    Animating {
        wave: Wave,
        ends_at: f64,
    },
}

#[derive(Debug)]
struct Clock {
    interval: f64,
    elapsed: f64,
    tokens: i32,
    influence: f32,
    milestone: usize,
    force_paused: bool,
    /// `WaveTimer._pauseTimer`: animation pauses and `WaveTimer.Pause` both move it.
    pause_until: f64,
}

impl Default for Clock {
    fn default() -> Self {
        Self {
            interval: INITIAL_INTERVAL,
            elapsed: 0.0,
            tokens: INITIAL_TOKENS,
            influence: 0.0,
            milestone: 0,
            force_paused: false,
            pause_until: 0.0,
        }
    }
}

#[derive(Debug, Default)]
struct MiniObjective {
    main_active: bool,
    deadline: f64,
    cached_influence: f32,
    failed: bool,
}

#[derive(Debug)]
pub struct Waves {
    clocks: [Clock; 4],
    minis: [MiniObjective; 2],
    enabled: [bool; 4],
    primary_size: [f32; 2],
    extra_tokens: u8,
    phase: Phase,
    primary_spawns: u32,
    last_update: Option<f64>,
    dirty: bool,
}

impl Default for Waves {
    fn default() -> Self {
        Self {
            clocks: std::array::from_fn(|i| Clock {
                interval: if i < 2 {
                    INITIAL_INTERVAL
                } else {
                    MINI_INTERVAL
                },
                tokens: if i < 2 { INITIAL_TOKENS } else { 0 },
                ..Default::default()
            }),
            minis: Default::default(),
            enabled: [true; 4],
            primary_size: [0.65; 2],
            extra_tokens: EXTRA_TOKENS,
            phase: Phase::Idle,
            primary_spawns: 0,
            last_update: None,
            dirty: false,
        }
    }
}

/// The values `SpawnableWaveBase.CreateDebugString` prints for one wave.
#[derive(Debug, Clone, Copy)]
pub struct WaveDebug {
    pub elapsed: f64,
    pub time_left: f64,
    pub interval: f64,
    pub tokens: i32,
    pub initial_tokens: i32,
    pub pause_time_left: f64,
    pub paused: bool,
    pub ready: bool,
    pub enabled: bool,
    pub max_size: usize,
    pub mini: bool,
    pub influence: f32,
}

impl Waves {
    pub fn configure(&mut self, enabled: [bool; 4], primary_size: [f32; 2]) {
        self.enabled = enabled;
        self.primary_size = primary_size.map(|v| if v.is_finite() { v.max(0.0) } else { 0.65 });
    }

    pub fn capacity(&self, wave: Wave, hubs: usize) -> usize {
        if wave.is_mini() {
            wave.capacity(hubs)
        } else {
            (hubs as f32 * self.primary_size[wave as usize]).ceil() as usize
        }
    }

    pub fn begin(&mut self, now: f64) {
        self.last_update = Some(now);
        self.dirty = true;
    }

    /// `WaveManager.State == Idle`: no wave waiting or animating.
    pub fn is_idle(&self) -> bool {
        matches!(self.phase, Phase::Idle)
    }

    /// `Scp1507Spawner.UpdateWaitForRespawnCycle`: every wave's timer set to `interval`
    /// (miniwaves scaled), then reset.
    pub fn set_all_intervals(&mut self, interval: f64, mini_multiplier: f64) {
        for (i, clock) in self.clocks.iter_mut().enumerate() {
            clock.interval = if i >= 2 {
                interval * mini_multiplier
            } else {
                interval
            };
            clock.elapsed = 0.0;
        }
        self.dirty = true;
    }

    /// Sum of `ILimitedWave.NumberOfTimesSpawned` for the two non-mini wave types.
    pub(crate) fn primary_spawns(&self) -> u32 {
        self.primary_spawns
    }

    /// `ILimitedWave.RespawnTokens`, sampled by `DeadmanSwitch.OnUpdate`.
    pub fn respawn_tokens(&self, wave: Wave) -> Option<i32> {
        (!wave.is_mini() && self.enabled[wave as usize])
            .then_some(self.clocks[wave as usize].tokens)
    }

    /// `WaveTimer.IsForcefullyPaused`.
    pub fn force_paused(&self, wave: Wave) -> bool {
        self.clocks[wave as usize].force_paused
    }

    pub fn set_force_paused(&mut self, wave: Wave, paused: bool) {
        self.clocks[wave as usize].force_paused = paused;
    }

    /// `WaveTimer.TimePassed`.
    pub fn elapsed(&self, wave: Wave) -> f64 {
        self.clocks[wave as usize].elapsed
    }

    /// `WaveTimer.SpawnIntervalSeconds`.
    pub fn interval(&self, wave: Wave) -> f64 {
        self.clocks[wave as usize].interval
    }

    /// `ILimitedWave.RespawnTokens`.
    pub fn tokens(&self, wave: Wave) -> i32 {
        self.clocks[wave as usize].tokens
    }

    /// `WaveTimer.PauseTimeLeft`.
    pub fn pause_time_left(&self, wave: Wave, now: f64) -> f64 {
        (self.clocks[wave as usize].pause_until - now).max(0.0)
    }

    /// `TimeBasedWave.Configuration.IsEnabled`.
    pub fn enabled(&self, wave: Wave) -> bool {
        self.enabled[wave as usize]
    }

    /// `WaveTimer.SetTime`.
    pub fn set_timer(&mut self, wave: Wave, seconds: f64) {
        self.clocks[wave as usize].elapsed = seconds;
    }

    /// `WaveTimer.AddTime`.
    pub fn add_time(&mut self, wave: Wave, seconds: f64) {
        self.clocks[wave as usize].elapsed += seconds;
    }

    /// `ILimitedWave.RespawnTokens` after `WaveSetCommand.SetTokens` clamped it.
    pub fn set_tokens(&mut self, wave: Wave, tokens: i32) {
        self.clocks[wave as usize].tokens = tokens.clamp(0, i32::MAX);
    }

    /// `WaveTimer.Pause`.
    pub fn pause(&mut self, wave: Wave, now: f64, seconds: f64) {
        self.clocks[wave as usize].pause_until = now + seconds;
    }

    /// `FactionInfluenceManager.Set` for the wave's target faction.
    pub fn set_influence(&mut self, wave: Wave, influence: f32) {
        self.clocks[wave.primary() as usize].influence = influence;
    }

    /// `FactionInfluenceManager.Get` for the wave's target faction.
    pub fn influence(&self, wave: Wave) -> f32 {
        self.clocks[wave.primary() as usize].influence
    }

    /// `SpawnableWaveBase.CreateDebugString`'s data. `paused` includes the deadman switch.
    pub fn debug(&self, wave: Wave, hubs: usize, now: f64, paused: bool) -> WaveDebug {
        let clock = &self.clocks[wave as usize];
        let primary = &self.clocks[wave.primary() as usize];
        let influence = if wave.is_mini() {
            primary.influence - self.minis[wave.primary() as usize].cached_influence
        } else {
            clock.influence
        };
        WaveDebug {
            elapsed: clock.elapsed,
            time_left: clock.interval - clock.elapsed,
            interval: clock.interval,
            tokens: clock.tokens,
            initial_tokens: if wave.is_mini() { 0 } else { INITIAL_TOKENS },
            pause_time_left: self.pause_time_left(wave, now),
            paused,
            ready: clock.elapsed >= clock.interval,
            enabled: self.enabled[wave as usize],
            max_size: self.capacity(wave, hubs),
            mini: wave.is_mini(),
            influence,
        }
    }

    /// `WaveUpdateMessage` with `UpdateMessageFlags.None` carries the force-pause flag.
    pub fn force_pause_packet(&self, wave: Wave) -> Vec<u8> {
        let mut w = NetworkWriter::new();
        w.write_i32(wave as i32)
            .write_u8(UPDATE_NONE)
            .write_bool(self.force_paused(wave));
        pack(message_id(WAVE_UPDATE), w.as_bytes())
    }

    /// `WaveUpdateMessage` for one explicit `UpdateMessageFlags` value.
    fn update_packet(&self, wave: Wave, flags: u8, now: f64) -> Vec<u8> {
        let clock = &self.clocks[wave as usize];
        let mut w = NetworkWriter::new();
        w.write_i32(wave as i32).write_u8(flags);
        if flags & TOKENS != 0 {
            w.write_i32(clock.tokens);
        }
        if flags & TIMER != 0 {
            w.write_f32(clock.interval as f32)
                .write_f32(clock.elapsed as f32);
        }
        if flags & PAUSE != 0 {
            w.write_f32(self.pause_time_left(wave, now) as f32);
        }
        w.write_bool(clock.force_paused);
        pack(message_id(WAVE_UPDATE), w.as_bytes())
    }

    /// `WaveUpdateMessage.ServerSendUpdate(wave, UpdateMessageFlags.Tokens)`.
    pub fn tokens_update(&self, wave: Wave) -> Vec<u8> {
        self.update_packet(wave, TOKENS, 0.0)
    }

    /// `WaveUpdateMessage.ServerSendUpdate(wave, UpdateMessageFlags.Timer)`.
    pub fn timer_update(&self, wave: Wave) -> Vec<u8> {
        self.update_packet(wave, TIMER, 0.0)
    }

    /// `WaveUpdateMessage.ServerSendUpdate(wave, UpdateMessageFlags.Pause)`.
    pub fn pause_update(&self, wave: Wave, now: f64) -> Vec<u8> {
        self.update_packet(wave, PAUSE, now)
    }

    /// `WaveUpdateMessage.ServerSendUpdate(wave, UpdateMessageFlags.Trigger)`.
    pub fn trigger_update(&self, wave: Wave) -> Vec<u8> {
        self.update_packet(wave, TRIGGER, 0.0)
    }

    /// `InfluenceUpdateMessage` after `FactionInfluenceManager.Set`.
    pub fn influence_update(&self, wave: Wave) -> Vec<u8> {
        let mut w = NetworkWriter::new();
        w.write_u8(wave.faction_id())
            .write_f32(self.clocks[wave.primary() as usize].influence);
        pack(message_id(INFLUENCE_UPDATE), w.as_bytes())
    }

    /// `WaveManager.OnWarheadDetonate`: every timer whose `TimeLeft` is under
    /// `WarheadDetonationTeamTimers` (60 s) gets a 60 s interval and a reset;
    /// timers with more time left are untouched.
    pub fn on_warhead_detonated(&mut self) {
        for clock in &mut self.clocks {
            if clock.interval - clock.elapsed < 60.0 {
                clock.interval = 60.0;
                clock.elapsed = 0.0;
            }
        }
        self.dirty = true;
    }

    pub fn request(&mut self, wave: Wave) -> bool {
        if self.last_update.is_none()
            || !self.enabled[wave as usize]
            || !matches!(self.phase, Phase::Idle)
            || self.clocks[wave as usize].tokens <= 0
        {
            return false;
        }
        self.phase = Phase::Waiting(wave);
        true
    }

    pub fn advance(&mut self, now: f64, spectators_available: bool) -> Option<Event> {
        self.advance_with_deadman_pause(now, spectators_available, false)
    }

    pub(crate) fn advance_with_deadman_pause(
        &mut self,
        now: f64,
        spectators_available: bool,
        deadman_paused: bool,
    ) -> Option<Event> {
        let last = self.last_update?;
        self.last_update = Some(now);
        let dt = (now - last).max(0.0);
        for clock in &mut self.clocks {
            if clock.force_paused {
                continue;
            }
            let paused = if deadman_paused || clock.tokens <= 0 {
                dt
            } else if clock.pause_until > last {
                (clock.pause_until - last).min(dt)
            } else {
                0.0
            };
            let until_threshold =
                (clock.interval - clock.elapsed - COUNTDOWN_PAUSE_THRESHOLD).max(0.0);
            clock.elapsed += paused.min(until_threshold) + (dt - paused);
        }
        // MiniWaveBase unlocks the counter wave when its availability expires. Advance timers
        // first so a wave with no token remains paused at the 30-second countdown threshold
        // for the elapsed portion of this tick.
        for side in 0..2 {
            let objective = &mut self.minis[side];
            if objective.main_active
                && !objective.failed
                && objective.deadline <= now
                && self.clocks[side + 2].tokens <= 0
            {
                objective.failed = true;
                let counter = 3 - side;
                if self.enabled[counter] {
                    self.clocks[counter].tokens = 1;
                    let unlocked_at = objective.deadline.max(last).min(now);
                    let unlocked_dt = (now - unlocked_at).max(0.0);
                    let pause_after_unlock = if deadman_paused {
                        unlocked_dt
                    } else {
                        (self.clocks[counter].pause_until.min(now) - unlocked_at).max(0.0)
                    };
                    let clock = &mut self.clocks[counter];
                    if !clock.force_paused {
                        let until_threshold =
                            (clock.interval - clock.elapsed - COUNTDOWN_PAUSE_THRESHOLD).max(0.0);
                        clock.elapsed += pause_after_unlock.min(until_threshold)
                            + (unlocked_dt - pause_after_unlock);
                    }
                    self.dirty = true;
                }
            }
        }
        // `WaveManager.Update` considers only waves whose `WaveTimer.IsPaused` is false.
        if !deadman_paused
            && matches!(self.phase, Phase::Idle)
            && let Some(wave) = Wave::ALL.into_iter().find(|wave| {
                let c = &self.clocks[*wave as usize];
                self.enabled[*wave as usize]
                    && c.tokens > 0
                    && c.pause_until <= now
                    && c.elapsed >= c.interval
            })
        {
            self.phase = Phase::Waiting(wave);
        }
        if !spectators_available {
            return None;
        }
        match self.phase {
            Phase::Waiting(wave) => {
                // `WaveManager.OnWaveTrigger`: every timer pauses for the animation duration.
                let ends_at = now + wave.animation_duration();
                for clock in &mut self.clocks {
                    clock.pause_until = ends_at;
                }
                self.phase = Phase::Animating { wave, ends_at };
                Some(Event::Trigger(wave))
            }
            Phase::Animating { wave, ends_at } if now >= ends_at => Some(Event::Spawn(wave)),
            _ => None,
        }
    }

    pub fn complete_spawn(&mut self, wave: Wave, count: usize) {
        self.complete_spawn_with_spectators(wave, count, 0);
    }

    pub fn complete_spawn_with_spectators(&mut self, wave: Wave, count: usize, remaining: usize) {
        let now = self.last_update.unwrap_or(0.0);
        if wave.is_mini() {
            // `MiniWaveBase.OnAnyWaveSpawned` calls `Unlock` (token = 1) before
            // `RespawnTokensManager.OnWaveSpawned` spends it, so a forced spawn of a locked
            // miniwave still ends at zero rather than going negative.
            let clock = &mut self.clocks[wave as usize];
            clock.tokens = 0;
            // MiniWaveBase skips the pre-spawn reset, but still invokes
            // TimeBasedWave.OnAnyWaveSpawned to extend its current interval.
            clock.interval += count as f64 * SECONDS_PER_PLAYER;
        } else {
            self.clocks[wave as usize].tokens -= 1;
            // RespawnTokensManager.OnWaveSpawned counts the wave even if it spawned nobody.
            self.primary_spawns = self.primary_spawns.saturating_add(1);
        }
        if !wave.is_mini() {
            for clock in &mut self.clocks {
                clock.elapsed = 0.0;
            }
            self.clocks[wave as usize].interval =
                INITIAL_INTERVAL + count as f64 * SECONDS_PER_PLAYER;
        }
        for primary in [Wave::Ntf, Wave::Chaos] {
            let side = primary as usize;
            let mini = primary.mini();
            let objective = &mut self.minis[side];
            objective.main_active = wave == primary;
            if wave == mini {
                // MiniWaveBase.OnAnyWaveSpawned calls Unlock before RespawnTokensManager's
                // OnWaveSpawned callback spends the mini wave token. Final count is zero.
                self.clocks[side].elapsed -= MINI_PENALTY;
                continue;
            }
            self.clocks[mini as usize].elapsed = 0.0;
            self.clocks[mini as usize].interval = MINI_INTERVAL;
            if objective.main_active {
                objective.failed = false;
                objective.deadline = now + MINI_WINDOW;
                objective.cached_influence =
                    self.clocks[side].influence - remaining as f32 * MINI_INFLUENCE_PER_SPECTATOR;
            } else {
                self.clocks[mini as usize].tokens = 0;
            }
        }
        self.phase = Phase::Idle;
        self.dirty = true;
    }

    /// MiniWaveBase.OnPlayerDeath only compensates the first 30 seconds of its countdown.
    pub fn on_death(&mut self, primary: Wave) {
        let side = primary.primary() as usize;
        let mini = &mut self.clocks[side + 2];
        if self.minis[side].main_active && mini.interval - mini.elapsed > MINI_REDUCTION_THRESHOLD {
            mini.elapsed += MINI_DEATH_COMPENSATION;
            self.dirty = true;
        }
    }

    /// The implemented objectives advance one side's timer and award influence milestones.
    pub fn reward(&mut self, wave: Wave, seconds: f64, influence: f32) {
        if wave.is_mini() {
            return;
        }
        let wave = wave.primary();
        let clock = &mut self.clocks[wave as usize];
        if !clock.force_paused {
            clock.elapsed += seconds;
        }
        clock.influence += influence;
        while self.extra_tokens > 0
            && MILESTONES
                .get(clock.milestone)
                .is_some_and(|t| *t <= clock.influence)
        {
            clock.milestone += 1;
            clock.tokens += 1;
            self.extra_tokens -= 1;
        }
        let objective = &self.minis[wave as usize];
        if objective.main_active
            && self.last_update.is_some_and(|now| now < objective.deadline)
            && clock.influence - objective.cached_influence >= MINI_INFLUENCE
            && self.enabled[wave.mini() as usize]
        {
            self.clocks[wave.mini() as usize].tokens = 1;
        }
        self.dirty = true;
    }

    /// `RaTeamStatus` data for the four waves, in clock order: tokens, faction influence (a
    /// miniwave reports the influence gained since its main wave), the next token milestone
    /// (-1 when none is left; miniwaves always need 10) and the time left.
    pub fn ra_status(&self) -> Vec<crate::session::admin::WaveStatus> {
        (0..self.clocks.len())
            .map(|i| {
                let clock = &self.clocks[i];
                let side = i % 2;
                let primary = &self.clocks[side];
                let mini = i >= 2;
                let influence = if mini {
                    primary.influence - self.minis[side].cached_influence
                } else {
                    clock.influence
                };
                let threshold = if mini {
                    MINI_INFLUENCE
                } else if self.extra_tokens == 0 {
                    -1.0
                } else {
                    MILESTONES.get(clock.milestone).copied().unwrap_or(-1.0)
                };
                crate::session::admin::WaveStatus {
                    tokens: clock.tokens,
                    influence,
                    threshold,
                    time_left: (clock.interval - clock.elapsed).max(0.0) as f32,
                    paused: clock.force_paused,
                }
            })
            .collect()
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    /// `WaveUpdateMessage` writes index, flags, tokens, interval, elapsed, pause and force pause.
    pub fn packets(&self, wave: Wave, event: Option<Event>, now: f64) -> [Vec<u8>; 2] {
        let clock = &self.clocks[wave as usize];
        let pause = self.pause_time_left(wave, now);
        let mut flags = TIMER | TOKENS;
        if pause > 0.0 || clock.tokens <= 0 {
            flags |= PAUSE;
        }
        if event == Some(Event::Trigger(wave)) {
            flags |= TRIGGER;
        }
        if event == Some(Event::Spawn(wave)) {
            flags |= SPAWN;
        }
        if self.extra_tokens == 0 && !wave.is_mini() {
            flags |= MAX;
        }
        let mut w = NetworkWriter::new();
        w.write_i32(wave as i32)
            .write_u8(flags)
            .write_i32(clock.tokens)
            .write_f32(clock.interval as f32)
            .write_f32(clock.elapsed as f32);
        if flags & PAUSE != 0 {
            w.write_f32(pause as f32);
        }
        w.write_bool(clock.force_paused);
        let timer = pack(message_id(WAVE_UPDATE), w.as_bytes());
        let mut w = NetworkWriter::new();
        w.write_u8(wave.faction_id())
            .write_f32(self.clocks[wave.primary() as usize].influence);
        [timer, pack(message_id(INFLUENCE_UPDATE), w.as_bytes())]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captured_unit_name_survives_later_wave_names() {
        let names = UnitNames {
            names: vec![[0, 7], [1, 12]],
        };
        assert_eq!(names.name_at(0).as_deref(), Some("ALPHA-07"));
        assert_eq!(names.current_name().as_deref(), Some("BRAVO-12"));
        assert_eq!(unit_name_for_cassie("ALPHA-07"), "NATO_A 07");
        assert_eq!(unit_name_for_cassie(""), "ERROR");
    }

    #[test]
    fn forced_pause_stops_the_selected_timer_and_syncs_its_state() {
        let mut waves = Waves::default();
        waves.begin(0.0);
        waves.advance(10.0, false);
        waves.set_force_paused(Wave::Ntf, true);
        waves.advance(40.0, false);
        waves.reward(Wave::Ntf, 10.0, 7.0);
        assert_eq!(waves.clocks[Wave::Ntf as usize].elapsed, 10.0);
        assert_eq!(waves.clocks[Wave::Ntf as usize].influence, 7.0);
        assert_eq!(waves.clocks[Wave::Chaos as usize].elapsed, 40.0);
        assert!(waves.ra_status()[Wave::Ntf as usize].paused);

        let packet = waves.force_pause_packet(Wave::Ntf);
        let (id, payload) = mirror_proto::unpack(&packet).unwrap();
        assert_eq!(id, message_id(WAVE_UPDATE));
        let mut reader = mirror_proto::NetworkReader::new(payload);
        assert_eq!(reader.read_i32().unwrap(), Wave::Ntf as i32);
        assert_eq!(reader.read_u8().unwrap(), UPDATE_NONE);
        assert!(reader.read_bool().unwrap());

        waves.set_force_paused(Wave::Ntf, false);
        waves.advance(45.0, false);
        assert_eq!(waves.clocks[Wave::Ntf as usize].elapsed, 15.0);
        assert!(!waves.ra_status()[Wave::Ntf as usize].paused);
    }

    #[test]
    fn warhead_resets_only_timers_under_sixty_seconds() {
        // `WaveManager.OnWarheadDetonate`: only timers with `TimeLeft < 60` are
        // reset to a 60 s interval; tokens and influence are untouched.
        let mut waves = Waves::default();
        waves.begin(1.0);
        waves.reward(Wave::Ntf, 25.0, 7.0);
        // Ntf primary nearly ready (30 s left), Chaos primary fresh, NtfMini has
        // 100 s left, ChaosMini fresh. Clocks are in Wave order.
        waves.clocks[Wave::Ntf as usize].elapsed = waves.clocks[Wave::Ntf as usize].interval - 30.0;
        waves.clocks[Wave::NtfMini as usize].elapsed =
            waves.clocks[Wave::NtfMini as usize].interval - 100.0;
        let before = waves
            .clocks
            .each_ref()
            .map(|c| (c.tokens, c.influence, c.interval, c.elapsed));
        waves.on_warhead_detonated();
        let after = waves
            .clocks
            .each_ref()
            .map(|c| (c.tokens, c.influence, c.interval, c.elapsed));
        assert_eq!(
            after[0],
            (before[0].0, before[0].1, 60.0, 0.0),
            "expiring primary reset"
        );
        assert_eq!(after[1], before[1], "fresh primary untouched");
        assert_eq!(after[2], before[2], "mini wave with 100 s left untouched");
        assert_eq!(after[3], before[3], "fresh mini wave untouched");
        assert!(waves.take_dirty());
    }

    #[test]
    fn ntf_intro_is_hidden_only_during_primary_flight() {
        use crate::roles::spawn_flags;
        for wave in Wave::ALL {
            assert_eq!(wave.spawn_flags(false), spawn_flags::ALL);
            let cleared = spawn_flags::ALL ^ wave.spawn_flags(true);
            assert_eq!(
                cleared,
                if wave == Wave::Ntf {
                    spawn_flags::SHOW_INTRO_SCREEN
                } else {
                    spawn_flags::NONE
                }
            );
        }
    }

    #[test]
    fn ntf_helicopter_duration_matches_public_beta() {
        assert_eq!(Wave::Ntf.animation_duration() as f32, 14.1);
        assert_eq!(Wave::NtfMini.animation_duration() as f32, 17.95);
    }

    #[test]
    fn ready_wave_waits_for_its_timed_and_deadman_pauses() {
        let mut waves = Waves::default();
        waves.begin(0.0);
        waves.set_timer(Wave::Ntf, INITIAL_INTERVAL);
        waves.set_timer(Wave::Chaos, INITIAL_INTERVAL - 40.0);
        waves.pause(Wave::Ntf, 0.0, 5.0);

        assert_eq!(waves.advance(1.0, true), None);
        assert_eq!(waves.advance_with_deadman_pause(20.0, true, true), None);
        assert_eq!(
            waves.clocks[Wave::Chaos as usize].elapsed,
            INITIAL_INTERVAL - 30.0
        );
        assert_eq!(waves.advance(21.0, true), Some(Event::Trigger(Wave::Ntf)));
    }

    #[test]
    fn wait_for_spectators_then_animate_spawn_and_spend_a_token() {
        let mut waves = Waves::default();
        waves.begin(10.0);
        assert_eq!(waves.advance(339.9, true), None);
        assert_eq!(waves.advance(340.0, false), None);
        assert_eq!(waves.advance(341.0, true), Some(Event::Trigger(Wave::Ntf)));
        assert_eq!(waves.advance(355.09, true), None);
        assert_eq!(waves.advance(355.11, false), None);
        assert_eq!(waves.advance(355.12, true), Some(Event::Spawn(Wave::Ntf)));
        waves.complete_spawn(Wave::Ntf, 4);
        assert_eq!(waves.clocks[Wave::Ntf as usize].tokens, 0);
        assert_eq!(waves.clocks[Wave::Ntf as usize].interval, 370.0);
        assert!(!waves.request(Wave::Ntf));
        assert_eq!(
            waves.advance(690.0, true),
            Some(Event::Trigger(Wave::Chaos))
        );
    }

    #[test]
    fn faction_milestones_draw_from_one_shared_pool() {
        let mut waves = Waves::default();
        waves.reward(Wave::Ntf, 10.0, 40.0);
        waves.reward(Wave::Chaos, 20.0, 40.0);
        waves.reward(Wave::Ntf, 30.0, 100.0);
        assert_eq!(waves.extra_tokens, 0);
        assert_eq!(
            waves.clocks.map(|c| (c.tokens, c.elapsed)),
            [(2, 40.0), (2, 20.0), (0, 0.0), (0, 0.0)]
        );
    }

    #[test]
    fn each_faction_assigns_the_exact_number_of_roles_by_rank() {
        assert_eq!(
            Wave::Ntf.roles(10).collect::<Vec<_>>(),
            [
                vec![role::NTF_CAPTAIN],
                vec![role::NTF_SERGEANT; 3],
                vec![role::NTF_PRIVATE; 6]
            ]
            .concat()
        );
        assert_eq!(
            Wave::Chaos.roles(10).collect::<Vec<_>>(),
            [
                vec![role::CHAOS_REPRESSOR; 2],
                vec![role::CHAOS_MARAUDER; 3],
                vec![role::CHAOS_RIFLEMAN; 5]
            ]
            .concat()
        );
    }

    #[test]
    fn main_spawn_opens_minis_objective_and_spectator_adjusted_unlocks() {
        let mut waves = Waves::default();
        waves.begin(0.0);
        waves.clocks[Wave::Ntf as usize].influence = 12.0;
        waves.complete_spawn_with_spectators(Wave::Ntf, 4, 2);
        assert!(waves.minis[0].main_active);
        assert_eq!(waves.minis[0].deadline, MINI_WINDOW);
        assert_eq!(waves.minis[0].cached_influence, 8.0);
        assert_eq!(waves.clocks[Wave::NtfMini as usize].tokens, 0);

        waves.reward(Wave::Ntf, 0.0, 10.0);
        assert_eq!(waves.clocks[Wave::NtfMini as usize].tokens, 1);
        assert_eq!(waves.clocks[Wave::ChaosMini as usize].tokens, 0);
    }

    #[test]
    fn mini_spawn_spends_its_token_penalizes_parent_and_does_not_reward_mini_timer() {
        let mut waves = Waves::default();
        waves.begin(0.0);
        waves.clocks[Wave::NtfMini as usize].tokens = 1;
        waves.clocks[Wave::Ntf as usize].elapsed = 100.0;
        let mini_elapsed = waves.clocks[Wave::NtfMini as usize].elapsed;
        waves.complete_spawn(Wave::NtfMini, 3);
        assert_eq!(waves.clocks[Wave::NtfMini as usize].tokens, 0);
        assert_eq!(waves.clocks[Wave::Ntf as usize].elapsed, 40.0);
        assert!(!waves.minis[0].main_active);

        let primary_elapsed = waves.clocks[Wave::Ntf as usize].elapsed;
        waves.reward(Wave::NtfMini, 50.0, 40.0);
        assert_eq!(waves.clocks[Wave::NtfMini as usize].elapsed, mini_elapsed);
        assert_eq!(waves.clocks[Wave::Ntf as usize].elapsed, primary_elapsed);
    }

    #[test]
    fn pb1_mini_spawn_extends_only_its_current_interval_in_the_spawn_update() {
        for wave in [Wave::NtfMini, Wave::ChaosMini] {
            let mut waves = Waves::default();
            waves.begin(0.0);
            waves.set_tokens(wave, 1);
            // A detonation with 50 seconds left shortens this timer to 60.
            waves.set_timer(wave, 100.0);
            waves.on_warhead_detonated();
            assert_eq!(waves.interval(wave), 60.0);
            waves.set_timer(wave, 63.0);

            waves.complete_spawn(wave, 3);

            // The miniwave's inherited TimeBasedWave callback adds 10 s for
            // each actual spawn without resetting that miniwave's elapsed time.
            assert_eq!(waves.interval(wave), 90.0);
            assert_eq!(waves.elapsed(wave), 63.0);
            assert_eq!(waves.interval(Wave::Ntf), 330.0);
            assert_eq!(waves.interval(Wave::Chaos), 330.0);
            let other = if wave == Wave::NtfMini {
                Wave::ChaosMini
            } else {
                Wave::NtfMini
            };
            assert_eq!(waves.interval(other), 150.0);

            let [packet, _] = waves.packets(wave, Some(Event::Spawn(wave)), 0.0);
            let (id, payload) = mirror_proto::unpack(&packet).unwrap();
            assert_eq!(id, message_id(WAVE_UPDATE));
            let mut reader = mirror_proto::NetworkReader::new(payload);
            assert_eq!(reader.read_i32().unwrap(), wave as i32);
            assert_eq!(reader.read_u8().unwrap(), SPAWN | TIMER | TOKENS | PAUSE);
            assert_eq!(reader.read_i32().unwrap(), 0, "spawn spent the token");
            assert_eq!(reader.read_f32().unwrap(), 90.0, "new interval");
            assert_eq!(reader.read_f32().unwrap(), 63.0, "elapsed time retained");
            assert_eq!(reader.read_f32().unwrap(), 0.0, "pause time left");
            assert!(!reader.read_bool().unwrap(), "not force-paused");
            assert_eq!(reader.remaining(), 0);
        }
    }

    #[test]
    fn failed_objective_unlocks_counter_mini_only_when_configured() {
        let mut waves = Waves::default();
        waves.begin(0.0);
        waves.complete_spawn(Wave::Ntf, 1);
        assert_eq!(waves.advance(MINI_WINDOW, false), None);
        assert!(waves.minis[0].failed);
        assert_eq!(waves.clocks[Wave::ChaosMini as usize].tokens, 1);

        let mut disabled = Waves::default();
        disabled.configure([true, true, true, false], [0.5, 0.8]);
        disabled.begin(0.0);
        disabled.complete_spawn(Wave::Ntf, 1);
        disabled.advance(MINI_WINDOW, false);
        assert!(disabled.minis[0].failed);
        assert_eq!(disabled.clocks[Wave::ChaosMini as usize].tokens, 0);
    }

    #[test]
    fn counter_wave_keeps_its_final_thirty_seconds_paused_until_objective_fails() {
        let mut waves = Waves::default();
        waves.begin(349.0);
        waves.complete_spawn(Wave::Ntf, 1);

        assert_eq!(waves.advance(499.0, false), None);
        assert!(waves.minis[0].failed);
        assert_eq!(waves.clocks[Wave::ChaosMini as usize].tokens, 1);
        assert_eq!(waves.clocks[Wave::ChaosMini as usize].elapsed, 120.0);
        assert_eq!(
            waves.advance(529.0, true),
            Some(Event::Trigger(Wave::ChaosMini))
        );
    }

    #[test]
    fn counter_wave_credits_elapsed_time_after_expiry_in_a_long_tick() {
        let mut waves = Waves::default();
        waves.begin(349.0);
        waves.complete_spawn(Wave::Ntf, 1);

        assert_eq!(
            waves.advance(550.0, true),
            Some(Event::Trigger(Wave::ChaosMini))
        );
        assert_eq!(waves.clocks[Wave::ChaosMini as usize].elapsed, 171.0);
    }

    #[test]
    fn death_compensation_stops_at_the_last_120_seconds() {
        let mut waves = Waves::default();
        waves.begin(0.0);
        waves.complete_spawn(Wave::Ntf, 1);
        waves.clocks[Wave::NtfMini as usize].elapsed = 20.0;
        waves.on_death(Wave::Ntf);
        assert_eq!(waves.clocks[Wave::NtfMini as usize].elapsed, 25.0);
        waves.clocks[Wave::NtfMini as usize].elapsed = 30.0;
        waves.on_death(Wave::Ntf);
        assert_eq!(waves.clocks[Wave::NtfMini as usize].elapsed, 30.0);
    }

    #[test]
    fn configure_controls_enabled_waves_and_primary_capacity() {
        let mut waves = Waves::default();
        waves.configure([true, false, true, true], [0.5, 0.8]);
        waves.begin(0.0);
        assert!(!waves.request(Wave::Chaos));
        assert_eq!(waves.capacity(Wave::Ntf, 11), 6);
        assert_eq!(waves.capacity(Wave::Chaos, 11), 9);
        assert_eq!(waves.capacity(Wave::NtfMini, 11), 3);
    }
}
