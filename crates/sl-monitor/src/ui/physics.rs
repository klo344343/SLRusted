//! Rapier stage timings, backend choice, projectile split and the physics step graph.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Row, Table};

use crate::app::App;
use crate::model::{NA, fmt_count, fmt_hz, fmt_ns};
use crate::ui::widgets::{CYAN, DIM, GREEN, MAGENTA, TEXT, kv, kv_colored, panel, render_graph};

pub fn render(frame: &mut Frame, area: Rect, app: &mut App) {
    let wide = area.width >= 105;
    if wide {
        let columns = Layout::horizontal([Constraint::Percentage(58), Constraint::Percentage(42)])
            .split(area);
        let left = Layout::vertical([
            Constraint::Length(10),
            Constraint::Min(8),
            Constraint::Length(6),
        ])
        .split(columns[0]);
        let right =
            Layout::vertical([Constraint::Length(11), Constraint::Min(7)]).split(columns[1]);
        render_summary(frame, left[0], app);
        render_stages(frame, left[1], app);
        render_graph(
            frame,
            left[2],
            &app.history.physics_hz,
            "Physics steps".into(),
            MAGENTA,
            None,
            "Hz",
        );
        render_decision(frame, right[0], app);
        render_projectiles(frame, right[1], app);
    } else {
        let rows = Layout::vertical([
            Constraint::Length(9),
            Constraint::Percentage(34),
            Constraint::Percentage(30),
            Constraint::Min(5),
        ])
        .split(area);
        render_summary(frame, rows[0], app);
        render_stages(frame, rows[1], app);
        render_decision(frame, rows[2], app);
        render_graph(
            frame,
            rows[3],
            &app.history.physics_hz,
            "Physics steps".into(),
            MAGENTA,
            None,
            "Hz",
        );
    }
}

fn render_summary(frame: &mut Frame, area: Rect, app: &mut App) {
    let physics = app.snapshot().physics.clone();
    let physics = physics.as_ref();
    let backend = physics
        .and_then(|physics| physics.backend.clone())
        .or_else(|| app.snapshot().server.physics_backend.clone());
    let workers = physics.and_then(|physics| physics.rapier_workers);
    let step_rate = physics
        .and_then(|physics| physics.step_rate_hz)
        .or(app.derived.physics_hz);
    let mut lines = vec![
        kv_colored("backend", backend.unwrap_or_else(|| NA.to_owned()), MAGENTA),
        kv(
            "Rapier workers",
            workers.map_or_else(|| NA.to_owned(), |workers| workers.to_string()),
        ),
        kv_colored(
            "steps / second",
            fmt_hz(step_rate),
            if step_rate.is_some() { CYAN } else { DIM },
        ),
        kv(
            "steps total",
            physics
                .and_then(|physics| physics.steps_total)
                .map_or_else(|| NA.to_owned(), crate::model::format_count),
        ),
        kv(
            "sequential / parallel",
            format!(
                "{} / {}",
                physics
                    .and_then(|physics| physics.sequential_steps)
                    .map_or_else(|| NA.to_owned(), crate::model::format_count),
                physics
                    .and_then(|physics| physics.parallel_steps)
                    .map_or_else(|| NA.to_owned(), crate::model::format_count),
            ),
        ),
        kv(
            "colliders",
            physics
                .and_then(|physics| physics.colliders)
                .map_or_else(|| NA.to_owned(), crate::model::format_count),
        ),
        kv(
            "active / sleeping bodies",
            format!(
                "{} / {}",
                fmt_count(physics.and_then(|p| p.active_bodies)),
                fmt_count(physics.and_then(|p| p.sleeping_bodies))
            ),
        ),
        kv(
            "kinematic / moving",
            format!(
                "{} / {}",
                fmt_count(physics.and_then(|p| p.kinematic_bodies)),
                fmt_count(physics.and_then(|p| p.moving_kinematic))
            ),
        ),
        kv(
            "profile source",
            physics
                .and_then(|physics| physics.profile_source.clone())
                .unwrap_or_else(|| NA.to_owned()),
        ),
    ];
    let visible = area.height.saturating_sub(2) as usize;
    let offset = (app.scroll[3] as usize).min(lines.len().saturating_sub(visible.max(1)));
    lines = lines.split_off(offset.min(lines.len()));
    frame.render_widget(
        Paragraph::new(lines)
            .block(panel(Line::from(crate::locale::tr("PHYSICS SUMMARY"))))
            .style(Style::default().fg(TEXT)),
        area,
    );
}

fn render_stages(frame: &mut Frame, area: Rect, app: &App) {
    let physics = app.snapshot().physics.as_ref();
    let rows = [
        (
            "Broadphase",
            physics.and_then(|physics| physics.broad_phase_ns),
        ),
        (
            "Narrowphase",
            physics.and_then(|physics| physics.narrow_phase_ns),
        ),
        ("Solver", physics.and_then(|physics| physics.solver_ns)),
        ("CCD", physics.and_then(|physics| physics.ccd_ns)),
        (
            "Collision total",
            physics.and_then(|physics| physics.collision_ns),
        ),
        (
            "Pipeline update",
            physics.and_then(|physics| physics.update_ns),
        ),
    ];
    let table_rows: Vec<Row> = rows
        .iter()
        .map(|(name, value)| {
            Row::new([
                (*name).to_owned(),
                fmt_ns(*value),
                physics
                    .and_then(|physics| physics.contact_pairs)
                    .map_or_else(|| NA.to_owned(), crate::model::format_count),
            ])
            .style(Style::default().fg(if value.is_some() { TEXT } else { DIM }))
        })
        .collect();
    let header = Row::new([
        crate::locale::tr("stage"),
        crate::locale::tr("last step"),
        crate::locale::tr("contact pairs"),
    ])
    .style(Style::default().fg(CYAN).add_modifier(Modifier::BOLD));
    let table = Table::new(
        table_rows,
        [
            Constraint::Percentage(40),
            Constraint::Percentage(32),
            Constraint::Percentage(28),
        ],
    )
    .header(header)
    .column_spacing(1)
    .block(panel(Line::from(crate::locale::tr(
        "RAPIER STAGES (LAST STEP)",
    ))));
    frame.render_widget(table, area);
}

fn render_decision(frame: &mut Frame, area: Rect, app: &App) {
    let decision = app
        .snapshot()
        .physics
        .as_ref()
        .and_then(|physics| physics.decision.as_ref());
    let mut lines = vec![
        kv(
            "decision backend",
            decision
                .and_then(|decision| decision.backend.clone())
                .unwrap_or_else(|| NA.to_owned()),
        ),
        kv(
            "rate",
            decision
                .and_then(|decision| decision.rate.clone())
                .unwrap_or_else(|| NA.to_owned()),
        ),
        kv_colored(
            "reason",
            decision
                .and_then(|decision| decision.reason.clone())
                .unwrap_or_else(|| NA.to_owned()),
            CYAN,
        ),
        kv(
            "changed",
            decision
                .and_then(|decision| decision.changed)
                .map_or_else(|| NA.to_owned(), |changed| changed.to_string()),
        ),
        kv(
            "seq / par cost",
            format!(
                "{} / {}",
                fmt_ns(decision.and_then(|decision| decision.sequential_cost_ns)),
                fmt_ns(decision.and_then(|decision| decision.parallel_cost_ns)),
            ),
        ),
        kv(
            "seq / par samples",
            format!(
                "{} / {}",
                decision
                    .and_then(|decision| decision.sequential_samples)
                    .map_or_else(|| NA.to_owned(), crate::model::format_count),
                decision
                    .and_then(|decision| decision.parallel_samples)
                    .map_or_else(|| NA.to_owned(), crate::model::format_count),
            ),
        ),
        kv(
            "CPU budget",
            fmt_ns(decision.and_then(|decision| decision.cpu_budget_ns)),
        ),
    ];
    if decision.is_none() {
        lines.push(crate::model::message(
            "No adaptive decision: the server runs the fixed sequential backend.",
            DIM,
        ));
    }
    let visible = area.height.saturating_sub(2) as usize;
    let offset = (app.scroll[3] as usize).min(lines.len().saturating_sub(visible.max(1)));
    lines = lines.split_off(offset.min(lines.len()));
    frame.render_widget(
        Paragraph::new(lines)
            .block(panel(Line::from(crate::locale::tr(
                "ADAPTIVE BACKEND DECISION",
            ))))
            .style(Style::default().fg(TEXT)),
        area,
    );
}

fn render_projectiles(frame: &mut Frame, area: Rect, app: &App) {
    let physics = app.snapshot().physics.as_ref();
    let mut lines = Vec::new();
    for (label, row) in [
        (
            "grenades",
            physics.and_then(|physics| physics.grenades.as_ref()),
        ),
        (
            "SCP-018",
            physics.and_then(|physics| physics.scp018.as_ref()),
        ),
    ] {
        let status = match row {
            Some(row) => format!(
                "active {} · {} · {}",
                row.active
                    .map_or_else(|| NA.to_owned(), crate::model::format_count),
                row.steps_per_sec
                    .map_or_else(|| NA.to_owned(), |rate| format!("{rate:.1}/s")),
                fmt_ns(row.cost_ns),
            ),
            None => NA.to_owned(),
        };
        lines.push(kv_colored(
            label,
            status,
            if row.is_some() { GREEN } else { DIM },
        ));
        if let Some(note) = row.and_then(|row| row.note.clone()) {
            lines.push(crate::model::message(format!("  {note}"), DIM));
        }
    }
    lines.push(crate::model::message(
        "Grenades and SCP-018 are separate projectiles; the baseline exposes no per-kind counters.",
        DIM,
    ));
    lines.push(crate::model::message(
        "SCP-018 is a custom prediction, not a Rapier body; its flyby cost is the exact ray_capsule test.",
        DIM,
    ));
    let block = panel(Line::from(crate::locale::tr("PROJECTILES")));
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .style(Style::default().fg(TEXT)),
        area,
    );
}
