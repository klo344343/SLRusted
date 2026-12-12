//! Shared colors, panels and small chart helpers.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Gauge, Paragraph, Sparkline};

use crate::model::{NA, Series, fmt_ns};
pub use crate::model::{message, na_line};

pub const BG: Color = Color::Rgb(8, 12, 16);
pub const PANEL_BG: Color = Color::Rgb(14, 19, 24);
pub const BORDER: Color = Color::Rgb(58, 78, 90);
pub const TEXT: Color = Color::Rgb(218, 228, 233);
pub const DIM: Color = Color::Rgb(118, 138, 148);
pub const CYAN: Color = Color::Rgb(84, 205, 223);
pub const GREEN: Color = Color::Rgb(111, 220, 141);
pub const YELLOW: Color = Color::Rgb(240, 200, 92);
pub const RED: Color = Color::Rgb(240, 101, 101);
pub const MAGENTA: Color = Color::Rgb(221, 132, 222);
pub const BLUE: Color = Color::Rgb(105, 165, 240);

pub fn panel(title: impl Into<Line<'static>>) -> Block<'static> {
    let mut title: Line<'static> = title.into();
    for span in &mut title.spans {
        span.content = crate::locale::tr(span.content.as_ref()).to_owned().into();
    }
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BORDER))
        .style(Style::default().bg(PANEL_BG).fg(TEXT))
        .title(title)
        .title_style(Style::default().fg(CYAN).add_modifier(Modifier::BOLD))
}

pub fn plain_panel() -> Block<'static> {
    Block::default().style(Style::default().bg(PANEL_BG).fg(TEXT))
}

pub fn kv(label: &'static str, value: String) -> Line<'static> {
    let label = crate::locale::tr(label);
    Line::from(vec![
        Span::styled(format!("{label:<18} "), Style::default().fg(DIM)),
        Span::styled(value, Style::default().fg(TEXT)),
    ])
}

pub fn kv_colored(label: &'static str, value: String, color: Color) -> Line<'static> {
    let label = crate::locale::tr(label);
    Line::from(vec![
        Span::styled(format!("{label:<18} "), Style::default().fg(DIM)),
        Span::styled(value, Style::default().fg(color)),
    ])
}

/// Colour by a utilisation percentage: green, yellow, red.
pub fn usage_color(percent: Option<f64>) -> Color {
    match percent {
        None => DIM,
        Some(value) if value >= 90.0 => RED,
        Some(value) if value >= 75.0 => YELLOW,
        Some(_) => GREEN,
    }
}

/// Colour by how close actual TPS is to the target.
pub fn tps_color(actual: Option<f64>, target: Option<f64>) -> Color {
    match (actual, target) {
        (Some(actual), Some(target)) if target > 0.0 => {
            let ratio = actual / target;
            if ratio >= 0.98 {
                GREEN
            } else if ratio >= 0.90 {
                YELLOW
            } else {
                RED
            }
        }
        (Some(_), None) => CYAN,
        _ => DIM,
    }
}

pub fn memory_color(used: u64, total: u64) -> Color {
    if total == 0 {
        return DIM;
    }
    usage_color(Some(used as f64 / total as f64 * 100.0))
}

/// Draws a gauge with a block title, ratio and a label.
pub fn render_gauge(
    frame: &mut Frame,
    area: Rect,
    title: &'static str,
    ratio: Option<f64>,
    label: String,
    color: Color,
) {
    let block = panel(Line::from(title));
    let ratio = ratio.unwrap_or(0.0).clamp(0.0, 1.0);
    let gauge = Gauge::default()
        .block(block)
        .gauge_style(Style::default().fg(color).bg(PANEL_BG))
        .ratio(ratio)
        .label(label);
    frame.render_widget(gauge, area);
}

/// Draws a history sparkline inside a titled block. Values are scaled only for display; gaps
/// are drawn with `·` instead of zero.
pub fn render_graph(
    frame: &mut Frame,
    area: Rect,
    series: &Series,
    title: String,
    color: Color,
    reference: Option<f64>,
    unit: &'static str,
) {
    let maximum = series
        .maximum()
        .unwrap_or(0.0)
        .max(reference.unwrap_or(0.0));
    let scale = if maximum <= 5_000.0 { 10.0 } else { 1.0 };
    let data: Vec<Option<u64>> = series
        .values()
        .map(|value| {
            value
                .filter(|value| value.is_finite())
                .map(|value| (value.max(0.0) * scale) as u64)
        })
        .collect();
    let current = series
        .last()
        .map_or_else(|| NA.to_owned(), |value| format_unit(value, unit));
    let max_label = series
        .maximum()
        .map_or_else(|| NA.to_owned(), |value| format_unit(value, unit));
    let reference_label = reference.map_or_else(String::new, |value| {
        format!("  ref {}", format_unit(value, unit))
    });
    let block = panel(Line::from(vec![
        Span::styled(
            title,
            Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  now {current}  peak {max_label}{reference_label}"),
            Style::default().fg(DIM),
        ),
    ]));
    let max = ((maximum * scale) as u64).max(1);
    let sparkline = Sparkline::default()
        .block(block)
        .data(data)
        .absent_value_symbol("·")
        .absent_value_style(Style::default().fg(DIM))
        .max(max)
        .style(Style::default().fg(color));
    frame.render_widget(sparkline, area);
}

fn format_unit(value: f64, unit: &'static str) -> String {
    match unit {
        "ns" => fmt_ns(Some(value.max(0.0) as u64)),
        "B/s" => crate::model::fmt_rate(Some(value)),
        "B" => crate::model::fmt_bytes(Some(value.max(0.0) as u64)),
        "%" => format!("{value:.1}%"),
        "Hz" => format!("{value:.1} Hz"),
        "count" => crate::model::format_count(value.max(0.0) as u64),
        _ => format!("{value:.1}"),
    }
}

/// A two-column inner split that falls back to one column on narrow terminals.
pub fn split_columns(area: Rect, wide: bool) -> std::rc::Rc<[Rect]> {
    if wide {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(area)
    }
}

/// A compact line "label  ███░░ 45.2%" for one core.
pub fn core_line(name: &str, percent: f64, width: usize) -> Line<'static> {
    if !percent.is_finite() {
        return Line::from(vec![
            Span::styled(format!("{name:<5} "), Style::default().fg(DIM)),
            Span::styled(NA, Style::default().fg(DIM)),
        ]);
    }
    let bar_width = width.saturating_sub(name.chars().count() + 9).clamp(4, 30);
    let color = usage_color(Some(percent));
    Line::from(vec![
        Span::styled(format!("{name:<5} "), Style::default().fg(DIM)),
        Span::styled(
            crate::model::block_bar(percent / 100.0, bar_width),
            Style::default().fg(color),
        ),
        Span::styled(format!(" {percent:>5.1}%"), Style::default().fg(color)),
    ])
}

pub fn paragraph(lines: Vec<Line<'static>>) -> Paragraph<'static> {
    Paragraph::new(lines).style(Style::default().bg(PANEL_BG).fg(TEXT))
}
