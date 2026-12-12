//! Full-screen help overlay.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use crate::app::App;
use crate::ui::widgets::{CYAN, DIM, GREEN, TEXT, YELLOW, panel};

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let width = area.width.saturating_sub(4).clamp(40, 96);
    let height = area.height.saturating_sub(2).clamp(12, 34);
    let x = area.x + (area.width.saturating_sub(width)) / 2;
    let y = area.y + (area.height.saturating_sub(height)) / 2;
    let rect = Rect {
        x,
        y,
        width: width.min(area.width),
        height: height.min(area.height),
    };
    frame.render_widget(Clear, rect);
    let lines = vec![
        Line::from(Span::styled(
            crate::locale::tr("SL-MONITOR — HELP"),
            Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        section("NAVIGATION"),
        key("1..8", "jump to a tab"),
        key("Tab / → / l", "next tab"),
        key("Shift+Tab / ← / h", "previous tab"),
        key("↑ / ↓ / PgUp / PgDn", "scroll the current table or log"),
        key("Home / End", "top / bottom"),
        Line::from(""),
        section("ACTIONS"),
        key(
            "p",
            "pause or resume polling (the last snapshot stays on screen)",
        ),
        key("r", "refresh now"),
        key("e", "export a diagnostic JSON snapshot to --export-dir"),
        key("s / S", "change profiler sort key / reverse order"),
        key("Enter", "select the next profiler row"),
        key("/", "edit the log filter (Logs tab)"),
        key("f / c / g / G", "follow, clear, top, bottom (Logs tab)"),
        key("F1 / ?", "this help"),
        key("q / F10 / Ctrl+C", "exit the monitor only"),
        Line::from(""),
        section("DATA RULES"),
        Line::from(vec![
            Span::styled(
                "N/A",
                Style::default().fg(YELLOW).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                " means the server did not measure the value. It is never shown as zero.",
                Style::default().fg(TEXT),
            ),
        ]),
        Line::from(Span::styled(
            crate::locale::tr(
                "Wall time and CPU time are separate: a worker holding a task is occupied, not running.",
            ),
            Style::default().fg(DIM),
        )),
        Line::from(Span::styled(
            crate::locale::tr(
                "Percentages are of one logical CPU. Process CPU may exceed 100 % on a multicore host.",
            ),
            Style::default().fg(DIM),
        )),
        Line::from(Span::styled(
            crate::locale::tr(
                "History keeps the last 600 one-second samples; logs keep 2000 lines.",
            ),
            Style::default().fg(DIM),
        )),
        Line::from(""),
        section("SOURCES"),
        Line::from(vec![
            Span::styled(
                crate::locale::tr("structured: "),
                Style::default().fg(GREEN),
            ),
            Span::styled(
                app.options
                    .telemetry_url
                    .clone()
                    .unwrap_or_else(|| "disabled".into()),
                Style::default().fg(TEXT),
            ),
        ]),
        Line::from(vec![
            Span::styled(
                crate::locale::tr("prometheus: "),
                Style::default().fg(GREEN),
            ),
            Span::styled(
                app.options
                    .metrics_url
                    .clone()
                    .unwrap_or_else(|| "disabled".into()),
                Style::default().fg(TEXT),
            ),
        ]),
        Line::from(vec![
            Span::styled(
                crate::locale::tr("config:     "),
                Style::default().fg(GREEN),
            ),
            Span::styled(
                app.options
                    .config_path
                    .as_ref()
                    .map_or_else(|| "not loaded".into(), |path| path.display().to_string()),
                Style::default().fg(TEXT),
            ),
        ]),
        Line::from(vec![
            Span::styled(
                crate::locale::tr("log file:   "),
                Style::default().fg(GREEN),
            ),
            Span::styled(
                app.options.log_path.as_ref().map_or_else(
                    || "not configured".into(),
                    |path| path.display().to_string(),
                ),
                Style::default().fg(TEXT),
            ),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            crate::locale::tr(
                "The monitor only reads: GET /v1/snapshot (or /metrics), local OS counters and an optional log tail.",
            ),
            Style::default().fg(DIM),
        )),
        Line::from(Span::styled(
            crate::locale::tr(
                "Server telemetry is off by default. Enable it with SLRUSTED_MONITOR_TELEMETRY=127.0.0.1:9700.",
            ),
            Style::default().fg(DIM),
        )),
    ];
    let visible = rect.height.saturating_sub(2) as usize;
    let offset = (app.help_scroll as usize).min(lines.len().saturating_sub(visible.max(1)));
    let lines = lines.split_at(offset.min(lines.len())).1.to_vec();
    frame.render_widget(
        Paragraph::new(lines)
            .block(panel(Line::from(crate::locale::tr("help"))))
            .style(Style::default().fg(TEXT)),
        rect,
    );
}

fn section(text: &'static str) -> Line<'static> {
    Line::from(Span::styled(
        crate::locale::tr(text),
        Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
    ))
}

fn key(keys: &'static str, text: &'static str) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("  {keys:<24}"), Style::default().fg(YELLOW)),
        Span::styled(crate::locale::tr(text), Style::default().fg(TEXT)),
    ])
}
