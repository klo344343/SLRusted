//! CPU, owner thread, worker pool, budgets and fallback reasons.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use crate::app::App;
use crate::model::{NA, block_bar, fmt_bytes, fmt_count, fmt_ns, fmt_percent};
use crate::ui::widgets::{
    CYAN, DIM, GREEN, MAGENTA, TEXT, YELLOW, core_line, kv, kv_colored, memory_color, panel,
    usage_color,
};

pub fn render(frame: &mut Frame, area: Rect, app: &mut App) {
    let compact = area.height < 30;
    let columns = area.width >= 110;
    if columns {
        let half = Layout::horizontal([Constraint::Percentage(58), Constraint::Percentage(42)])
            .split(area);
        let left = Layout::vertical([
            Constraint::Min(6),
            Constraint::Length(9),
            Constraint::Min(6),
        ])
        .split(half[0]);
        let right = Layout::vertical([
            Constraint::Length(9),
            Constraint::Length(9),
            Constraint::Min(6),
        ])
        .split(half[1]);
        render_cores(frame, left[0], app);
        render_process(frame, left[1], app);
        render_occupancy(frame, left[2], app);
        render_budget(frame, right[0], app);
        render_pool(frame, right[1], app);
        render_fallbacks(frame, right[2], app);
    } else {
        let constraints = if compact {
            vec![
                Constraint::Percentage(28),
                Constraint::Percentage(26),
                Constraint::Percentage(24),
                Constraint::Percentage(22),
            ]
        } else {
            vec![
                Constraint::Length(8),
                Constraint::Length(8),
                Constraint::Min(6),
                Constraint::Length(7),
            ]
        };
        let rows = Layout::vertical(constraints).split(area);
        render_cores(frame, rows[0], app);
        render_process(frame, rows[1], app);
        let middle = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(rows[2]);
        render_pool(frame, middle[0], app);
        render_budget(frame, middle[1], app);
        render_fallbacks(frame, rows[3], app);
    }
}

fn render_cores(frame: &mut Frame, area: Rect, app: &mut App) {
    let cores = &app.local.cores;
    let inner_height = area.height.saturating_sub(2) as usize;
    if cores.is_empty() {
        let block = panel(Line::from(crate::locale::tr("LOGICAL CPUS")));
        frame.render_widget(
            Paragraph::new(vec![crate::model::message(
                "N/A — the monitor could not read logical processors",
                DIM,
            )])
            .block(block),
            area,
        );
        return;
    }
    let columns = if area.width >= 116 {
        3
    } else if area.width >= 76 {
        2
    } else {
        1
    };
    let inner_width = area.width.saturating_sub(2);
    let cell_width = (inner_width as usize / columns).max(18);
    let rows_total = cores.len().div_ceil(columns);
    let offset = (app.scroll[1] as usize).min(rows_total.saturating_sub(inner_height.max(1)));
    let mut visible_rows = Vec::new();
    for row in 0..rows_total {
        if row < offset || row >= offset + inner_height.max(1) {
            continue;
        }
        let mut cells = Vec::new();
        for column in 0..columns {
            let index = row * columns + column;
            let Some(core) = cores.get(index) else {
                continue;
            };
            cells.push(
                Paragraph::new(vec![core_line(
                    &core.name,
                    core.usage_percent,
                    cell_width.saturating_sub(2),
                )])
                .style(Style::default().fg(TEXT)),
            );
        }
        visible_rows.push((row, cells));
    }
    let block = panel(Line::from(format!(
        "LOGICAL CPUS  {} cores  system {}",
        cores.len(),
        fmt_percent(Some(app.local.global_cpu_percent).filter(|value| value.is_finite()))
    )));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let row_height = 1;
    for (visible_index, (_, cells)) in visible_rows.iter().enumerate() {
        let y = inner.y + visible_index as u16 * row_height;
        if y >= inner.y + inner.height {
            break;
        }
        for (column, paragraph) in cells.iter().enumerate() {
            let x = inner.x + column as u16 * cell_width as u16;
            if x >= inner.x + inner.width {
                break;
            }
            let rect = Rect {
                x,
                y,
                width: (cell_width as u16).min(inner.x + inner.width - x),
                height: 1,
            };
            frame.render_widget(paragraph.clone(), rect);
        }
    }
    if rows_total > inner_height {
        let more = format!(
            "… {} more (scroll ↑/↓)",
            rows_total.saturating_sub(inner_height)
        );
        let rect = Rect {
            x: inner.x,
            y: inner.y + inner.height.saturating_sub(1),
            width: inner.width.min(more.len() as u16),
            height: 1,
        };
        frame.render_widget(
            Paragraph::new(Line::from(more))
                .style(Style::default().fg(DIM).bg(crate::ui::widgets::PANEL_BG)),
            rect,
        );
    }
}

fn render_process(frame: &mut Frame, area: Rect, app: &App) {
    let snapshot = app.snapshot();
    let cpu = snapshot.overview.cpu.as_ref();
    let process = cpu.and_then(|cpu| cpu.process_percent).or_else(|| {
        app.local
            .process
            .as_ref()
            .map(|process| process.cpu_percent)
            .filter(|value| value.is_finite())
    });
    let owner = cpu.and_then(|cpu| cpu.owner_percent);
    let wait = cpu.and_then(|cpu| cpu.owner_wait_percent);
    let rss = snapshot
        .memory
        .as_ref()
        .and_then(|memory| memory.rss_bytes.or(memory.working_set_bytes))
        .or_else(|| app.local.process.as_ref().map(|process| process.rss_bytes));
    let mut lines = vec![
        kv("network CPU", fmt_percent(app.derived.network_cpu_percent)),
        kv(
            "network CPU total",
            fmt_ns(
                snapshot
                    .network
                    .as_ref()
                    .and_then(|n| n.transport.as_ref())
                    .and_then(|t| t.cpu_ns_total),
            ),
        ),
        kv(
            "network wall work",
            fmt_ns(
                snapshot
                    .network
                    .as_ref()
                    .and_then(|n| n.transport.as_ref())
                    .and_then(|t| t.work_wall_ns_total),
            ),
        ),
        kv(
            "network wall wait",
            fmt_ns(
                snapshot
                    .network
                    .as_ref()
                    .and_then(|n| n.transport.as_ref())
                    .and_then(|t| t.wait_wall_ns_total),
            ),
        ),
        kv_colored(
            "pid",
            snapshot
                .server
                .pid
                .map_or_else(|| NA.to_owned(), |pid| pid.to_string()),
            CYAN,
        ),
        kv_colored("process CPU", fmt_percent(process), usage_color(process)),
        kv_colored("owner CPU", fmt_percent(owner), usage_color(owner)),
        kv_colored(
            "owner wait (≤)",
            fmt_percent(wait),
            wait.map_or(DIM, |value| if value >= 50.0 { YELLOW } else { GREEN }),
        ),
        kv_colored(
            "RSS",
            fmt_bytes(rss),
            memory_color(rss.unwrap_or(0), app.local.total_memory_bytes),
        ),
        kv(
            "owner CPU total",
            fmt_ns(cpu.and_then(|cpu| cpu.owner_cpu_ns_total)),
        ),
        kv(
            "process CPU total",
            fmt_ns(cpu.and_then(|cpu| cpu.process_cpu_ns_total)),
        ),
        kv(
            "CPU clock",
            cpu.and_then(|cpu| cpu.clock_source.clone())
                .unwrap_or_else(|| NA.to_owned()),
        ),
    ];
    let visible = area.height.saturating_sub(2) as usize;
    let offset = (app.scroll[1] as usize).min(lines.len().saturating_sub(visible.max(1)));
    lines = lines.split_off(offset.min(lines.len()));
    let block = panel(Line::from(crate::locale::tr("PROCESS & OWNER")));
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .style(Style::default().fg(TEXT)),
        area,
    );
}

fn render_budget(frame: &mut Frame, area: Rect, app: &App) {
    let workers = app.snapshot().workers.as_ref();
    let budget = workers.map(|workers| &workers.budget);
    let mut lines = vec![
        kv(
            "network reserved",
            app.snapshot()
                .network
                .as_ref()
                .and_then(|n| n.transport.as_ref())
                .and_then(|t| t.reserved_core_micros)
                .map_or_else(|| NA.to_owned(), |v| format!("{:.2} cores", v as f64 / 1e6)),
        ),
        kv(
            "capacity",
            budget
                .and_then(|budget| budget.capacity_core_micros)
                .map_or_else(
                    || NA.to_owned(),
                    |micros| format!("{:.2} cores", micros as f64 / 1e6),
                ),
        ),
        kv(
            "owner reserved",
            budget
                .and_then(|budget| budget.owner_reserved_core_micros)
                .map_or_else(
                    || NA.to_owned(),
                    |micros| format!("{:.2} cores", micros as f64 / 1e6),
                ),
        ),
        kv_colored(
            "Rapier reserved",
            budget
                .and_then(|budget| budget.rapier_reserved_core_micros)
                .map_or_else(
                    || NA.to_owned(),
                    |micros| format!("{:.2} cores", micros as f64 / 1e6),
                ),
            MAGENTA,
        ),
        kv(
            "worker capacity",
            budget
                .and_then(|budget| budget.worker_capacity_core_micros)
                .map_or_else(
                    || NA.to_owned(),
                    |micros| format!("{:.2} cores", micros as f64 / 1e6),
                ),
        ),
        kv(
            "phase shared",
            budget
                .and_then(|budget| budget.phase_aware_cpu)
                .map_or_else(|| NA.to_owned(), |value| value.to_string()),
        ),
        kv(
            "compute phase owner",
            budget
                .and_then(|budget| budget.compute_phase_owner.as_deref())
                .map_or_else(
                    || NA.to_owned(),
                    |owner| crate::locale::tr(owner).to_owned(),
                ),
        ),
        kv(
            "Gameplay workers (actual / requested)",
            format!(
                "{} / {}",
                fmt_count(workers.and_then(|worker| worker.pool.total)),
                fmt_count(
                    budget
                        .and_then(|budget| budget.gameplay_workers_requested)
                        .map(u64::from)
                )
            ),
        ),
        kv(
            "logical CPUs",
            budget
                .and_then(|budget| budget.logical_cpus)
                .map_or_else(|| NA.to_owned(), |cpus| cpus.to_string()),
        ),
        kv(
            "physical cores",
            app.local
                .physical_cores
                .map_or_else(|| NA.to_owned(), |count| count.to_string()),
        ),
        kv(
            "Rapier workers (actual / requested)",
            format!(
                "{} / {}",
                fmt_count(
                    budget
                        .and_then(|budget| budget.rapier_workers)
                        .map(u64::from)
                ),
                fmt_count(
                    budget
                        .and_then(|budget| budget.rapier_workers_requested)
                        .map(u64::from)
                ),
            ),
        ),
        kv(
            "tick budget",
            fmt_ns(budget.and_then(|budget| budget.tick_budget_ns)),
        ),
        kv(
            "active worker quota",
            app.snapshot()
                .workers
                .as_ref()
                .and_then(|workers| workers.pool.quota)
                .map_or_else(|| NA.to_owned(), |quota| quota.to_string()),
        ),
    ];
    let visible = area.height.saturating_sub(2) as usize;
    let offset = (app.scroll[1] as usize).min(lines.len().saturating_sub(visible.max(1)));
    lines = lines.split_off(offset.min(lines.len()));
    let block = panel(Line::from(crate::locale::tr("CPU BUDGET & RESERVATIONS")));
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .style(Style::default().fg(TEXT)),
        area,
    );
}

fn render_pool(frame: &mut Frame, area: Rect, app: &App) {
    let workers = app.snapshot().workers.as_ref();
    let pool = workers.map(|workers| &workers.pool);
    let mut lines = vec![
        kv_colored(
            "workers",
            format!(
                "{} total · {} active · {} parked",
                pool.and_then(|pool| pool.total)
                    .map_or_else(|| NA.to_owned(), |v| v.to_string()),
                pool.and_then(|pool| pool.active)
                    .map_or_else(|| NA.to_owned(), |v| v.to_string()),
                pool.and_then(|pool| pool.parked)
                    .map_or_else(|| NA.to_owned(), |v| v.to_string()),
            ),
            CYAN,
        ),
        kv(
            "waiting / quota",
            format!(
                "{} / {}",
                pool.and_then(|pool| pool.waiting)
                    .map_or_else(|| NA.to_owned(), |v| v.to_string()),
                pool.and_then(|pool| pool.quota)
                    .map_or_else(|| NA.to_owned(), |v| v.to_string()),
            ),
        ),
        kv(
            "queue",
            format!(
                "{} jobs · {}{}",
                pool.and_then(|pool| pool.queue_depth)
                    .map_or_else(|| NA.to_owned(), |v| v.to_string()),
                fmt_bytes(pool.and_then(|pool| pool.queued_bytes)),
                pool.and_then(|pool| pool.queue_byte_budget)
                    .map_or_else(String::new, |budget| { format!(" / {budget} B budget") })
            ),
        ),
        kv(
            "submitted / executed",
            format!(
                "{} / {}  ({} failed, {} rejected)",
                app.derived
                    .tasks_per_sec
                    .map_or_else(|| NA.to_owned(), |rate| format!("{rate:.0}/s")),
                app.derived
                    .executed_per_sec
                    .map_or_else(|| NA.to_owned(), |rate| format!("{rate:.0}/s")),
                pool.and_then(|pool| pool.tasks_failed)
                    .map_or_else(|| NA.to_owned(), crate::model::format_count),
                pool.and_then(|pool| pool.tasks_rejected)
                    .map_or_else(|| NA.to_owned(), crate::model::format_count),
            ),
        ),
        kv(
            "worker / inline wall",
            format!(
                "{} / {}",
                fmt_ns(pool.and_then(|pool| pool.worker_execution_ns_total)),
                fmt_ns(pool.and_then(|pool| pool.inline_execution_ns_total)),
            ),
        ),
        kv(
            "scope join",
            format!(
                "{} total · {}/s",
                fmt_ns(pool.and_then(|pool| pool.scope_join_ns_total)),
                app.derived
                    .scope_joins_per_sec
                    .map_or_else(|| NA.to_owned(), |value| format!("{value:.1}")),
            ),
        ),
        kv(
            "owner assist",
            format!(
                "{} chunks · {} · {}/s",
                workers
                    .and_then(|workers| workers.owner.assist_chunks)
                    .map_or_else(|| NA.to_owned(), crate::model::format_count),
                fmt_ns(workers.and_then(|workers| workers.owner.assist_ns)),
                app.derived
                    .owner_assist_per_sec
                    .map_or_else(|| NA.to_owned(), |value| format!("{value:.1}")),
            ),
        ),
        kv(
            "barrier wait",
            format!(
                "{} over {} barriers",
                fmt_ns(workers.and_then(|workers| workers.owner.barrier_wait_ns)),
                workers
                    .and_then(|workers| workers.owner.barriers)
                    .map_or_else(|| NA.to_owned(), crate::model::format_count),
            ),
        ),
    ];
    let visible = area.height.saturating_sub(2) as usize;
    let offset = (app.scroll[1] as usize).min(lines.len().saturating_sub(visible.max(1)));
    lines = lines.split_off(offset.min(lines.len()));
    let block = panel(Line::from(format!(
        "WORKER POOL{}",
        app.note("workers.pool")
            .map_or_else(String::new, |reason| format!("  ({reason})"))
    )));
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .style(Style::default().fg(TEXT)),
        area,
    );
}

fn render_occupancy(frame: &mut Frame, area: Rect, app: &App) {
    let occupancy = &app.derived.worker_occupancy_percent;
    let mut lines = Vec::new();
    if occupancy.is_empty() {
        lines.push(crate::model::message(
            "N/A — per-worker occupancy is not exposed by this server build",
            DIM,
        ));
        if let Some(reason) = app.note("workers.occupied") {
            lines.push(crate::model::message(reason.to_owned(), DIM));
        }
        lines.push(crate::model::message(
            "Integrate TickRuntime::metrics().pool.worker_occupied_ns (runtime contract).",
            DIM,
        ));
    } else {
        let columns = if area.width >= 100 { 2 } else { 1 };
        for (index, percent) in occupancy.iter().enumerate() {
            let line = match percent {
                Some(percent) => Line::from(vec![
                    ratatui::text::Span::styled(format!("W{index:<2} "), Style::default().fg(DIM)),
                    ratatui::text::Span::styled(
                        block_bar(percent / 100.0, 18),
                        Style::default().fg(usage_color(Some(*percent))),
                    ),
                    ratatui::text::Span::styled(
                        format!(" {percent:>5.1}%"),
                        Style::default().fg(TEXT),
                    ),
                ]),
                None => crate::model::message(format!("W{index:<2} N/A"), DIM),
            };
            lines.push(line);
        }
        lines.push(crate::model::message(
            "wall occupancy while a job was held; not CPU time",
            DIM,
        ));
        let _ = columns;
    }
    let visible = area.height.saturating_sub(2) as usize;
    let offset = (app.scroll[1] as usize).min(lines.len().saturating_sub(visible.max(1)));
    let lines = lines.split_off(offset.min(lines.len()));
    let block = panel(Line::from(crate::locale::tr("WORKER OCCUPANCY")));
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .style(Style::default().fg(TEXT)),
        area,
    );
}

fn render_fallbacks(frame: &mut Frame, area: Rect, app: &App) {
    let fallback = app
        .snapshot()
        .workers
        .as_ref()
        .map(|workers| &workers.fallback);
    let reasons: [(&str, Option<u64>); 12] = [
        ("total", fallback.and_then(|fallback| fallback.total)),
        (
            "small input",
            fallback.and_then(|fallback| fallback.small_input),
        ),
        ("timeline", fallback.and_then(|fallback| fallback.timeline)),
        (
            "admission",
            fallback.and_then(|fallback| fallback.admission),
        ),
        (
            "worker control",
            fallback.and_then(|fallback| fallback.worker_control),
        ),
        (
            "undeclared access",
            fallback.and_then(|fallback| fallback.undeclared_access),
        ),
        (
            "submission",
            fallback.and_then(|fallback| fallback.submission),
        ),
        (
            "queue full",
            fallback.and_then(|fallback| fallback.queue_full),
        ),
        (
            "byte budget",
            fallback.and_then(|fallback| fallback.byte_budget),
        ),
        (
            "scope failure",
            fallback.and_then(|fallback| fallback.scope_failure),
        ),
        (
            "measured cost",
            fallback.and_then(|fallback| fallback.measured_cost),
        ),
        ("shutdown", fallback.and_then(|fallback| fallback.shutdown)),
    ];
    let gate = app
        .snapshot()
        .workers
        .as_ref()
        .and_then(|w| w.motor_eligibility.as_ref());
    let mut lines = vec![
        crate::model::message("motor eligibility (cumulative)", DIM),
        kv(
            "no physics / trace",
            format!(
                "{} / {}",
                fmt_count(gate.and_then(|g| g.physics_unavailable)),
                fmt_count(gate.and_then(|g| g.trace_enabled))
            ),
        ),
        kv(
            "candidate threshold",
            fmt_count(gate.and_then(|g| g.candidate_threshold)),
        ),
        kv(
            "no input / threshold",
            format!(
                "{} / {}",
                fmt_count(gate.and_then(|g| g.no_eligible_inputs)),
                fmt_count(gate.and_then(|g| g.eligible_threshold))
            ),
        ),
        kv("ready", fmt_count(gate.and_then(|g| g.ready))),
        kv(
            "candidates / eligible",
            format!(
                "{} / {}",
                fmt_count(gate.and_then(|g| g.candidates)),
                fmt_count(gate.and_then(|g| g.eligible))
            ),
        ),
        crate::model::message("batch fallbacks (cumulative)", DIM),
        kv(
            "deferred emergency / budget / other",
            format!(
                "{} / {} / {}",
                fmt_count(fallback.and_then(|f| f.deferred_emergency)),
                fmt_count(fallback.and_then(|f| f.deferred_budget)),
                fmt_count(fallback.and_then(|f| f.deferred_other)),
            ),
        ),
        kv(
            "compute phase busy",
            fmt_count(fallback.and_then(|f| f.compute_phase_busy)),
        ),
    ];
    for pair in reasons.chunks(2) {
        let mut spans = Vec::new();
        for (label, value) in pair {
            spans.push(ratatui::text::Span::styled(
                format!("{label:<16}"),
                Style::default().fg(DIM),
            ));
            spans.push(ratatui::text::Span::styled(
                format!(
                    "{:<10}",
                    value.map_or_else(|| NA.to_owned(), crate::model::format_count)
                ),
                Style::default().fg(match value {
                    None => DIM,
                    Some(0) => GREEN,
                    Some(_) => YELLOW,
                }),
            ));
        }
        lines.push(Line::from(spans));
    }
    lines.push(crate::model::message(
        format!(
            "fallback rate {}/s · batch total {}",
            app.derived
                .fallbacks_per_sec
                .map_or_else(|| NA.to_owned(), |value| format!("{value:.2}")),
            fmt_count(fallback.and_then(|fallback| fallback.total)),
        ),
        DIM,
    ));
    let visible = area.height.saturating_sub(2) as usize;
    let offset = (app.scroll[1] as usize).min(lines.len().saturating_sub(visible.max(1)));
    let lines = lines.into_iter().skip(offset).collect::<Vec<_>>();
    let block = panel(Line::from(crate::locale::tr("SEQUENTIAL FALLBACK")));
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .style(Style::default().fg(TEXT)),
        area,
    );
}
