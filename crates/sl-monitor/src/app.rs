//! UI state, rate derivation, history and keyboard handling.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde::Serialize;
use sl_telemetry::schema::{
    GameplaySection, MemorySection, PhysicsSection, ProfilerRow, ProfilerSection, RuntimeSection,
    Snapshot, WorkersSection,
};

use crate::config::Options;
use crate::local::LocalStats;
use crate::model::{
    Connection, Derived, HISTORY_CAPACITY, History, LogView, Series, SortMode, SourceKind, Tab,
    TelemetryState,
};
use crate::source::{PollData, PollResult};

/// What the event loop should do after a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    None,
    Quit,
    Export,
    TogglePause,
    Refresh,
}

#[derive(Clone, Debug, Default)]
struct Counters {
    network_cpu_ns: Option<u64>,
    network_cpu_sample_wall_ns: Option<u64>,
    bytes_in: Option<u64>,
    bytes_out: Option<u64>,
    datagrams_in: Option<u64>,
    datagrams_out: Option<u64>,
    tick_samples: Option<u64>,
    missed_total: Option<u64>,
    steps_total: Option<u64>,
    tasks_submitted: Option<u64>,
    tasks_executed: Option<u64>,
    tasks_rejected: Option<u64>,
    fallback_total: Option<u64>,
    scope_joins: Option<u64>,
    owner_assist: Option<u64>,
}

impl Counters {
    fn from(snapshot: &Snapshot) -> Self {
        let network = snapshot.network.as_ref();
        Self {
            network_cpu_ns: network
                .and_then(|n| n.transport.as_ref())
                .and_then(|t| t.cpu_ns_total),
            network_cpu_sample_wall_ns: network
                .and_then(|n| n.transport.as_ref())
                .and_then(|t| t.cpu_sample_wall_ns),
            bytes_in: network.and_then(|section| section.bytes_in_total),
            bytes_out: network.and_then(|section| section.bytes_out_total),
            datagrams_in: network.and_then(|section| section.datagrams_in_total),
            datagrams_out: network.and_then(|section| section.datagrams_out_total),
            tick_samples: snapshot.overview.tick.samples,
            missed_total: snapshot.overview.missed_deadlines_total,
            steps_total: snapshot
                .physics
                .as_ref()
                .and_then(|section| section.steps_total),
            tasks_submitted: snapshot
                .workers
                .as_ref()
                .and_then(|section| section.pool.tasks_submitted),
            tasks_executed: snapshot
                .workers
                .as_ref()
                .and_then(|section| section.pool.tasks_executed),
            tasks_rejected: snapshot
                .workers
                .as_ref()
                .and_then(|section| section.pool.tasks_rejected),
            fallback_total: snapshot
                .workers
                .as_ref()
                .and_then(|section| section.fallback.total),
            scope_joins: snapshot
                .workers
                .as_ref()
                .and_then(|section| section.pool.scope_joins),
            owner_assist: snapshot
                .workers
                .as_ref()
                .and_then(|section| section.owner.assist_chunks),
        }
    }
}

#[derive(Clone, Debug, Default)]
struct Previous {
    at: Option<Instant>,
    counters: Counters,
    worker_occupied: Vec<u64>,
}

pub struct App {
    pub options: Options,
    pub telemetry: TelemetryState,
    pub local: LocalStats,
    pub derived: Derived,
    pub history: History,
    pub connection: Connection,
    pub tab: Tab,
    pub help: bool,
    pub help_scroll: u16,
    pub sort: SortMode,
    pub sort_reverse: bool,
    pub logs: LogView,
    pub scroll: [u16; Tab::ALL.len()],
    pub profiler_selected: usize,
    pub notice: Option<(String, Instant)>,
    pub paused: bool,
    pub failures: u32,
    pub restarts: u32,
    pub last_error: Option<String>,
    pub identity: Option<(u32, u64)>,
    source_identities: [Option<(u32, u64)>; 3],
    local_identity: Option<(u32, u64)>,
    previous: Previous,
}

impl App {
    pub fn new(options: Options) -> Self {
        let mut snapshot = Snapshot::empty();
        apply_config_labels(&mut snapshot, &options.server_config);
        let mut app = Self {
            options,
            telemetry: TelemetryState {
                snapshot,
                ..TelemetryState::default()
            },
            local: LocalStats::default(),
            derived: Derived::default(),
            history: History::new(HISTORY_CAPACITY),
            connection: Connection::Connecting,
            tab: Tab::Overview,
            help: false,
            help_scroll: 0,
            sort: SortMode::P95,
            sort_reverse: true,
            logs: LogView::default(),
            scroll: [0; Tab::ALL.len()],
            profiler_selected: 0,
            notice: None,
            paused: false,
            failures: 0,
            restarts: 0,
            last_error: None,
            identity: None,
            source_identities: [None; 3],
            local_identity: None,
            previous: Previous::default(),
        };
        app.notice = Some((
            format!("connecting to {}", app.sources_label()),
            Instant::now(),
        ));
        app
    }

    pub fn sources_label(&self) -> String {
        let mut sources = Vec::new();
        if let Some(url) = &self.options.telemetry_url {
            sources.push(url.clone());
        }
        if let Some(url) = &self.options.metrics_url {
            sources.push(url.clone());
        }
        if sources.is_empty() {
            "no source configured".into()
        } else {
            sources.join(" | ")
        }
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.telemetry.snapshot
    }

    pub fn source_label(&self) -> &str {
        self.telemetry.source.map_or("none", SourceKind::title)
    }

    /// Applies one poll result. Never clears the last good snapshot on failure.
    pub fn apply(&mut self, result: PollResult) {
        match result {
            PollResult::Data(data) => self.apply_data(*data),
            PollResult::Failure {
                error,
                at,
                local,
                failures,
            } => self.apply_failure(error, at, local, failures),
        }
    }

    fn apply_data(&mut self, data: PollData) {
        let dt = self
            .previous
            .at
            .map(|previous| data.at.saturating_duration_since(previous).as_secs_f64())
            .filter(|seconds| seconds.is_finite() && *seconds >= 0.05);
        let new_identity = identity(&data.snapshot);
        let source_index = match data.source {
            SourceKind::Telemetry => 0,
            SourceKind::Prometheus => 1,
            SourceKind::FileLog => 2,
        };
        let different_pid = self
            .identity
            .zip(new_identity)
            .is_some_and(|(previous, current)| previous.0 != current.0);
        let same_source_changed = self.source_identities[source_index]
            .zip(new_identity)
            .is_some_and(|(previous, current)| previous != current);
        let local_identity = data
            .local
            .process
            .as_ref()
            .filter(|process| Some(process.pid) == data.snapshot.server.pid)
            .map(|process| (process.pid, process.start_unix_secs));
        let local_changed = self
            .local_identity
            .zip(local_identity)
            .is_some_and(|(previous, current)| previous != current);
        if different_pid || same_source_changed || local_changed {
            self.reset_after_restart();
            self.source_identities = [None; 3];
            self.local_identity = None;
        }
        if local_identity.is_some() {
            self.local_identity = local_identity;
        }
        if let Some(identity) = new_identity {
            self.identity = Some(identity);
            self.source_identities[source_index] = Some(identity);
        }

        let counters = Counters::from(&data.snapshot);
        let counter_reset =
            self.previous.at.is_some() && counters_decreased(&self.previous.counters, &counters);
        let mut snapshot = data.snapshot;
        apply_config_labels(&mut snapshot, &self.options.server_config);

        let mut derived = Derived {
            interval_secs: dt,
            ..Derived::default()
        };
        if let Some(dt) = dt
            && !counter_reset
        {
            derived.network_cpu_percent = counters
                .network_cpu_sample_wall_ns
                .zip(self.previous.counters.network_cpu_sample_wall_ns)
                .and_then(|(current, previous)| current.checked_sub(previous))
                .filter(|elapsed| *elapsed > 0)
                .and_then(|elapsed| {
                    rate(
                        counters.network_cpu_ns,
                        self.previous.counters.network_cpu_ns,
                        elapsed as f64 / 1e9,
                    )
                })
                .map(|v| v / 1e7);
            derived.tick_rate = rate(
                counters.tick_samples,
                self.previous.counters.tick_samples,
                dt,
            );
            derived.net_in_bps = rate(counters.bytes_in, self.previous.counters.bytes_in, dt);
            derived.net_out_bps = rate(counters.bytes_out, self.previous.counters.bytes_out, dt);
            derived.packets_in_ps = rate(
                counters.datagrams_in,
                self.previous.counters.datagrams_in,
                dt,
            );
            derived.packets_out_ps = rate(
                counters.datagrams_out,
                self.previous.counters.datagrams_out,
                dt,
            );
            derived.physics_hz = rate(counters.steps_total, self.previous.counters.steps_total, dt);
            derived.tasks_per_sec = rate(
                counters.tasks_submitted,
                self.previous.counters.tasks_submitted,
                dt,
            );
            derived.executed_per_sec = rate(
                counters.tasks_executed,
                self.previous.counters.tasks_executed,
                dt,
            );
            derived.rejections_per_sec = rate(
                counters.tasks_rejected,
                self.previous.counters.tasks_rejected,
                dt,
            );
            derived.fallbacks_per_sec = rate(
                counters.fallback_total,
                self.previous.counters.fallback_total,
                dt,
            );
            derived.scope_joins_per_sec =
                rate(counters.scope_joins, self.previous.counters.scope_joins, dt);
            derived.owner_assist_per_sec = rate(
                counters.owner_assist,
                self.previous.counters.owner_assist,
                dt,
            );
            derived.missed_deadlines_interval = rate(
                counters.missed_total,
                self.previous.counters.missed_total,
                dt,
            );
            let current_occupied = snapshot
                .workers
                .as_ref()
                .map(|section| section.pool.worker_occupied_ns.clone())
                .unwrap_or_default();
            if !current_occupied.is_empty()
                && current_occupied.len() == self.previous.worker_occupied.len()
            {
                derived.worker_occupancy_percent = current_occupied
                    .iter()
                    .zip(&self.previous.worker_occupied)
                    .map(|(current, previous)| {
                        (current >= previous)
                            .then(|| ((current - previous) as f64 / (dt * 1e9) * 100.0).min(100.0))
                    })
                    .collect();
            }
        }
        if snapshot.server.actual_tps.is_none() {
            snapshot.server.actual_tps = derived.tick_rate;
        }
        fill_derived_fields(&mut snapshot, &derived, dt);
        ensure_profiler(&mut snapshot, dt);
        ensure_budget(&mut snapshot, &self.options, &data.local);

        if !snapshot.logs.is_empty() {
            self.logs.append_server(&snapshot.logs);
        } else if !data.log_tail.is_empty() {
            self.logs.replace_file_tail(data.log_tail);
        }

        let previous_connection =
            std::mem::replace(&mut self.connection, Connection::Live { since: data.at });
        if let Connection::Live { since } = previous_connection {
            self.connection = Connection::Live { since };
        }
        self.failures = 0;
        self.last_error = None;
        self.local = data.local;
        let tick_rate_from_samples = derived.tick_rate;
        self.derived = derived;
        self.telemetry.snapshot = snapshot;
        self.telemetry.received_at = Some(data.at);
        self.telemetry.source = Some(data.source);
        self.telemetry.fetch_ms = Some(data.fetch_ms);
        self.telemetry.tick_rate_from_samples = tick_rate_from_samples;
        self.previous = Previous {
            at: Some(data.at),
            counters: Counters::from(&self.telemetry.snapshot),
            worker_occupied: self
                .telemetry
                .snapshot
                .workers
                .as_ref()
                .map(|section| section.pool.worker_occupied_ns.clone())
                .unwrap_or_default(),
        };
        if counter_reset {
            self.notice = Some((
                "counter decrease without a new process identity; rates were restarted".into(),
                Instant::now(),
            ));
        }
        self.push_history();
    }

    fn apply_failure(&mut self, error: String, at: Instant, local: LocalStats, failures: u32) {
        self.failures = failures;
        self.local = local;
        let since = self.connection.since().unwrap_or(at);
        self.connection = if failures >= 3 {
            Connection::Disconnected {
                error: error.clone(),
                failures,
                since,
            }
        } else {
            Connection::Degraded {
                error: error.clone(),
                failures,
                since,
            }
        };
        self.last_error = Some(error);
        self.derived = Derived::default();
        self.push_gap();
    }

    fn reset_after_restart(&mut self) {
        self.history.clear();
        self.previous = Previous::default();
        self.logs.clear();
        self.restarts = self.restarts.saturating_add(1);
        self.notice = Some((
            format!("server restart detected ({}); history reset", self.restarts),
            Instant::now(),
        ));
    }

    fn push_history(&mut self) {
        let snapshot = &self.telemetry.snapshot;
        let tick = &snapshot.overview.tick;
        let cpu_process = snapshot
            .overview
            .cpu
            .as_ref()
            .and_then(|cpu| cpu.process_percent)
            .or_else(|| {
                self.local
                    .process
                    .as_ref()
                    .map(|process| process.cpu_percent)
                    .filter(|value| value.is_finite())
            });
        let owner_cpu = snapshot
            .workers
            .as_ref()
            .and_then(|workers| workers.owner.cpu_percent)
            .or_else(|| {
                snapshot
                    .overview
                    .cpu
                    .as_ref()
                    .and_then(|cpu| cpu.owner_percent)
            });
        let owner_wait = snapshot
            .workers
            .as_ref()
            .and_then(|workers| workers.owner.wait_percent)
            .or_else(|| {
                snapshot
                    .overview
                    .cpu
                    .as_ref()
                    .and_then(|cpu| cpu.owner_wait_percent)
            });
        let rss = snapshot
            .memory
            .as_ref()
            .and_then(|memory| memory.rss_bytes.or(memory.working_set_bytes))
            .or_else(|| snapshot.overview.memory.as_ref().and_then(|m| m.rss_bytes))
            .or_else(|| {
                self.local
                    .process
                    .as_ref()
                    .map(|process| process.rss_bytes)
                    .filter(|bytes| *bytes > 0)
            });
        let net_in = snapshot
            .network
            .as_ref()
            .and_then(|network| network.ingress_bytes_per_sec)
            .or(self.derived.net_in_bps);
        let net_out = snapshot
            .network
            .as_ref()
            .and_then(|network| network.egress_bytes_per_sec)
            .or(self.derived.net_out_bps);
        let physics_hz = snapshot
            .physics
            .as_ref()
            .and_then(|physics| physics.step_rate_hz)
            .or(self.derived.physics_hz);
        let queue = snapshot
            .workers
            .as_ref()
            .and_then(|workers| workers.pool.queue_depth)
            .map(|depth| depth as f64);
        self.history
            .tps
            .push(snapshot.server.actual_tps.or(self.derived.tick_rate));
        self.history
            .tick_p50
            .push(tick.p50_ns.map(|value| value as f64));
        self.history
            .tick_p95
            .push(tick.p95_ns.map(|value| value as f64));
        self.history
            .tick_p99
            .push(tick.p99_ns.map(|value| value as f64));
        self.history.cpu_process.push(cpu_process);
        self.history.cpu_owner.push(owner_cpu);
        self.history.owner_wait.push(owner_wait);
        self.history.rss.push(rss.map(|value| value as f64));
        self.history.net_in.push(net_in);
        self.history.net_out.push(net_out);
        self.history.physics_hz.push(physics_hz);
        self.history.queue_depth.push(queue);

        let rows = snapshot
            .profiler
            .as_ref()
            .map(|profiler| &profiler.rows[..])
            .unwrap_or(&[]);
        let names: Vec<String> = rows.iter().map(|row| row.name.clone()).collect();
        self.history.sync_profiler_rows(&names, HISTORY_CAPACITY);
        for row in rows {
            if let Some(series) = self.history.profiler.get_mut(&row.name) {
                series.push(row.p95_ns.map(|value| value as f64));
            }
        }
        self.profiler_selected = self.profiler_selected.min(rows.len().saturating_sub(1));
    }

    fn push_gap(&mut self) {
        self.history.tps.push(None);
        self.history.tick_p50.push(None);
        self.history.tick_p95.push(None);
        self.history.tick_p99.push(None);
        self.history.cpu_process.push(None);
        self.history.cpu_owner.push(None);
        self.history.owner_wait.push(None);
        self.history.rss.push(None);
        self.history.net_in.push(None);
        self.history.net_out.push(None);
        self.history.physics_hz.push(None);
        self.history.queue_depth.push(None);
        for series in self.history.profiler.values_mut() {
            series.push(None);
        }
    }

    pub fn tick(&mut self) {
        if let Some((_, at)) = &self.notice
            && at.elapsed().as_secs_f64() > 8.0
        {
            self.notice = None;
        }
    }

    pub fn scroll_mut(&mut self) -> &mut u16 {
        let index = self.tab.number();
        &mut self.scroll[index]
    }

    pub fn sorted_profiler_rows(&self) -> Vec<&ProfilerRow> {
        let rows = self
            .snapshot()
            .profiler
            .as_ref()
            .map(|profiler| profiler.rows.as_slice())
            .unwrap_or(&[]);
        let mut available: Vec<&ProfilerRow> = rows.iter().collect();
        let key = |row: &&ProfilerRow| -> Option<f64> {
            match self.sort {
                SortMode::P95 => row.p95_ns,
                SortMode::P99 => row.p99_ns,
                SortMode::Max => row.max_ns,
                SortMode::Mean => row.mean_ns,
                SortMode::Total => row.total_ns,
                SortMode::Samples => row.samples,
                SortMode::Name => None,
            }
            .map(|value| value as f64)
        };
        if self.sort == SortMode::Name {
            available.sort_by(|left, right| left.name.cmp(&right.name));
            if self.sort_reverse {
                available.reverse();
            }
            return available;
        }
        let (mut measured, missing): (Vec<_>, Vec<_>) =
            available.into_iter().partition(|row| key(row).is_some());
        measured.sort_by(|left, right| match (key(left), key(right)) {
            (Some(left), Some(right)) => left.total_cmp(&right),
            _ => std::cmp::Ordering::Equal,
        });
        if self.sort_reverse {
            measured.reverse();
        }
        measured.extend(missing);
        measured
    }

    pub fn profiler_trend(&self, name: &str) -> String {
        self.history
            .profiler
            .get(name)
            .map(|series| series.trend(14))
            .unwrap_or_default()
    }

    pub fn note(&self, key: &str) -> Option<&str> {
        self.snapshot().notes.get(key).map(String::as_str)
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Action {
        if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c')) {
            return Action::Quit;
        }
        if self.help {
            match key.code {
                KeyCode::F(1) | KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') => {
                    self.help = false
                }
                KeyCode::Down => self.help_scroll = self.help_scroll.saturating_add(1),
                KeyCode::Up => self.help_scroll = self.help_scroll.saturating_sub(1),
                KeyCode::PageDown => self.help_scroll = self.help_scroll.saturating_add(10),
                KeyCode::PageUp => self.help_scroll = self.help_scroll.saturating_sub(10),
                KeyCode::Home => self.help_scroll = 0,
                KeyCode::End => self.help_scroll = u16::MAX,
                _ => {}
            }
            return Action::None;
        }
        if self.logs.editing_filter {
            match key.code {
                KeyCode::Esc => self.logs.editing_filter = false,
                KeyCode::Enter => {
                    self.logs.editing_filter = false;
                    self.logs.follow = true;
                    self.logs.scroll = 0;
                }
                KeyCode::Backspace => {
                    self.logs.filter.pop();
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.logs.filter.clear();
                }
                KeyCode::Char(character)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && self.logs.filter.chars().count() < 80 =>
                {
                    self.logs.filter.push(character);
                }
                _ => {}
            }
            return Action::None;
        }
        match key.code {
            KeyCode::F(10) | KeyCode::Char('q') => return Action::Quit,
            KeyCode::F(1) | KeyCode::Char('?') => self.help = true,
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
                self.tab = self.tab.next();
                self.clamp_selection();
            }
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
                self.tab = self.tab.previous();
                self.clamp_selection();
            }
            KeyCode::Char(character) if character.is_ascii_digit() => {
                if let Some(number) = character.to_digit(10)
                    && let Some(tab) = Tab::from_number(number as usize)
                {
                    self.tab = tab;
                    self.clamp_selection();
                }
            }
            KeyCode::Char('p') => return Action::TogglePause,
            KeyCode::Char('e') => return Action::Export,
            KeyCode::Char('r') => return Action::Refresh,
            KeyCode::Char('s') => {
                self.sort = self.sort.next();
                self.profiler_selected = 0;
            }
            KeyCode::Char('S') => {
                self.sort_reverse = !self.sort_reverse;
                self.profiler_selected = 0;
            }
            KeyCode::Char('/') if self.tab == Tab::Logs => {
                self.logs.editing_filter = true;
                self.logs.follow = false;
            }
            KeyCode::Char('f') if self.tab == Tab::Logs => {
                self.logs.follow = !self.logs.follow;
                if self.logs.follow {
                    self.logs.scroll = 0;
                }
            }
            KeyCode::Char('c') if self.tab == Tab::Logs => self.logs.clear(),
            KeyCode::Char('g') if self.tab == Tab::Logs => {
                self.logs.follow = false;
                self.logs.scroll = u16::MAX;
            }
            KeyCode::Char('G') if self.tab == Tab::Logs => {
                self.logs.follow = true;
                self.logs.scroll = 0;
            }
            KeyCode::Up => self.scroll_by(1),
            KeyCode::Down => self.scroll_by(-1),
            KeyCode::PageUp => self.scroll_by(10),
            KeyCode::PageDown => self.scroll_by(-10),
            KeyCode::Home => {
                if self.tab == Tab::Logs {
                    self.logs.follow = false;
                    self.logs.scroll = u16::MAX;
                } else {
                    *self.scroll_mut() = u16::MAX;
                }
            }
            KeyCode::End => {
                if self.tab == Tab::Logs {
                    self.logs.follow = true;
                    self.logs.scroll = 0;
                } else {
                    *self.scroll_mut() = 0;
                }
            }
            KeyCode::Enter if self.tab == Tab::Profiler => {
                let count = self.sorted_profiler_rows().len();
                if count > 0 {
                    self.profiler_selected = (self.profiler_selected + 1) % count;
                }
            }
            _ => {}
        }
        Action::None
    }

    fn clamp_selection(&mut self) {
        let count = self.sorted_profiler_rows().len();
        self.profiler_selected = self.profiler_selected.min(count.saturating_sub(1));
    }

    fn scroll_by(&mut self, amount: i32) {
        if self.tab == Tab::Logs {
            if amount > 0 {
                for _ in 0..amount {
                    self.logs.scroll_up();
                }
            } else {
                for _ in 0..(-amount) {
                    self.logs.scroll_down();
                }
            }
            return;
        }
        let scroll = self.scroll_mut();
        if amount > 0 {
            *scroll = scroll.saturating_add(amount as u16);
        } else {
            *scroll = scroll.saturating_sub((-amount) as u16);
        }
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        self.notice = Some((
            if paused {
                "paused: the last snapshot stays on screen; press p to resume".into()
            } else {
                "resumed".into()
            },
            Instant::now(),
        ));
    }
}

fn apply_config_labels(snapshot: &mut Snapshot, config: &crate::config::ServerConfigView) {
    snapshot.server.target_tps = snapshot.server.target_tps.or(config.target_tps);
    snapshot.server.tickrate = snapshot.server.tickrate.or(config.tickrate);
    if snapshot.server.name.is_none() {
        snapshot.server.name = Some("SLRusted".into());
    }
    if snapshot.runtime.is_none() {
        snapshot.runtime = Some(RuntimeSection {
            mode: snapshot.server.runtime_mode.clone(),
            mode_requested: config.runtime_mode.clone(),
            worker_pool: None,
            target_rate: config.tickrate,
            scheduler_decision: None,
        });
    }
}

fn fill_derived_fields(snapshot: &mut Snapshot, derived: &Derived, dt: Option<f64>) {
    if snapshot.overview.ingress_bytes_per_sec.is_none() {
        snapshot.overview.ingress_bytes_per_sec = derived.net_in_bps;
    }
    if snapshot.overview.egress_bytes_per_sec.is_none() {
        snapshot.overview.egress_bytes_per_sec = derived.net_out_bps;
    }
    if let Some(network) = snapshot.network.as_mut() {
        network.ingress_bytes_per_sec = network.ingress_bytes_per_sec.or(derived.net_in_bps);
        network.egress_bytes_per_sec = network.egress_bytes_per_sec.or(derived.net_out_bps);
        network.packets_in_per_sec = network.packets_in_per_sec.or(derived.packets_in_ps);
        network.packets_out_per_sec = network.packets_out_per_sec.or(derived.packets_out_ps);
    }
    if let Some(physics) = snapshot.physics.as_mut() {
        physics.step_rate_hz = physics.step_rate_hz.or(derived.physics_hz);
    }
    if snapshot.overview.tick.missed_deadlines.is_none() {
        snapshot.overview.tick.missed_deadlines = derived
            .missed_deadlines_interval
            .map(|value| value.max(0.0).round() as u64);
    }
    if snapshot.overview.missed_deadlines.is_none() {
        snapshot.overview.missed_deadlines = snapshot.overview.tick.missed_deadlines;
    }
    if let Some(dt) = dt {
        if snapshot.overview.tick.period_ns.is_none() {
            snapshot.overview.tick.period_ns = snapshot
                .server
                .target_tps
                .filter(|rate| *rate > 0.0)
                .map(|rate| (1e9 / rate) as u64);
        }
        let _ = dt;
    }
}

fn ensure_profiler(snapshot: &mut Snapshot, dt: Option<f64>) {
    let tick = snapshot.overview.tick.clone();
    let has_rows = snapshot
        .profiler
        .as_ref()
        .is_some_and(|profiler| !profiler.rows.is_empty());
    if !has_rows && tick.samples.unwrap_or(0) > 0 {
        let source = tick
            .source
            .clone()
            .unwrap_or_else(|| "telemetry histogram".into());
        let row = ProfilerRow {
            name: "game_tick".into(),
            category: Some("gameplay".into()),
            source: Some(source),
            samples: tick.samples,
            mean_ns: tick.mean_ns,
            p50_ns: tick.p50_ns,
            p95_ns: tick.p95_ns,
            p99_ns: tick.p99_ns,
            max_ns: tick.max_ns,
            total_ns: tick
                .mean_ns
                .zip(tick.samples)
                .map(|(mean, samples)| mean.saturating_mul(samples)),
            unit: Some("wall".into()),
            parallel: None,
            deadline_misses: tick.missed_deadlines_total,
        };
        snapshot.profiler = Some(ProfilerSection {
            rows: vec![row],
            window_ns: dt.map(|seconds| (seconds * 1e9) as u64),
            note: Some(
                "histogram-derived gameplay tick; per-subsystem exact profiling needs a profiling build"
                    .into(),
            ),
        });
    }
    if let Some(profiler) = snapshot.profiler.as_mut() {
        for row in &mut profiler.rows {
            if row.name == "game_tick" && row.deadline_misses.is_none() {
                row.deadline_misses = tick.missed_deadlines_total;
            }
        }
    }
    if snapshot.gameplay.is_none() {
        snapshot.gameplay = Some(GameplaySection {
            systems: Vec::new(),
            subsystems: Vec::new(),
            source: None,
        });
    }
}

fn ensure_budget(snapshot: &mut Snapshot, options: &Options, local: &LocalStats) {
    let config = &options.server_config;
    let target_period = config
        .tickrate
        .map(|rate| (1_000_000_000u64).checked_div(u64::from(rate)).unwrap_or(0))
        .filter(|period| *period > 0);
    if snapshot.workers.is_none()
        && (config.runtime_mode.is_some() || config.rapier_workers.is_some())
    {
        snapshot.workers = Some(WorkersSection {
            mode: snapshot.server.runtime_mode.clone(),
            ..WorkersSection::default()
        });
        snapshot.note(
            "workers.pool",
            "the worker pool is not exposed by this server build; only configured labels are shown",
        );
    }
    if let Some(workers) = snapshot.workers.as_mut() {
        workers.budget.gameplay_workers_requested = workers
            .budget
            .gameplay_workers_requested
            .or(config.runtime_workers);
        // The older budget field contained the requested count. Clear it from the actual
        // executor slot for legacy telemetry instead of reading a configured count as measured.
        if workers.budget.phase_aware_cpu.is_none()
            && workers.budget.rapier_workers_requested.is_none()
        {
            workers.budget.rapier_workers_requested = workers.budget.rapier_workers.take();
        }
        workers.budget.rapier_workers_requested = workers
            .budget
            .rapier_workers_requested
            .or(config.rapier_workers);
        workers.budget.logical_cpus = workers
            .budget
            .logical_cpus
            .or_else(|| u32::try_from(local.cores.len()).ok());
        workers.budget.tick_budget_ns = workers.budget.tick_budget_ns.or(target_period);
    }
    if snapshot.memory.is_none()
        && let Some(rss) = local
            .process
            .as_ref()
            .map(|process| process.rss_bytes)
            .filter(|bytes| *bytes > 0)
    {
        snapshot.memory = Some(MemorySection {
            rss_bytes: Some(rss),
            ..MemorySection::default()
        });
    }
    if snapshot.physics.is_none() {
        snapshot.physics = Some(PhysicsSection {
            backend: snapshot.server.physics_backend.clone(),
            rapier_workers: None,
            ..PhysicsSection::default()
        });
    }
}

fn identity(snapshot: &Snapshot) -> Option<(u32, u64)> {
    match (snapshot.server.pid, snapshot.server.started_unix_ms) {
        (Some(pid), Some(started)) => Some((pid, started)),
        _ => None,
    }
}

fn counters_decreased(previous: &Counters, current: &Counters) -> bool {
    macro_rules! decreased {
        ($field:ident) => {
            match (previous.$field, current.$field) {
                (Some(previous), Some(current)) => current < previous,
                _ => false,
            }
        };
    }
    decreased!(bytes_in)
        || decreased!(bytes_out)
        || decreased!(datagrams_in)
        || decreased!(datagrams_out)
        || decreased!(tick_samples)
        || decreased!(steps_total)
        || decreased!(tasks_submitted)
        || decreased!(tasks_executed)
        || decreased!(fallback_total)
}

fn rate(current: Option<u64>, previous: Option<u64>, seconds: f64) -> Option<f64> {
    let (current, previous) = (current?, previous?);
    if current < previous || !seconds.is_finite() || seconds <= 0.0 {
        return None;
    }
    Some((current - previous) as f64 / seconds)
}

// ---------------------------------------------------------------------------------------------
// Diagnostic export
// ---------------------------------------------------------------------------------------------

#[derive(Serialize)]
struct HistoryExport {
    capacity: usize,
    tps: Vec<Option<f64>>,
    tick_p50_ns: Vec<Option<f64>>,
    tick_p95_ns: Vec<Option<f64>>,
    tick_p99_ns: Vec<Option<f64>>,
    process_cpu_percent: Vec<Option<f64>>,
    owner_cpu_percent: Vec<Option<f64>>,
    owner_wait_percent: Vec<Option<f64>>,
    rss_bytes: Vec<Option<f64>>,
    ingress_bytes_per_sec: Vec<Option<f64>>,
    egress_bytes_per_sec: Vec<Option<f64>>,
    physics_hz: Vec<Option<f64>>,
    worker_queue_depth: Vec<Option<f64>>,
    profiler_p95_ns: BTreeMap<String, Vec<Option<f64>>>,
}

#[derive(Serialize)]
struct Export<'a> {
    monitor: &'static str,
    monitor_version: &'static str,
    exported_unix_ms: Option<u64>,
    source: &'a str,
    sources: String,
    connection: String,
    connection_error: Option<&'a str>,
    tab: &'static str,
    restarts: u32,
    snapshot: &'a Snapshot,
    local: &'a LocalStats,
    derived: &'a Derived,
    history: HistoryExport,
}

impl App {
    /// Writes the diagnostic snapshot and returns the path. The file contains only telemetry,
    /// and local OS readings. Raw server logs are omitted because they may contain secrets.
    pub fn export(&self) -> Result<PathBuf, String> {
        let directory = &self.options.export_dir;
        std::fs::create_dir_all(directory)
            .map_err(|error| format!("{}: {error}", directory.display()))?;
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
        let path = directory.join(format!("sl-monitor-{stamp}.json"));
        let history = HistoryExport {
            capacity: HISTORY_CAPACITY,
            tps: series_values(&self.history.tps),
            tick_p50_ns: series_values(&self.history.tick_p50),
            tick_p95_ns: series_values(&self.history.tick_p95),
            tick_p99_ns: series_values(&self.history.tick_p99),
            process_cpu_percent: series_values(&self.history.cpu_process),
            owner_cpu_percent: series_values(&self.history.cpu_owner),
            owner_wait_percent: series_values(&self.history.owner_wait),
            rss_bytes: series_values(&self.history.rss),
            ingress_bytes_per_sec: series_values(&self.history.net_in),
            egress_bytes_per_sec: series_values(&self.history.net_out),
            physics_hz: series_values(&self.history.physics_hz),
            worker_queue_depth: series_values(&self.history.queue_depth),
            // Arbitrary row names are untrusted map keys; do not export them.
            profiler_p95_ns: BTreeMap::new(),
        };
        let mut snapshot = self.snapshot().clone();
        snapshot.logs.clear();
        snapshot.notes.clear();
        let export = Export {
            monitor: "sl-monitor",
            monitor_version: env!("CARGO_PKG_VERSION"),
            exported_unix_ms: sl_telemetry::now_unix_ms(),
            source: self.source_label(),
            sources: self.sources_label(),
            connection: self.connection.label(),
            connection_error: self.connection.detail().map(|(error, _)| error),
            tab: self.tab.title(),
            restarts: self.restarts,
            snapshot: &snapshot,
            local: &self.local,
            derived: &self.derived,
            history,
        };
        let mut value = serde_json::to_value(&export)
            .map_err(|error| format!("serialize diagnostics: {error}"))?;
        redact_untrusted_strings(&mut value);
        let text = serde_json::to_vec_pretty(&value)
            .map_err(|error| format!("serialize diagnostics: {error}"))?;
        std::fs::write(&path, text).map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(path)
    }
}

// Text from telemetry, paths, URLs and errors can contain arbitrary secrets. Only retain
// fixed monitor-owned labels; numeric telemetry and JSON field names remain unchanged.
fn redact_untrusted_strings(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(text) => {
            let safe = matches!(
                text.as_str(),
                "sl-monitor"
                    | "telemetry"
                    | "prometheus"
                    | "log file"
                    | "none"
                    | "connecting"
                    | "live"
                    | "stale"
                    | "disconnected"
                    | "Overview"
                    | "CPU & Workers"
                    | "Gameplay"
                    | "Physics"
                    | "Network"
                    | "Memory"
                    | "Profiler"
                    | "Logs"
            ) || text == env!("CARGO_PKG_VERSION");
            if !safe {
                *text = "[redacted]".into();
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(redact_untrusted_strings),
        serde_json::Value::Object(fields) => fields.values_mut().for_each(redact_untrusted_strings),
        _ => {}
    }
}

fn series_values(series: &Series) -> Vec<Option<f64>> {
    series.values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Options, ServerConfigView};
    use sl_telemetry::schema::TickSection;

    fn options() -> Options {
        Options {
            language: crate::locale::Language::English,
            telemetry_url: Some("http://127.0.0.1:1/v1/snapshot".into()),
            metrics_url: None,
            config_path: None,
            interval: std::time::Duration::from_millis(1000),
            export_dir: std::env::temp_dir(),
            pid: None,
            log_path: None,
            check: false,
            json: false,
            server_config: ServerConfigView {
                tickrate: Some(60),
                target_tps: Some(60.0),
                runtime_mode: Some("auto".into()),
                ..ServerConfigView::default()
            },
        }
    }

    fn data(snapshot: Snapshot, at: Instant) -> PollData {
        PollData {
            snapshot,
            source: SourceKind::Telemetry,
            at,
            fetch_ms: 1,
            local: LocalStats::default(),
            log_tail: Vec::new(),
        }
    }

    #[test]
    fn local_settings_do_not_look_like_a_live_worker_runtime() {
        let mut snapshot = Snapshot::empty();
        let opts = options();
        apply_config_labels(&mut snapshot, &opts.server_config);
        ensure_budget(&mut snapshot, &opts, &LocalStats::default());
        let runtime = snapshot.runtime.unwrap();
        assert_eq!(runtime.mode, None);
        assert_eq!(runtime.mode_requested.as_deref(), Some("auto"));
        assert_eq!(snapshot.workers.unwrap().pool.total, None);
    }

    #[test]
    fn legacy_budget_never_presents_requested_rapier_workers_as_actual() {
        let mut snapshot = Snapshot::empty();
        let mut opts = options();
        opts.server_config.rapier_workers = Some(3);
        ensure_budget(&mut snapshot, &opts, &LocalStats::default());
        let budget = &mut snapshot.workers.as_mut().unwrap().budget;
        assert_eq!(budget.rapier_workers, None);
        assert_eq!(budget.rapier_workers_requested, Some(3));
        budget.rapier_workers_requested = None;
        budget.rapier_workers = Some(4);
        ensure_budget(&mut snapshot, &opts, &LocalStats::default());
        let budget = &snapshot.workers.as_ref().unwrap().budget;
        assert_eq!(budget.rapier_workers, None);
        assert_eq!(budget.rapier_workers_requested, Some(4));
    }

    #[test]
    fn rates_use_counter_deltas_not_cumulative_totals() {
        let start = Instant::now();
        let mut app = App::new(options());
        let mut first = Snapshot::empty();
        first.overview.tick.samples = Some(100);
        first.network = Some(sl_telemetry::NetworkSection {
            bytes_in_total: Some(1_000),
            ..Default::default()
        });
        app.apply(PollResult::Data(Box::new(data(first, start))));
        let mut second = Snapshot::empty();
        second.overview.tick.samples = Some(160);
        second.network = Some(sl_telemetry::NetworkSection {
            bytes_in_total: Some(3_000),
            ..Default::default()
        });
        let later = start + std::time::Duration::from_secs(2);
        app.apply(PollResult::Data(Box::new(data(second, later))));
        assert_eq!(app.derived.tick_rate, Some(30.0));
        assert_eq!(app.derived.net_in_bps, Some(1_000.0));
        assert_eq!(app.snapshot().server.actual_tps, Some(30.0));
    }

    #[test]
    fn network_cpu_uses_cpu_counter_delta_and_survives_resets() {
        let start = Instant::now();
        let mut app = App::new(options());
        let sample = |cpu, wall| {
            let mut s = Snapshot::empty();
            s.network = Some(sl_telemetry::NetworkSection {
                transport: Some(sl_telemetry::schema::NetworkTransportSection {
                    cpu_ns_total: cpu,
                    cpu_sample_wall_ns: wall,
                    work_wall_ns_total: Some(999_999_999),
                    ..Default::default()
                }),
                ..Default::default()
            });
            s
        };
        app.apply(PollResult::Data(Box::new(data(
            sample(Some(100), Some(1_000_000_000)),
            start,
        ))));
        assert_eq!(app.derived.network_cpu_percent, None);
        app.apply(PollResult::Data(Box::new(data(
            sample(Some(500_000_100), Some(3_000_000_000)),
            start + std::time::Duration::from_secs(2),
        ))));
        assert_eq!(app.derived.network_cpu_percent, Some(25.0));
        app.apply(PollResult::Data(Box::new(data(
            sample(Some(500_000_100), Some(3_000_000_000)),
            start + std::time::Duration::from_millis(2500),
        ))));
        assert_eq!(app.derived.network_cpu_percent, None);
        app.apply(PollResult::Data(Box::new(data(
            sample(Some(1), Some(4_000_000_000)),
            start + std::time::Duration::from_secs(3),
        ))));
        assert_eq!(app.derived.network_cpu_percent, None);
    }

    #[test]
    fn failure_keeps_the_last_snapshot_and_marks_it_stale() {
        let start = Instant::now();
        let mut app = App::new(options());
        let mut snapshot = Snapshot::empty();
        snapshot.overview.tick = TickSection {
            samples: Some(60),
            p95_ns: Some(2_000_000),
            ..TickSection::default()
        };
        app.apply(PollResult::Data(Box::new(data(snapshot, start))));
        let kept = app.snapshot().overview.tick.p95_ns;
        for attempt in 1..=3u32 {
            app.apply(PollResult::Failure {
                error: "connection refused".into(),
                at: start + std::time::Duration::from_secs(u64::from(attempt)),
                local: LocalStats::default(),
                failures: attempt,
            });
        }
        assert_eq!(app.snapshot().overview.tick.p95_ns, kept);
        assert!(matches!(app.connection, Connection::Disconnected { .. }));
        assert!(app.last_error.is_some());
    }

    #[test]
    fn restart_resets_history() {
        let start = Instant::now();
        let mut app = App::new(options());
        let mut first = Snapshot::empty();
        first.server.pid = Some(1);
        first.server.started_unix_ms = Some(10);
        first.overview.tick.samples = Some(10);
        app.apply(PollResult::Data(Box::new(data(first, start))));
        assert_eq!(app.history.tps.len(), 1);
        let mut second = Snapshot::empty();
        second.server.pid = Some(2);
        second.server.started_unix_ms = Some(20);
        app.apply(PollResult::Data(Box::new(data(
            second,
            start + std::time::Duration::from_secs(1),
        ))));
        assert_eq!(app.restarts, 1);
        assert_eq!(app.history.tps.len(), 1);
    }

    #[test]
    fn help_scroll_does_not_change_tab_or_log_position() {
        let mut app = App::new(options());
        app.tab = Tab::Logs;
        app.help = true;
        app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.help_scroll, 1);
        assert_eq!(app.logs.scroll, 0);
        app.on_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(app.help_scroll, 0);
    }

    #[test]
    fn local_process_creation_time_detects_pid_reuse_across_sources() {
        let start = Instant::now();
        let mut app = App::new(options());
        let mut snapshot = Snapshot::empty();
        snapshot.server.pid = Some(42);
        snapshot.server.started_unix_ms = Some(10_123);
        let mut first = data(snapshot.clone(), start);
        first.local.process = Some(crate::local::LocalProcess {
            pid: 42,
            start_unix_secs: 10,
            ..Default::default()
        });
        app.apply(PollResult::Data(Box::new(first)));
        snapshot.server.started_unix_ms = Some(20_000);
        let mut second = data(snapshot, start + std::time::Duration::from_secs(1));
        second.source = SourceKind::Prometheus;
        second.local.process = Some(crate::local::LocalProcess {
            pid: 42,
            start_unix_secs: 20,
            ..Default::default()
        });
        app.apply(PollResult::Data(Box::new(second)));
        assert_eq!(app.restarts, 1);
        assert_eq!(app.history.tps.len(), 1);
    }

    #[test]
    fn switching_sources_keeps_history_and_same_pid_restart_is_detected() {
        let start = Instant::now();
        let mut app = App::new(options());
        let mut snapshot = Snapshot::empty();
        snapshot.server.pid = Some(42);
        snapshot.server.started_unix_ms = Some(10_123);
        app.apply(PollResult::Data(Box::new(data(snapshot.clone(), start))));
        snapshot.server.started_unix_ms = Some(10_000);
        let mut fallback = data(snapshot.clone(), start + std::time::Duration::from_secs(1));
        fallback.source = SourceKind::Prometheus;
        app.apply(PollResult::Data(Box::new(fallback)));
        assert_eq!(app.restarts, 0);
        assert_eq!(app.history.tps.len(), 2);
        snapshot.server.started_unix_ms = Some(20_123);
        app.apply(PollResult::Data(Box::new(data(
            snapshot,
            start + std::time::Duration::from_secs(2),
        ))));
        assert_eq!(app.restarts, 1);
        assert_eq!(app.history.tps.len(), 1);
    }

    #[test]
    fn same_process_survives_disconnect_and_pid_reuse_resets_history() {
        let start = Instant::now();
        let mut app = App::new(options());
        let mut snapshot = Snapshot::empty();
        snapshot.server.pid = Some(42);
        snapshot.server.started_unix_ms = Some(100);
        for second in 0..600 {
            app.apply(PollResult::Data(Box::new(data(
                snapshot.clone(),
                start + std::time::Duration::from_secs(second),
            ))));
        }
        app.apply(PollResult::Failure {
            error: "offline".into(),
            at: start + std::time::Duration::from_secs(600),
            local: LocalStats::default(),
            failures: 1,
        });
        app.apply(PollResult::Data(Box::new(data(
            snapshot.clone(),
            start + std::time::Duration::from_secs(601),
        ))));
        assert_eq!(app.restarts, 0);
        assert_eq!(app.history.tps.len(), HISTORY_CAPACITY);
        snapshot.server.started_unix_ms = Some(200);
        app.apply(PollResult::Data(Box::new(data(
            snapshot,
            start + std::time::Duration::from_secs(602),
        ))));
        assert_eq!(app.restarts, 1);
        assert_eq!(app.history.tps.len(), 1);
    }

    #[test]
    fn export_writes_json_without_touching_the_snapshot_file() {
        let mut options = options();
        let directory = std::env::temp_dir().join("sl-monitor-export-test");
        options.export_dir = directory.clone();
        let mut app = App::new(options);
        let entry = sl_telemetry::LogEntry {
            text: "secret-token-example".into(),
            ..Default::default()
        };
        app.telemetry.snapshot.logs.push(entry.clone());
        app.telemetry.snapshot.server.name = Some("secret-token-example".into());
        app.telemetry
            .snapshot
            .notes
            .insert("secret-token-example".into(), "secret-token-example".into());
        app.options.telemetry_url = Some("http://127.0.0.1:9700/?secret-token-example".into());
        app.logs.push(entry);
        let path = app.export().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"monitor\": \"sl-monitor\""));
        assert!(!text.contains("secret-token-example"));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&directory);
    }
}
