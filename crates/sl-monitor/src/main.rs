//! Terminal entry point for `sl-monitor`.

use std::error::Error;
use std::io::{self, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{self, Event, KeyEventKind};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, SetTitle, disable_raw_mode, enable_raw_mode,
};
use sl_monitor::app::{Action, App};
use sl_monitor::config::{self, Parsed};
use sl_monitor::source::{PollResult, Poller};

const DRAW_INTERVAL: Duration = Duration::from_millis(200);
const EVENT_POLL: Duration = Duration::from_millis(60);

fn main() -> Result<(), Box<dyn Error>> {
    let options = match config::parse(std::env::args().skip(1)) {
        Parsed::Run(options) => options,
        Parsed::Help(text) => {
            println!("{text}");
            return Ok(());
        }
        Parsed::Version(text) => {
            println!("{text}");
            return Ok(());
        }
        Parsed::Error(error) => {
            eprintln!("{error}\n\n{}", config::usage());
            std::process::exit(2);
        }
    };

    if options.check {
        match sl_monitor::source::probe_once(&options) {
            Ok(data) => {
                if options.json {
                    println!("{}", serde_json::to_string_pretty(&data.snapshot)?);
                } else {
                    let snapshot = &data.snapshot;
                    println!(
                        "source={} fetch={}ms schema={} pid={:?} uptime={} target={:?} tps={:?}",
                        data.source.title(),
                        data.fetch_ms,
                        snapshot.schema_version,
                        snapshot.server.pid,
                        sl_monitor::model::fmt_uptime(snapshot.server.uptime_secs),
                        snapshot.server.target_tps,
                        snapshot.server.actual_tps,
                    );
                    println!(
                        "players connected={:?} real={:?} dummies={:?}",
                        snapshot.server.players.connected,
                        snapshot.server.players.real,
                        snapshot.server.players.dummies
                    );
                    println!(
                        "tick p50={} p95={} p99={} max={} missed_total={:?}",
                        sl_monitor::model::fmt_ns(snapshot.overview.tick.p50_ns),
                        sl_monitor::model::fmt_ns(snapshot.overview.tick.p95_ns),
                        sl_monitor::model::fmt_ns(snapshot.overview.tick.p99_ns),
                        sl_monitor::model::fmt_ns(snapshot.overview.tick.max_ns),
                        snapshot.overview.tick.missed_deadlines_total,
                    );
                    println!(
                        "workers={} physics={} gameplay={} profiler_rows={} notes={}",
                        snapshot.workers.is_some(),
                        snapshot.physics.is_some(),
                        snapshot.gameplay.is_some(),
                        snapshot
                            .profiler
                            .as_ref()
                            .map_or(0, |profiler| profiler.rows.len()),
                        snapshot.notes.len()
                    );
                }
            }
            Err(error) => {
                eprintln!("check failed: {error}");
                std::process::exit(1);
            }
        }
        return Ok(());
    }

    let mut terminal = TerminalGuard::enter()?;
    let (sender, receiver) = mpsc::sync_channel::<PollResult>(8);
    let mut poller = Poller::spawn((*options).clone(), sender);
    let mut app = App::new(*options);
    let mut last_draw = Instant::now();
    let mut pending_export: Option<String> = None;

    terminal
        .terminal
        .draw(|frame| sl_monitor::ui::render(frame, &mut app))?;

    'outer: loop {
        while event::poll(EVENT_POLL)? {
            let event = event::read()?;
            match event {
                Event::Key(key) if key.kind == KeyEventKind::Press => match app.on_key(key) {
                    Action::Quit => break 'outer,
                    Action::Export => match app.export() {
                        Ok(path) => pending_export = Some(path.display().to_string()),
                        Err(error) => {
                            app.notice = Some((format!("export failed: {error}"), Instant::now()))
                        }
                    },
                    Action::TogglePause => {
                        let paused = !app.paused;
                        poller.set_paused(paused);
                        app.set_paused(paused);
                    }
                    Action::Refresh => poller.request_refresh(),
                    Action::None => {}
                },
                Event::Resize(_, _) => {}
                _ => {}
            }
        }
        while let Ok(result) = receiver.try_recv() {
            app.apply(result);
        }
        app.tick();
        if last_draw.elapsed() >= DRAW_INTERVAL {
            last_draw = Instant::now();
            terminal
                .terminal
                .draw(|frame| sl_monitor::ui::render(frame, &mut app))?;
        }
    }

    poller.stop();
    drop(poller);
    terminal.restore()?;
    if let Some(path) = pending_export {
        println!("diagnostic snapshot written to {path}");
    }
    Ok(())
}

/// Owns the alternate screen and restores it on both normal exit and unwind.
struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<io::Stdout>>,
    active: bool,
}

impl TerminalGuard {
    fn enter() -> Result<Self, Box<dyn Error>> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, SetTitle("sl-monitor"))?;
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend)?;
        terminal.clear()?;
        let previous_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = disable_raw_mode();
            let mut stdout = io::stdout();
            let _ = execute!(stdout, LeaveAlternateScreen, SetTitle("slrusted"));
            let _ = stdout.flush();
            previous_hook(info);
        }));
        Ok(Self {
            terminal,
            active: true,
        })
    }

    fn restore(&mut self) -> io::Result<()> {
        if self.active {
            self.active = false;
            disable_raw_mode()?;
            execute!(
                self.terminal.backend_mut(),
                LeaveAlternateScreen,
                SetTitle("slrusted")
            )?;
            self.terminal.show_cursor()?;
        }
        Ok(())
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}
