# Observability

SLRusted measures itself with the `sl-metrics` crate: fixed-bucket latency histograms,
monotonic counters and named gauges, plus a Prometheus text exposition. Histograms and
the endpoint are **off by default** and local-only; nothing is sent anywhere by the server.

## Enabling

In `slrusted.toml`:

```toml
[metrics]
enabled = true            # collect histograms and counters
report_interval = 30      # log a one-line summary every 30 s (0 disables)
prometheus_bind = "127.0.0.1:9100"   # optional HTTP endpoint (loopback only)
```

- `enabled = false` (the default) disables histogram recording and periodic gauge refresh.
  Counters and the active-connection gauge still update when their registry is attached;
  they do not contain per-client information.
- `prometheus_bind` accepts only a loopback address (`127.0.0.1` / `::1`) with a nonzero
  port; any other bind is rejected at config load. The endpoint serves `GET /metrics`
  (and `/`) and refuses everything else. It runs on its own thread with a 2 s per-connection
  timeout and a 4 KB request budget.

## Environment traces

Per-subsystem diagnostics on stderr, all off by default and only meant for reproducing a report.
Each one logs decisions and state changes, never every quiet frame.

| Variable | What it logs |
|---|---|
| `SLRUSTED_INTERACT_TRACE=1` | refused door/locker interactions and why: no template, no door on the identity, no collider with that id, out of reach (measured distance, the point and the player), door busy (kind, destroyed, cooldown, locks), airlock members' locks and cooldowns |
| `SLRUSTED_DOOR_TRACE=1` | a door's collision state whenever it changes (enabled, trigger, progress, panel count) |
| `SLRUSTED_DOOR_TRACE=<net id>` | the above for that door only, plus every panel collider's world pose at each progress change |
| `SLRUSTED_ELEVATOR_TRACE=1` | chamber and passenger motion |
| `SLRUSTED_MOTOR_TRACE=1` | movement module decisions, rejections and the sweep contact that stopped a player |
| `SLRUSTED_PHYSICS_TRACE=<net id>` | one physical item: spawn inputs, solver motion and the wire snapshots it publishes |

## Console

- `metrics` — prints the histograms (mean/p50/p95/p99/max, µs) and the live gauges/counters.
- `metrics prometheus` — dumps the full Prometheus text to the console.

## What is measured

### Histograms (per-frame phases)

| Probe | Region |
|---|---|
| `frame` | the whole game frame |
| `net_poll` | transport + Mirror receive and event translation |
| `events` | draining and handling Mirror server events |
| `game_tick` | the gameplay simulation block |
| `net_send` | the Mirror send tick (entity states, batching, flush) |
| `preauth` | preauthentication processing |
| `round_build` | one round rebuild |

Each histogram keeps every sample in 64 log-spaced buckets (1 µs … ~18 s), so memory is
bounded regardless of run length. Mean and max are exact; percentiles are the upper bound
of the bucket containing the rank.

### Counters

`datagrams_received/sent_total`, `bytes_received/sent_total`, `batches_received/sent_total`,
`messages_received/sent_total`, `malformed_disconnects_total`, `fragments_dropped_total`,
`fragment_timeouts_total`, `send_queue_drops_total`, `preauth_rejected_total`,
`preauth_challenges_total`, `auth_failed_total`, `auth_ok_total`, `connections_total`,
`disconnections_total`, `round_restarts_total`, `rate_limited_total`.
`message_events_delivered_total` counts message-derived events removed from the Mirror event
queue by its consumer; it excludes connect/disconnect events and protocol pings/pongs.

### Replication counters

Filled once per Mirror send tick, so a frame that is not a send tick cannot double count:

| Counter | Meaning |
|---|---|
| `replication_ticks_total` | send ticks observed |
| `replication_states_total` | objects with a delta in the tick |
| `replication_entity_states_total` | `EntityState` messages added to reliable batchers |
| `replication_payload_bytes_total` | serialized owner+observer payload bytes |
| `replication_packed_bytes_total` | cached packed message bytes |
| `replication_shared_states_total` | entries whose owner and observer bytes are identical |
| `replication_uncached_states_total` | entries over the packed-cache bound, encoded on emit |
| `replication_batches_total`, `replication_batch_bytes_total` | batches and bytes handed to the transport |

These are owner-side counts: a batch is not a delivered datagram, and the transport copy,
fragmentation and retransmissions are not included. `replication_last_*` gauges repeat the values
of the most recent tick. `reliable_peer_peak_bytes` is the largest queued plus in-flight reliable
backlog of a single peer, which leads the aggregate `reliable_queue_bytes` when one client is
slow.

### Gauges

`active_connections` counts current Mirror connections, excluding the local server host;
`players` includes the host. Other gauges are `net_objects`, `physics_bodies` (collider
instances), `send_queue_datagrams`, `send_queue_bytes`, `pending_requests`, `fragment_assemblies`
and `resident_bytes`, plus the `replication_last_*` and `reliable_peer_peak_bytes` gauges from the
sections above. The send queue covers transport datagrams, not every reliable or RPC queue;
resident memory is an OS process measurement, not allocator usage.

When metrics are enabled, `fragment_assemblies` is refreshed after each transport update and
counts all incomplete assemblies still retained by the host. It may include a disconnected peer
until its state is removed or expires; it is a sampled count, not a per-packet event counter.
The bot includes it in load reports. The `net_send` histogram measures the duration of the send
phase, not the time each message spends waiting in a queue. Message
counters record received and sent messages, not successful completion of every handler.

## Security

- **No secrets**: keys, tokens and authentication material never reach a metric or a log
  line added here. Authentication outcomes are counted, not described.
- **No high-cardinality labels**: the only label is the histogram `le` bucket bound. There
  are no per-player, per-address or per-connection labels, and no Steam IDs anywhere.
- **No external telemetry**: the server initiates no outbound metrics traffic. The Prometheus
  endpoint is a passive, loopback-only scrape target.
- **No crash reports** are sent anywhere. Existing server logs stay local under the app
  folder (`ServerLogs/<port>/`), as in the official server.

## Benchmarks vs. live metrics

The `session_bench` and `replication_bench` examples use the same `sl-metrics` histograms
to report fixed-load scenarios offline. They are **simulated** sessions (no Unity clients,
no UDP) and are documented in [performance-report.md](performance-report.md). Live metrics
come from the running server with real clients.
