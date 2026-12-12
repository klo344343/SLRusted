//! Measured phases sorted by cost, with per-row p95 history.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Cell, Paragraph, Row, Table};

use crate::app::App;
use crate::model::{NA, fmt_ns};
use crate::ui::widgets::{CYAN, DIM, MAGENTA, TEXT, panel, render_graph};

pub fn render(frame: &mut Frame, area: Rect, app: &mut App) {
    let rows = Layout::vertical([Constraint::Min(8), Constraint::Length(6)]).split(area);
    render_table(frame, rows[0], app);
    render_selected_history(frame, rows[1], app);
}

fn render_table(frame: &mut Frame, area: Rect, app: &mut App) {
    let wide = area.width >= 110;
    let sort = format!(
        "{} {}",
        app.sort.title(),
        if app.sort_reverse { "↓" } else { "↑" }
    );
    let title = format!("PROFILER · sorted by {sort} · s/S change · Enter select");
    let visible = area.height.saturating_sub(3) as usize;
    let rows_data: Vec<sl_telemetry::ProfilerRow> =
        app.sorted_profiler_rows().into_iter().cloned().collect();
    if rows_data.is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                crate::model::message("No profiler rows.", TEXT),
                crate::model::message(
                    "Enable [metrics] in slrusted.toml (frame probes) or run the profiling collector.",
                    DIM,
                ),
                app.note("gameplay.costs")
                    .map(|note| crate::model::message(note.to_owned(), DIM))
                    .unwrap_or_else(|| crate::model::message("", DIM)),
            ])
            .block(panel(Line::from(title))),
            area,
        );
        return;
    }
    let selected = app.profiler_selected.min(rows_data.len() - 1);
    let mut offset = app.scroll[6] as usize;
    if visible > 0 {
        if selected < offset {
            offset = selected;
        }
        if selected >= offset + visible {
            offset = selected + 1 - visible;
        }
        let maximum = rows_data.len().saturating_sub(visible);
        offset = offset.min(maximum);
        app.scroll[6] = offset as u16;
    }
    let header = if wide {
        Row::new([
            "name", "source", "n", "mean", "p50", "p95", "p99", "max", "total", "trend",
        ])
    } else {
        Row::new([
            crate::locale::tr("name"),
            crate::locale::tr("n"),
            crate::locale::tr("p50"),
            crate::locale::tr("p95"),
            crate::locale::tr("p99"),
            crate::locale::tr("max"),
            crate::locale::tr("trend"),
        ])
    }
    .style(Style::default().fg(CYAN).add_modifier(Modifier::BOLD));
    let rows: Vec<Row> = rows_data
        .iter()
        .enumerate()
        .skip(offset)
        .take(visible.max(1))
        .map(|(index, row)| {
            let trend = app.profiler_trend(&row.name);
            let values: Vec<String> = if wide {
                vec![
                    row.name.clone(),
                    row.source.clone().unwrap_or_else(|| NA.to_owned()),
                    row.samples
                        .map_or_else(|| NA.to_owned(), crate::model::format_count),
                    fmt_ns(row.mean_ns),
                    fmt_ns(row.p50_ns),
                    fmt_ns(row.p95_ns),
                    fmt_ns(row.p99_ns),
                    fmt_ns(row.max_ns),
                    fmt_ns(row.total_ns),
                    trend,
                ]
            } else {
                vec![
                    row.name.clone(),
                    row.samples
                        .map_or_else(|| NA.to_owned(), crate::model::format_count),
                    fmt_ns(row.p50_ns),
                    fmt_ns(row.p95_ns),
                    fmt_ns(row.p99_ns),
                    fmt_ns(row.max_ns),
                    trend,
                ]
            };
            let style = if index == selected {
                Style::default()
                    .fg(crate::ui::widgets::BG)
                    .bg(CYAN)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(TEXT)
            };
            Row::new(values.into_iter().map(Cell::from).collect::<Vec<_>>()).style(style)
        })
        .collect();
    let widths: Vec<Constraint> = if wide {
        vec![
            Constraint::Percentage(18),
            Constraint::Percentage(11),
            Constraint::Percentage(8),
            Constraint::Percentage(11),
            Constraint::Percentage(10),
            Constraint::Percentage(10),
            Constraint::Percentage(10),
            Constraint::Percentage(10),
            Constraint::Percentage(7),
            Constraint::Percentage(5),
        ]
    } else {
        vec![
            Constraint::Percentage(22),
            Constraint::Percentage(8),
            Constraint::Percentage(14),
            Constraint::Percentage(14),
            Constraint::Percentage(14),
            Constraint::Percentage(14),
            Constraint::Percentage(14),
        ]
    };
    let table = Table::new(rows, widths)
        .header(header)
        .column_spacing(1)
        .block(panel(Line::from(title)));
    frame.render_widget(table, area);
    let shown = format!(
        "{}/{} rows · selected {} · {}",
        offset + 1,
        rows_data.len(),
        selected,
        if app.sort_reverse { "desc" } else { "asc" }
    );
    if area.height > 2 {
        let rect = Rect {
            x: area.x + 1,
            y: area.y + area.height - 2,
            width: area.width.saturating_sub(2),
            height: 1,
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(shown, Style::default().fg(DIM))))
                .style(Style::default().bg(crate::ui::widgets::PANEL_BG)),
            rect,
        );
    }
}

fn render_selected_history(frame: &mut Frame, area: Rect, app: &App) {
    let rows = app.sorted_profiler_rows();
    let selected = rows
        .get(app.profiler_selected)
        .copied()
        .or_else(|| rows.first().copied());
    if let Some(row) = selected
        && let Some(series) = app.history.profiler.get(&row.name)
    {
        let note = app
            .snapshot()
            .profiler
            .as_ref()
            .and_then(|profiler| profiler.note.clone())
            .unwrap_or_else(|| "wall time; not CPU unless the row says cpu".into());
        render_graph(
            frame,
            area,
            series,
            format!("{} p95 · {}", row.name, note),
            MAGENTA,
            None,
            "ns",
        );
        return;
    }
    frame.render_widget(
        Paragraph::new(vec![crate::model::message(
            "Select a profiler row with Enter to see its p95 history.",
            DIM,
        )])
        .block(panel(Line::from(crate::locale::tr("HISTORY")))),
        area,
    );
}
