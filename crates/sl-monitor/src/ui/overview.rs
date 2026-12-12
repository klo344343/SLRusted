//! The at-a-glance page.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::App;
use crate::model::{NA, fmt_bytes, fmt_ns, fmt_percent, fmt_rate, fmt_uptime};
use crate::ui::widgets::{
    CYAN, DIM, GREEN, RED, TEXT, YELLOW, kv, kv_colored, memory_color, panel, render_gauge,
    render_graph, tps_color, usage_color,
};

pub fn render(frame: &mut Frame, area: Rect, app: &mut App) {
    let wide = area.width >= 100;
    if wide {
        let columns = Layout::horizontal([Constraint::Percentage(54), Constraint::Percentage(46)])
            .split(area);
        let left = Layout::vertical([
            Constraint::Length(5),
            Constraint::Min(10),
            Constraint::Length(9),
        ])
        .split(columns[0]);
        let right = Layout::vertical([
            Constraint::Length(9),
            Constraint::Min(8),
            Constraint::Length(6),
        ])
        .split(columns[1]);
        render_tps(frame, left[0], app);
        render_tick(frame, left[1], app);
        render_runtime(frame, left[2], app);
        render_health(frame, right[0], app);
        render_graph(
            frame,
            right[1],
            &app.history.tick_p95,
            "Game tick p95".into(),
            YELLOW,
            app.snapshot()
                .overview
                .tick
                .period_ns
                .map(|value| value as f64),
            "ns",
        );
        render_graph(
            frame,
            right[2],
            &app.history.net_out,
            "Egress".into(),
            GREEN,
            None,
            "B/s",
        );
    } else {
        let rows = Layout::vertical([
            Constraint::Length(5),
            Constraint::Percentage(38),
            Constraint::Percentage(34),
            Constraint::Min(6),
        ])
        .split(area);
        render_tps(frame, rows[0], app);
        render_tick(frame, rows[1], app);
        render_health(frame, rows[2], app);
        render_graph(
            frame,
            rows[3],
            &app.history.tps,
            "TPS history".into(),
            tps_color(
                app.snapshot().server.actual_tps,
                effective_target(&app.snapshot().server),
            ),
            effective_target(&app.snapshot().server),
            "Hz",
        );
    }
}

fn render_tps(frame: &mut Frame, area: Rect, app: &App) {
    let snapshot = app.snapshot();
    let actual = snapshot.server.actual_tps.or(app.derived.tick_rate);
    let target = effective_target(&snapshot.server);
    let ratio = match (actual, target) {
        (Some(actual), Some(target)) if target > 0.0 => Some(actual / target),
        _ => None,
    };
    let label = match (actual, target) {
        (Some(actual), Some(target)) => {
            format!(
                "{actual:>6.2} / {target:.0} TPS   {}{}",
                readiness(ratio),
                if snapshot.server.idle == Some(true) {
                    " · idle"
                } else {
                    ""
                }
            )
        }
        (Some(actual), None) => format!("{actual:>6.2} TPS"),
        _ => "N/A — no tick measurement".to_owned(),
    };
    render_gauge(
        frame,
        area,
        "TARGET TPS",
        ratio,
        label,
        tps_color(actual, target),
    );
}

fn effective_target(server: &sl_telemetry::ServerSection) -> Option<f64> {
    server.effective_target_tps.or_else(|| {
        // Older servers only expose the normal target, which is invalid in idle mode.
        (server.idle != Some(true))
            .then_some(server.target_tps)
            .flatten()
    })
}

fn readiness(ratio: Option<f64>) -> &'static str {
    match ratio {
        Some(ratio) if ratio >= 0.98 => "on target",
        Some(ratio) if ratio >= 0.90 => "below target",
        Some(_) => "deadline pressure",
        None => "target unknown",
    }
}

fn render_tick(frame: &mut Frame, area: Rect, app: &mut App) {
    let tick = app.snapshot().overview.tick.clone();
    let target = app.snapshot().server.target_tps;
    let mut lines = vec![
        kv_colored(
            "p50 / p95 / p99",
            format!(
                "{} / {} / {}",
                fmt_ns(tick.p50_ns),
                fmt_ns(tick.p95_ns),
                fmt_ns(tick.p99_ns)
            ),
            YELLOW,
        ),
        kv(
            "mean / max",
            format!("{} / {}", fmt_ns(tick.mean_ns), fmt_ns(tick.max_ns)),
        ),
        kv(
            "samples",
            tick.samples
                .map_or_else(|| NA.to_owned(), crate::model::format_count),
        ),
        kv_colored(
            "missed (interval)",
            tick.missed_deadlines
                .map_or_else(|| NA.to_owned(), crate::model::format_count),
            if tick.missed_deadlines.is_some_and(|count| count > 0) {
                RED
            } else {
                DIM
            },
        ),
        kv(
            "missed (total)",
            tick.missed_deadlines_total
                .map_or_else(|| NA.to_owned(), crate::model::format_count),
        ),
        kv(
            "deadline",
            tick.period_ns
                .map_or_else(|| NA.to_owned(), |value| fmt_ns(Some(value))),
        ),
        kv(
            "source",
            tick.source.clone().unwrap_or_else(|| NA.to_owned()),
        ),
        Line::from(Span::styled(
            target.map_or_else(
                || "tick period unknown: no tickrate in the server config".to_owned(),
                |target| format!("configured target {target:.0} TPS"),
            ),
            Style::default().fg(DIM),
        )),
    ];
    let block = panel(Line::from(crate::locale::tr("GAME TICK LATENCY")));
    let visible = area.height.saturating_sub(2) as usize;
    let offset = (app.scroll[0] as usize).min(lines.len().saturating_sub(visible.max(1)));
    lines.drain(..offset.min(lines.len()));
    let paragraph = Paragraph::new(lines)
        .block(block)
        .style(Style::default().fg(TEXT));
    frame.render_widget(paragraph, area);
}

fn render_runtime(frame: &mut Frame, area: Rect, app: &App) {
    let snapshot = app.snapshot();
    let runtime = snapshot.runtime.as_ref();
    let mut lines = Vec::new();
    lines.push(kv_colored(
        "runtime mode",
        runtime
            .and_then(|runtime| runtime.mode.clone())
            .or_else(|| snapshot.server.runtime_mode.clone())
            .unwrap_or_else(|| NA.to_owned()),
        CYAN,
    ));
    lines.push(kv(
        "runtime requested",
        runtime
            .and_then(|runtime| runtime.mode_requested.clone())
            .unwrap_or_else(|| NA.to_owned()),
    ));
    lines.push(kv(
        "worker pool",
        runtime.and_then(|runtime| runtime.worker_pool).map_or_else(
            || NA.to_owned(),
            |armed| if armed { "armed" } else { "sequential" }.into(),
        ),
    ));
    lines.push(kv(
        "physics backend",
        snapshot
            .server
            .physics_backend
            .clone()
            .unwrap_or_else(|| NA.to_owned()),
    ));
    lines.push(kv(
        "idle",
        snapshot
            .server
            .idle
            .map_or_else(|| NA.to_owned(), |idle| idle.to_string()),
    ));
    lines.push(kv(
        "round",
        match (
            snapshot.server.round_started,
            snapshot.server.round_timer_secs,
        ) {
            (Some(started), Some(timer)) => {
                format!(
                    "{} · timer {timer}s",
                    if started { "running" } else { "lobby" }
                )
            }
            (Some(started), None) => (if started { "running" } else { "lobby" }).to_owned(),
            _ => NA.to_owned(),
        },
    ));
    lines.push(kv(
        "rounds completed",
        snapshot
            .server
            .rounds_completed
            .map_or_else(|| NA.to_owned(), |rounds| rounds.to_string()),
    ));
    lines.push(kv("uptime", fmt_uptime(snapshot.server.uptime_secs)));
    lines.push(kv(
        "telemetry build",
        snapshot
            .telemetry
            .build_ns
            .map_or_else(|| NA.to_owned(), |value| fmt_ns(Some(value))),
    ));
    lines.push(kv(
        "fetch / schema",
        format!(
            "{} · v{}",
            app.telemetry
                .fetch_ms
                .map_or_else(|| NA.to_owned(), |ms| format!("{ms} ms")),
            snapshot.schema_version
        ),
    ));
    let block = panel(Line::from(crate::locale::tr("RUNTIME")));
    let visible = area.height.saturating_sub(2) as usize;
    let offset = (app.scroll[0] as usize).min(lines.len().saturating_sub(visible.max(1)));
    let lines = lines.split_off(offset.min(lines.len()));
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .style(Style::default().fg(TEXT)),
        area,
    );
}

fn render_health(frame: &mut Frame, area: Rect, app: &App) {
    let snapshot = app.snapshot();
    let players = &snapshot.server.players;
    let cpu = snapshot.overview.cpu.as_ref();
    let process_cpu = cpu.and_then(|cpu| cpu.process_percent).or_else(|| {
        app.local
            .process
            .as_ref()
            .map(|process| process.cpu_percent)
            .filter(|value| value.is_finite())
    });
    let owner_cpu = cpu.and_then(|cpu| cpu.owner_percent);
    let owner_wait = cpu.and_then(|cpu| cpu.owner_wait_percent);
    let rss = snapshot
        .memory
        .as_ref()
        .and_then(|memory| memory.rss_bytes.or(memory.working_set_bytes))
        .or_else(|| snapshot.overview.memory.as_ref().and_then(|m| m.rss_bytes));
    let system_used = app.local.used_memory_bytes;
    let system_total = app.local.total_memory_bytes;
    let net_in = snapshot
        .network
        .as_ref()
        .and_then(|network| network.ingress_bytes_per_sec)
        .or(app.derived.net_in_bps);
    let net_out = snapshot
        .network
        .as_ref()
        .and_then(|network| network.egress_bytes_per_sec)
        .or(app.derived.net_out_bps);

    let mut lines = vec![
        kv_colored(
            "players real",
            format!(
                "{}  (dummies {} · connected {} / {})",
                players
                    .real
                    .map_or_else(|| NA.to_owned(), |value| value.to_string()),
                players
                    .dummies
                    .map_or_else(|| NA.to_owned(), |value| value.to_string()),
                players
                    .connected
                    .map_or_else(|| NA.to_owned(), |value| value.to_string()),
                players
                    .max
                    .map_or_else(|| NA.to_owned(), |value| value.to_string()),
            ),
            GREEN,
        ),
        kv_colored(
            "process CPU",
            fmt_percent(process_cpu),
            usage_color(process_cpu),
        ),
        kv_colored("owner CPU", fmt_percent(owner_cpu), usage_color(owner_cpu)),
        kv_colored(
            "owner wait (≤)",
            fmt_percent(owner_wait),
            owner_wait.map_or(DIM, |value| if value >= 50.0 { YELLOW } else { GREEN }),
        ),
        kv_colored(
            "system CPU",
            fmt_percent(Some(app.local.global_cpu_percent).filter(|v| v.is_finite())),
            usage_color(Some(app.local.global_cpu_percent).filter(|v| v.is_finite())),
        ),
        kv_colored(
            "RSS / working set",
            format!(
                "{} / {}",
                fmt_bytes(rss),
                fmt_bytes(
                    snapshot
                        .memory
                        .as_ref()
                        .and_then(|memory| memory.working_set_bytes)
                )
            ),
            memory_color(rss.unwrap_or(0), system_total),
        ),
        kv(
            "system memory",
            format!(
                "{} / {}",
                fmt_bytes(Some(system_used)),
                fmt_bytes(Some(system_total))
            ),
        ),
        kv(
            "net in / out",
            format!("{} / {}", fmt_rate(net_in), fmt_rate(net_out)),
        ),
    ];
    lines.push(Line::from(vec![
        Span::styled("memory bar       ", Style::default().fg(DIM)),
        Span::styled(
            crate::model::block_bar(
                if system_total == 0 {
                    0.0
                } else {
                    system_used as f64 / system_total as f64
                },
                24,
            ),
            Style::default().fg(memory_color(system_used, system_total)),
        ),
    ]));
    let block = panel(Line::from(crate::locale::tr("SERVER HEALTH")));
    let visible = area.height.saturating_sub(2) as usize;
    let offset = (app.scroll[0] as usize).min(lines.len().saturating_sub(visible.max(1)));
    let lines = lines.split_off(offset.min(lines.len()));
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .style(Style::default().fg(TEXT)),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_uses_effective_target_and_old_idle_is_unknown() {
        let mut server = sl_telemetry::ServerSection {
            target_tps: Some(60.0),
            idle: Some(true),
            effective_target_tps: Some(1.0),
            ..Default::default()
        };
        assert_eq!(effective_target(&server), Some(1.0));
        assert_eq!(tps_color(Some(1.0), effective_target(&server)), GREEN);
        server.effective_target_tps = None;
        assert_eq!(effective_target(&server), None);
    }
}
