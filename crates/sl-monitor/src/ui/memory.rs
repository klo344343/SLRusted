//! Resident memory, allocator census, subsystem buffers and the memory history.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Row, Table};

use crate::app::App;
use crate::model::{NA, fmt_bytes, fmt_count, na_line};
use crate::ui::widgets::{
    CYAN, DIM, TEXT, YELLOW, kv, kv_colored, memory_color, panel, render_graph,
};

pub fn render(frame: &mut Frame, area: Rect, app: &mut App) {
    let rows = Layout::vertical([
        Constraint::Length(10),
        Constraint::Percentage(42),
        Constraint::Min(6),
    ])
    .split(area);
    render_summary(frame, rows[0], app);
    render_components(frame, rows[1], app);
    render_graph(
        frame,
        rows[2],
        &app.history.rss,
        "Resident memory".into(),
        CYAN,
        None,
        "B",
    );
}

fn render_summary(frame: &mut Frame, area: Rect, app: &App) {
    let memory = app.snapshot().memory.as_ref();
    let rss = memory.and_then(|memory| memory.rss_bytes).or_else(|| {
        app.local
            .process
            .as_ref()
            .map(|process| process.rss_bytes)
            .filter(|bytes| *bytes > 0)
    });
    let working_set = memory.and_then(|memory| memory.working_set_bytes);
    let allocator_active = memory.and_then(|memory| memory.allocator_active);
    let lines = vec![
        kv_colored(
            "RSS",
            fmt_bytes(rss),
            memory_color(rss.unwrap_or(0), app.local.total_memory_bytes),
        ),
        kv("working set", fmt_bytes(working_set)),
        kv_colored(
            "Rust live",
            fmt_bytes(memory.and_then(|memory| memory.rust_live_bytes)),
            if allocator_active == Some(true) {
                YELLOW
            } else {
                DIM
            },
        ),
        kv(
            "allocator",
            allocator_active.map_or_else(
                || NA.to_owned(),
                |active| {
                    if active {
                        "counting allocator installed".to_owned()
                    } else {
                        "not installed".to_owned()
                    }
                },
            ),
        ),
        kv(
            "allocator scope",
            memory
                .and_then(|memory| memory.allocator_scope.clone())
                .unwrap_or_else(|| NA.to_owned()),
        ),
        kv(
            "system used / total",
            format!(
                "{} / {}",
                fmt_bytes(Some(app.local.used_memory_bytes)),
                fmt_bytes(Some(app.local.total_memory_bytes))
            ),
        ),
        na_line("physics memory"),
        na_line("network buffers"),
    ];
    let block = panel(Line::from(crate::locale::tr("MEMORY SUMMARY")));
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .style(Style::default().fg(TEXT)),
        area,
    );
}

fn render_components(frame: &mut Frame, area: Rect, app: &App) {
    let memory = app.snapshot().memory.as_ref();
    let rows = vec![
        Row::new([
            crate::locale::tr("Rust live allocations").to_owned(),
            fmt_bytes(memory.and_then(|memory| memory.rust_live_bytes)),
            "global allocator census".to_owned(),
        ]),
        Row::new([
            "Rust allocations / frees".to_owned(),
            format!(
                "{} / {}",
                fmt_count(memory.and_then(|memory| memory.rust_allocations)),
                fmt_count(memory.and_then(|memory| memory.rust_deallocations))
            ),
            "counting allocator only".to_owned(),
        ]),
        Row::new([
            crate::locale::tr("Network buffers").to_owned(),
            fmt_bytes(memory.and_then(|memory| memory.network_buffers_bytes)),
            "transport queue + reliable backlog".to_owned(),
        ]),
        Row::new([
            crate::locale::tr("Worker queue").to_owned(),
            fmt_bytes(memory.and_then(|memory| memory.worker_queue_bytes)),
            "estimated queued task bytes".to_owned(),
        ]),
        Row::new([
            crate::locale::tr("Packed state cache").to_owned(),
            fmt_bytes(memory.and_then(|memory| memory.packed_cache_bytes)),
            "World packed entity-state cache".to_owned(),
        ]),
        Row::new([
            crate::locale::tr("Rapier arenas").to_owned(),
            fmt_bytes(memory.and_then(|memory| memory.physics_bytes)),
            "not exported by the baseline".to_owned(),
        ]),
    ];
    let header = Row::new([
        crate::locale::tr("component"),
        crate::locale::tr("bytes"),
        crate::locale::tr("scope"),
    ])
    .style(Style::default().fg(CYAN).add_modifier(Modifier::BOLD));
    let table = Table::new(
        rows,
        [
            Constraint::Percentage(32),
            Constraint::Percentage(20),
            Constraint::Percentage(48),
        ],
    )
    .header(header)
    .column_spacing(1)
    .block(panel(Line::from(crate::locale::tr("MEMORY COMPONENTS"))));
    frame.render_widget(table, area);
}
