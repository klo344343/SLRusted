//! Bounded server log view with substring filter, follow mode and scroll.

use chrono::TimeZone;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::App;
use crate::ui::widgets::{CYAN, DIM, GREEN, RED, TEXT, YELLOW, panel};

pub fn render(frame: &mut Frame, area: Rect, app: &mut App) {
    let rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .split(area);
    render_filter(frame, rows[0], app);
    render_lines(frame, rows[1], app);
    render_status(frame, rows[2], app);
}

fn render_filter(frame: &mut Frame, area: Rect, app: &App) {
    let editing = app.logs.editing_filter;
    let text = if editing {
        format!(
            "Filter: {}█   (Enter apply · Esc cancel · Ctrl+U clear)",
            app.logs.filter
        )
    } else {
        format!(
            "Filter: {}   (/ edit · f follow {} · c clear · g/G top/bottom)",
            if app.logs.filter.is_empty() {
                "(none)".to_owned()
            } else {
                app.logs.filter.clone()
            },
            if app.logs.follow { "on" } else { "off" }
        )
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            text,
            Style::default().fg(if editing { CYAN } else { DIM }),
        )))
        .style(Style::default().bg(crate::ui::widgets::BG)),
        area,
    );
}

fn render_lines(frame: &mut Frame, area: Rect, app: &mut App) {
    let filtered = app.logs.filtered();
    let visible = area.height.saturating_sub(2) as usize;
    let total = filtered.len();
    let max_scroll = total.saturating_sub(visible.max(1));
    let scroll = if app.logs.follow {
        0
    } else {
        (app.logs.scroll as usize).min(max_scroll)
    };
    let end = total.saturating_sub(scroll);
    let start = end.saturating_sub(visible.max(1));
    let mut lines = Vec::new();
    if filtered.is_empty() {
        lines.push(Line::from(Span::styled(
            crate::locale::tr("No server log lines are available."),
            Style::default().fg(TEXT),
        )));
        lines.push(Line::from(Span::styled(
            "Start slrusted with SLRUSTED_MONITOR_TELEMETRY=127.0.0.1:9700, or pass --log FILE.",
            Style::default().fg(DIM),
        )));
        if let Some(note) = app.note("logs") {
            lines.push(Line::from(Span::styled(
                note.to_owned(),
                Style::default().fg(DIM),
            )));
        }
    } else {
        for entry in &filtered[start..end] {
            let time = entry
                .unix_ms
                .and_then(|ms| {
                    chrono::Local
                        .timestamp_millis_opt(ms as i64)
                        .single()
                        .map(|time| time.format("%H:%M:%S").to_string())
                })
                .unwrap_or_else(|| format!("#{:04}", entry.seq));
            let (level_color, level) = match entry.level.as_str() {
                "ERROR" => (RED, "ERROR"),
                "WARN" => (YELLOW, "WARN"),
                "INFO" => (GREEN, "INFO"),
                _ => (DIM, "RAW  "),
            };
            lines.push(Line::from(vec![
                Span::styled(format!("{time} "), Style::default().fg(DIM)),
                Span::styled(
                    format!("{level} "),
                    Style::default()
                        .fg(level_color)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(entry.text.clone(), Style::default().fg(TEXT)),
            ]));
        }
    }
    let title = format!(
        "LOGS · {} shown / {} buffered{}",
        total.saturating_sub(start).min(end.saturating_sub(start)),
        app.logs.entries.len(),
        if app.logs.follow {
            " · following"
        } else {
            " · paused"
        }
    );
    frame.render_widget(
        Paragraph::new(lines)
            .block(panel(Line::from(title)))
            .style(Style::default().fg(TEXT)),
        area,
    );
}

fn render_status(frame: &mut Frame, area: Rect, app: &App) {
    let text = if app.logs.follow {
        "following the tail · ↑ scrolls back · End resumes".to_owned()
    } else {
        format!("paused at scroll {} · End resumes", app.logs.scroll)
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(text, Style::default().fg(DIM))))
            .style(Style::default().bg(crate::ui::widgets::BG)),
        area,
    );
}
