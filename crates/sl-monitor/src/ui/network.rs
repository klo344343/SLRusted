//! Transport counters, queue state, replication phases and throughput history.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Row, Table};

use crate::app::App;
use crate::model::{NA, fmt_bytes, fmt_count, fmt_ns, fmt_rate, na_line};
use crate::ui::widgets::{
    CYAN, DIM, GREEN, MAGENTA, TEXT, YELLOW, kv, kv_colored, panel, render_graph,
};

pub fn render(frame: &mut Frame, area: Rect, app: &mut App) {
    let wide = area.width >= 100;
    if wide {
        let columns = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(area);
        let left = Layout::vertical([
            Constraint::Length(10),
            Constraint::Min(7),
            Constraint::Length(6),
        ])
        .split(columns[0]);
        let right =
            Layout::vertical([Constraint::Min(10), Constraint::Length(8)]).split(columns[1]);
        render_summary(frame, left[0], app);
        render_counters(frame, left[1], app);
        render_graph(
            frame,
            left[2],
            &app.history.net_in,
            "Ingress".into(),
            CYAN,
            None,
            "B/s",
        );
        render_queues(frame, right[0], app);
        render_phases(frame, right[1], app);
    } else {
        let rows = Layout::vertical([
            Constraint::Length(9),
            Constraint::Percentage(40),
            Constraint::Length(7),
            Constraint::Min(5),
        ])
        .split(area);
        render_summary(frame, rows[0], app);
        render_counters(frame, rows[1], app);
        render_queues(frame, rows[2], app);
        render_graph(
            frame,
            rows[3],
            &app.history.net_out,
            "Egress".into(),
            GREEN,
            None,
            "B/s",
        );
    }
}

fn render_summary(frame: &mut Frame, area: Rect, app: &mut App) {
    let network = app.snapshot().network.as_ref();
    let in_rate = network
        .and_then(|network| network.ingress_bytes_per_sec)
        .or(app.derived.net_in_bps);
    let out_rate = network
        .and_then(|network| network.egress_bytes_per_sec)
        .or(app.derived.net_out_bps);
    let mut lines = vec![
        kv_colored(
            "connections",
            network
                .and_then(|network| network.connections)
                .map_or_else(|| NA.to_owned(), crate::model::format_count),
            CYAN,
        ),
        kv_colored("ingress", fmt_rate(in_rate), GREEN),
        kv_colored("egress", fmt_rate(out_rate), YELLOW),
        kv(
            "packets in / out",
            format!(
                "{} / {}",
                network
                    .and_then(|network| network.packets_in_per_sec)
                    .or(app.derived.packets_in_ps)
                    .map_or_else(|| NA.to_owned(), |value| format!("{value:.0}/s")),
                network
                    .and_then(|network| network.packets_out_per_sec)
                    .or(app.derived.packets_out_ps)
                    .map_or_else(|| NA.to_owned(), |value| format!("{value:.0}/s")),
            ),
        ),
        kv(
            "received total",
            format!(
                "{} · {} packets",
                fmt_bytes(network.and_then(|network| network.bytes_in_total)),
                fmt_count(network.and_then(|network| network.datagrams_in_total)),
            ),
        ),
        kv(
            "sent total",
            format!(
                "{} · {} packets",
                fmt_bytes(network.and_then(|network| network.bytes_out_total)),
                fmt_count(network.and_then(|network| network.datagrams_out_total)),
            ),
        ),
        na_line("reliable / unreliable split"),
        kv(
            "reliable messages",
            network
                .and_then(|network| network.reliable_messages_total)
                .map_or_else(|| NA.to_owned(), crate::model::format_count),
        ),
        kv(
            "unreliable messages",
            network
                .and_then(|network| network.unreliable_messages_total)
                .map_or_else(|| NA.to_owned(), crate::model::format_count),
        ),
    ];
    let visible = area.height.saturating_sub(2) as usize;
    let offset = (app.scroll[4] as usize).min(lines.len().saturating_sub(visible.max(1)));
    lines = lines.split_off(offset.min(lines.len()));
    frame.render_widget(
        Paragraph::new(lines)
            .block(panel(Line::from(crate::locale::tr("NETWORK SUMMARY"))))
            .style(Style::default().fg(TEXT)),
        area,
    );
}

fn render_counters(frame: &mut Frame, area: Rect, app: &App) {
    let network = app.snapshot().network.as_ref();
    let messages = app.snapshot().profiler.as_ref().map(|profiler| {
        profiler
            .rows
            .iter()
            .filter(|row| row.name.contains("net") || row.name.contains("event"))
            .map(|row| format!("{} {}", row.name, fmt_ns(row.p95_ns)))
            .collect::<Vec<_>>()
            .join(" · ")
    });
    let volume = network.and_then(|network| network.replication_volume.as_ref());
    let rows = vec![
        Row::new([
            crate::locale::tr("visibility rebuilds").to_owned(),
            fmt_count(volume.and_then(|v| v.visibility_rebuilds)),
            crate::locale::tr("total").to_owned(),
        ]),
        Row::new([
            crate::locale::tr("states / entities").to_owned(),
            fmt_count(volume.and_then(|v| v.states)),
            fmt_count(volume.and_then(|v| v.entity_states)),
        ]),
        Row::new([
            crate::locale::tr("payload / packed").to_owned(),
            fmt_bytes(volume.and_then(|v| v.payload_bytes)),
            fmt_bytes(volume.and_then(|v| v.packed_bytes)),
        ]),
        Row::new([
            crate::locale::tr("shared / uncached").to_owned(),
            fmt_count(volume.and_then(|v| v.shared_states)),
            fmt_count(volume.and_then(|v| v.uncached_states)),
        ]),
        Row::new([
            crate::locale::tr("batches / bytes").to_owned(),
            fmt_count(volume.and_then(|v| v.batches)),
            fmt_bytes(volume.and_then(|v| v.batch_bytes)),
        ]),
        Row::new([
            crate::locale::tr("bytes in").to_owned(),
            fmt_bytes(network.and_then(|network| network.bytes_in_total)),
            fmt_rate(network.and_then(|network| network.ingress_bytes_per_sec)),
        ]),
        Row::new([
            crate::locale::tr("bytes out").to_owned(),
            fmt_bytes(network.and_then(|network| network.bytes_out_total)),
            fmt_rate(network.and_then(|network| network.egress_bytes_per_sec)),
        ]),
        Row::new([
            crate::locale::tr("datagrams in").to_owned(),
            fmt_count(network.and_then(|network| network.datagrams_in_total)),
            NA.to_owned(),
        ]),
        Row::new([
            crate::locale::tr("datagrams out").to_owned(),
            fmt_count(network.and_then(|network| network.datagrams_out_total)),
            NA.to_owned(),
        ]),
        Row::new([
            crate::locale::tr("reliable bytes").to_owned(),
            fmt_bytes(network.and_then(|network| network.reliable_bytes)),
            NA.to_owned(),
        ]),
        Row::new([
            crate::locale::tr("effective ACKs").to_owned(),
            fmt_count(network.and_then(|network| network.effective_acks_total)),
            NA.to_owned(),
        ]),
        Row::new([
            crate::locale::tr("channel retry attempts").to_owned(),
            fmt_count(network.and_then(|network| network.reliable_retransmits_total)),
            NA.to_owned(),
        ]),
        Row::new([
            "packets/s".to_owned(),
            NA.to_owned(),
            format!(
                "{} in / {} out",
                app.derived
                    .packets_in_ps
                    .map_or_else(|| NA.to_owned(), |value| format!("{value:.0}")),
                app.derived
                    .packets_out_ps
                    .map_or_else(|| NA.to_owned(), |value| format!("{value:.0}")),
            ),
        ]),
        Row::new([
            crate::locale::tr("probe p95").to_owned(),
            messages.unwrap_or_else(|| NA.to_owned()),
            NA.to_owned(),
        ]),
    ];
    let header = Row::new([
        crate::locale::tr("counter"),
        crate::locale::tr("total / last tick"),
        crate::locale::tr("rate / last tick"),
    ])
    .style(Style::default().fg(CYAN).add_modifier(Modifier::BOLD));
    let visible = area.height.saturating_sub(3) as usize;
    let offset = (app.scroll[4] as usize).min(rows.len().saturating_sub(visible.max(1)));
    let table = Table::new(
        rows.into_iter().skip(offset),
        [
            Constraint::Percentage(34),
            Constraint::Percentage(33),
            Constraint::Percentage(33),
        ],
    )
    .header(header)
    .column_spacing(1)
    .block(panel(Line::from(crate::locale::tr("TRANSPORT COUNTERS"))));
    frame.render_widget(table, area);
}

fn render_queues(frame: &mut Frame, area: Rect, app: &App) {
    let network = app.snapshot().network.as_ref();
    let transport = network.and_then(|n| n.transport.as_ref());
    let pair = |count, bytes| format!("{} / {}", fmt_count(count), fmt_bytes(bytes));
    let average = |sum: Option<u64>, count: Option<u64>| {
        sum.zip(count)
            .and_then(|(sum, count)| sum.checked_div(count))
    };
    let worker_queue = app
        .snapshot()
        .workers
        .as_ref()
        .and_then(|workers| workers.pool.queue_depth);
    let lines = vec![
        kv(
            "transport mode",
            transport
                .and_then(|t| t.mode.clone())
                .unwrap_or_else(|| NA.to_owned()),
        ),
        kv(
            "network thread state",
            transport
                .and_then(|t| t.state.as_deref())
                .map(crate::locale::tr)
                .unwrap_or(NA)
                .to_owned(),
        ),
        kv(
            "commands (count / bytes)",
            pair(
                transport.and_then(|t| t.command_messages),
                transport.and_then(|t| t.command_bytes),
            ),
        ),
        kv(
            "events (count / bytes)",
            pair(
                transport.and_then(|t| t.event_messages),
                transport.and_then(|t| t.event_bytes),
            ),
        ),
        kv(
            "in flight (count / bytes)",
            pair(
                transport.and_then(|t| t.in_flight_messages),
                transport.and_then(|t| t.in_flight_bytes),
            ),
        ),
        kv(
            "command queue mean (lifetime)",
            fmt_ns(
                transport.and_then(|t| average(t.command_latency_ns_total, t.commands_processed)),
            ),
        ),
        kv(
            "event queue mean (lifetime)",
            fmt_ns(transport.and_then(|t| average(t.event_latency_ns_total, t.events_processed))),
        ),
        kv(
            "stale commands",
            fmt_count(transport.and_then(|t| t.stale_commands)),
        ),
        kv(
            "queue overflows",
            fmt_count(transport.and_then(|t| t.overflows)),
        ),
        na_line("rejected commands total"),
        na_line("transport errors total"),
        na_line("ACK / retransmission"),
        kv(
            "send datagrams",
            network
                .and_then(|network| network.send_queue_datagrams)
                .map_or_else(|| NA.to_owned(), crate::model::format_count),
        ),
        kv(
            "send bytes",
            fmt_bytes(network.and_then(|network| network.send_queue_bytes)),
        ),
        kv(
            "reliable backlog",
            fmt_bytes(network.and_then(|network| network.reliable_bytes)),
        ),
        kv(
            "pending requests",
            network
                .and_then(|network| network.pending_requests)
                .map_or_else(|| NA.to_owned(), crate::model::format_count),
        ),
        kv(
            "worker queue",
            worker_queue.map_or_else(|| NA.to_owned(), crate::model::format_count),
        ),
        na_line("replication phase"),
        na_line("serialization phase"),
        crate::model::message(
            "Reliable/unreliable message kinds and replication phases are not exported by the baseline.",
            DIM,
        ),
    ];
    let visible = area.height.saturating_sub(2) as usize;
    let offset = (app.scroll[4] as usize).min(lines.len().saturating_sub(visible.max(1)));
    frame.render_widget(
        Paragraph::new(lines.into_iter().skip(offset).collect::<Vec<_>>())
            .block(panel(Line::from(crate::locale::tr("QUEUES & BACKLOG"))))
            .style(Style::default().fg(TEXT)),
        area,
    );
}

fn render_phases(frame: &mut Frame, area: Rect, app: &App) {
    let network = app.snapshot().network.as_ref();
    let rows = [
        (
            "replication",
            network.and_then(|network| network.replication.as_ref()),
        ),
        (
            "serialization",
            network.and_then(|network| network.serialization.as_ref()),
        ),
    ];
    let rows: Vec<Row> = rows
        .iter()
        .map(|(name, phase)| {
            Row::new([
                (*name).to_owned(),
                phase
                    .and_then(|phase| phase.count)
                    .map_or_else(|| NA.to_owned(), crate::model::format_count),
                fmt_ns(phase.and_then(|phase| phase.p50_ns)),
                fmt_ns(phase.and_then(|phase| phase.p95_ns)),
                fmt_ns(phase.and_then(|phase| phase.max_ns)),
            ])
            .style(Style::default().fg(if phase.is_some() { TEXT } else { DIM }))
        })
        .collect();
    let header = Row::new([
        crate::locale::tr("phase"),
        crate::locale::tr("count"),
        crate::locale::tr("p50"),
        crate::locale::tr("p95"),
        crate::locale::tr("max"),
    ])
    .style(Style::default().fg(MAGENTA).add_modifier(Modifier::BOLD));
    let table = Table::new(
        rows,
        [
            Constraint::Percentage(30),
            Constraint::Percentage(14),
            Constraint::Percentage(18),
            Constraint::Percentage(18),
            Constraint::Percentage(20),
        ],
    )
    .header(header)
    .column_spacing(1)
    .block(panel(Line::from(crate::locale::tr(
        "REPLICATION & SERIALIZATION",
    ))));
    frame.render_widget(table, area);
}
