# sl-monitor

Read-only, htop-style runtime monitor for a local SLRusted server.

```sh
# server: explicit opt-in, loopback only, off by default
SLRUSTED_MONITOR_TELEMETRY=127.0.0.1:9700 cargo run --release -p slrusted -- --offline

# monitor
cargo run --release -p sl-monitor

# one-shot check (useful for scripts and reconnect tests)
cargo run --release -p sl-monitor -- --check
cargo run --release -p sl-monitor -- --check --json

# Prometheus-only fallback
cargo run --release -p sl-monitor -- --no-telemetry --metrics http://127.0.0.1:9091/metrics
```

Options: `--lang en|ru`, `--telemetry URL`, `--metrics URL`, `--config FILE`, `--interval-ms N`,
`--export-dir DIR`, `--pid PID`, `--log FILE`, `--no-telemetry`, `--no-metrics`, `--check`,
`--json`, `--help`, `--version`.

Keys: `1..8`/`Tab` tabs, `Shift+Tab` back, arrows/Page keys scroll, `s`/`S` sort,
`Enter` select profiler row, `p` pause, `e` export JSON snapshot, `r` refresh, `F1`/`?` help,
`q`/`F10`/`Ctrl+C` exit the monitor only.

Use `--lang ru` for Russian interface labels or `--lang en` (default) for English.
Some dynamic diagnostic messages remain English. Server-supplied names and logs are not translated.

`N/A` means the server did not measure the value; it is never rendered as zero. Every history
series is bounded to 600 samples and the log view to 2000 lines. The monitor only performs
outbound loopback HTTP GETs; it binds nothing and accepts no commands.

See `docs/round4-monitor-report.md` for the data matrix, Runtime integration mapping and
measurement method.
