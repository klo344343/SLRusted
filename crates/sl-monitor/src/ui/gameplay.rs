//! Multi-rate schedule, gameplay subsystem frequencies and costs.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Row, Table};

use crate::app::App;
use crate::model::{NA, fmt_hz, fmt_ns};
use crate::ui::widgets::{CYAN, DIM, MAGENTA, TEXT, YELLOW, panel};

const EXPECTED: [(&str, &str); 8] = [
    ("Motor", "player movement / motor sweeps"),
    ("Hitboxes", "locomotion classification and capsule queries"),
    ("Inventory", "serial state, transfers and drops"),
    ("Effects", "status effects and their tick"),
    ("Weapons", "firearm context and shot processing"),
    ("SCP abilities", "role-specific abilities"),
    ("Doors", "door state and interaction"),
    ("Elevators", "elevator chambers and waypoints"),
];

pub fn render(frame: &mut Frame, area: Rect, app: &mut App) {
    let rows = Layout::vertical([
        Constraint::Percentage(45),
        Constraint::Percentage(40),
        Constraint::Min(5),
    ])
    .split(area);
    render_systems(frame, rows[0], app);
    render_subsystems(frame, rows[1], app);
    render_note(frame, rows[2], app);
}

fn render_systems(frame: &mut Frame, area: Rect, app: &App) {
    let systems = app
        .snapshot()
        .gameplay
        .as_ref()
        .map(|gameplay| gameplay.systems.as_slice())
        .unwrap_or(&[]);
    let header = Row::new([
        crate::locale::tr("id"),
        crate::locale::tr("system"),
        crate::locale::tr("rate"),
        crate::locale::tr("observed"),
        crate::locale::tr("last due"),
    ])
    .style(Style::default().fg(CYAN).add_modifier(Modifier::BOLD));
    let rows: Vec<Row> = if systems.is_empty() {
        vec![
            Row::new([
                NA.to_owned(),
                crate::locale::tr("timeline schedule not exposed").to_owned(),
                NA.to_owned(),
                NA.to_owned(),
                NA.to_owned(),
            ])
            .style(Style::default().fg(DIM)),
        ]
    } else {
        systems
            .iter()
            .map(|system| {
                Row::new([
                    system.id.map_or_else(|| NA.to_owned(), |id| id.to_string()),
                    system.name.clone(),
                    fmt_hz(system.rate_hz),
                    fmt_hz(system.observed_hz),
                    system
                        .last_due_unix_ms
                        .map_or_else(|| NA.to_owned(), |ms| ms.to_string()),
                ])
            })
            .collect()
    };
    let widths = [
        Constraint::Length(5),
        Constraint::Percentage(38),
        Constraint::Percentage(17),
        Constraint::Percentage(17),
        Constraint::Percentage(23),
    ];
    let table = Table::new(rows, widths)
        .header(header)
        .column_spacing(1)
        .block(panel(Line::from(crate::locale::tr("GAMEPLAY SCHEDULE"))));
    frame.render_widget(table, area);
}

fn render_subsystems(frame: &mut Frame, area: Rect, app: &mut App) {
    let provided = app
        .snapshot()
        .gameplay
        .as_ref()
        .map(|gameplay| gameplay.subsystems.as_slice())
        .unwrap_or(&[]);
    let header = Row::new([
        "system", "category", "cost", "p95", "samples", "unit", "mode",
    ])
    .style(Style::default().fg(CYAN).add_modifier(Modifier::BOLD));
    let rows: Vec<Row> = if provided.is_empty() {
        EXPECTED
            .iter()
            .map(|(name, description)| {
                Row::new([
                    crate::locale::tr(name).to_owned(),
                    crate::locale::tr(description).to_owned(),
                    NA.to_owned(),
                    NA.to_owned(),
                    NA.to_owned(),
                    NA.to_owned(),
                    NA.to_owned(),
                ])
                .style(Style::default().fg(DIM))
            })
            .collect()
    } else {
        provided
            .iter()
            .map(|row| {
                Row::new([
                    row.name.clone(),
                    row.category.clone().unwrap_or_else(|| NA.to_owned()),
                    fmt_ns(row.cost_ns),
                    fmt_ns(row.p95_ns),
                    row.samples
                        .map_or_else(|| NA.to_owned(), crate::model::format_count),
                    row.unit.clone().unwrap_or_else(|| NA.to_owned()),
                    row.parallel.map_or_else(
                        || NA.to_owned(),
                        |parallel| {
                            crate::locale::tr(if parallel { "parallel" } else { "sequential" })
                                .to_owned()
                        },
                    ),
                ])
            })
            .collect()
    };
    let widths = [
        Constraint::Percentage(20),
        Constraint::Percentage(26),
        Constraint::Percentage(12),
        Constraint::Percentage(12),
        Constraint::Percentage(10),
        Constraint::Percentage(8),
        Constraint::Percentage(12),
    ];
    let table = Table::new(rows, widths)
        .header(header)
        .column_spacing(1)
        .block(panel(Line::from(crate::locale::tr("SUBSYSTEM COST"))));
    frame.render_widget(table, area);
}

fn render_note(frame: &mut Frame, area: Rect, app: &App) {
    let mut lines = Vec::new();
    if let Some(source) = app
        .snapshot()
        .gameplay
        .as_ref()
        .and_then(|gameplay| gameplay.source.clone())
    {
        lines.push(crate::model::message(format!("source: {source}"), CYAN));
    }
    for (key, fallback) in [
        (
            "gameplay.timeline",
            "per-system timeline rates are private to TickRuntime in the baseline; they become available when the runtime contract is integrated",
        ),
        (
            "gameplay.costs",
            "subsystem costs need the exact profiling collector or dedicated metrics probes; the monitor does not estimate them",
        ),
    ] {
        let text = app.note(key).unwrap_or(fallback);
        lines.push(crate::model::message(text.to_owned(), DIM));
    }
    lines.push(crate::model::message(
        "Frequency ≠ cost. N/A means no measurement, not zero work.",
        YELLOW,
    ));
    lines.push(crate::model::message(
        "TickRuntime::metrics() exposes pool and fallback data; Timeline::clock(id) exposes per-system rates.",
        MAGENTA,
    ));
    let block = panel(Line::from(crate::locale::tr("DATA AVAILABILITY")));
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .style(Style::default().fg(TEXT)),
        area,
    );
}
