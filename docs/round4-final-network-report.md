# Round 4 final network report

## Current outcome

Network Thread: **EXPERIMENTAL_WITH_LIMITATIONS**. The transport is feature-gated and
disabled by default pending Round 4.5 integration acceptance. The experiments below show
potential, but they do not establish production readiness or real-client acceptance. The main
thread retains the authoritative game and plugin work.

Voice: **REJECTED** for the measured alternative routing cache; retain the existing sequential
path. Replication preparation: **EXPERIMENTAL_WITH_LIMITATIONS** for the existing opt-in FPC
executor; no new recipient-parallel candidate was accepted. Monitor: see the final verification
section below for availability and checks. ACK and retransmission counters are not implemented;
handoff to transport is not client delivery.

## Final Monitor integration and verification

Monitor integration: **ACCEPTED** within the measurement limits below. The optional structured
snapshot and Prometheus expose the transport mode, last observed thread state, cumulative actual
thread CPU time and its monotonic sample time, separate cumulative work/wait wall time, queue
messages/bytes, the dequeued in-flight batch, queue wait totals and sample counts, stale commands,
overflows, and the one-core network reservation. Existing transport reliable-byte backlog remains
separate. Monitor computes CPU percent from successive CPU and corresponding sample-time deltas,
relative to one logical CPU. A repeated or unavailable sample is N/A; CPU is not inferred from
wall occupancy. Queue latency is a lifetime mean to dequeue, not a percentile or delivery time.
The in-flight charge covers the whole dequeued batch until processing ends, including commands
already handed to Host. Gauges are point-in-time samples and are not high-water marks.

ACK, retransmission, total rejected-command and total transport-error counters are unavailable
and shown as N/A. A failed state is observable, but does not quantify errors. Thread counters are
unavailable in Sequential and older snapshots; old telemetry is accepted without inventing
zeroes. Actual client delivery cannot be inferred from these transport counters. Prometheus thread
samples update approximately once per second except for the lightweight current in-flight gauges;
metrics require the existing metrics configuration. On Windows the OS CPU clock is relatively
coarse. On abnormal thread exit, last observed queue/in-flight values may no longer describe
post-unwind memory. Worker and network CPU budgets are reservations, not affinity or exclusive cores.

Fresh release smoke on loopback, without Cargo/compiler processes: Sequential joined 4/4 bots,
and the structured and Prometheus Monitor checks both reported Sequential with thread metrics
unavailable; shutdown succeeded. Network Thread joined 20/20 bots with four concurrent lobby
speakers: 185 waves produced 14,060 expected and received copies, with zero missing, duplicates,
unexpected or overflow; shutdown succeeded. Both Monitor sources reported Network Thread,
running state and actual CPU samples. After the final TUI-only scroll fix, a fresh eight-second
threaded smoke delivered 5,624/5,624 voice copies, also without missing, duplicate, unexpected or
overflow frames. This is a local synthetic voice smoke, not a Unity-client, codec, packet-order,
or sustained high-load acceptance test. Raw bot reports are in
`D:/SLRusted-night/16-network-parallelism-target/monitor-smoke-{sequential,thread}[-final]`.
Final release SHA-256: Sequential server `3E6E64F220CDD449E0C6AD25958EB34F9859BB4D7D08FC0BAF7F14771BD3DA2A`,
Network Thread server `3DAD93B0477C4CC7A5EC0B37EF0FEF85B450B91012C2955161E57D4F9D4C9D25`,
Monitor `4864E9295226E4E91EF8D072EC043E99F407D21B913DC950801A9A26BF9ABFD3`,
bot `9CE705FB3570149FC9D670FB6BA86DA225AF3E0C58DE37C2EFE9E0F324951A58`.

Checks: `cargo fmt --all --check`; strict workspace Clippy with `-D warnings`; strict Clippy
with the compatible network-thread, runtime, pool, Rapier and profiling features combined;
workspace tests; targeted `sl-net`, `sl-metrics`, `sl-telemetry` and `sl-monitor` tests; and
release builds of the server in both modes, Monitor and bot. The full workspace was run before
the final Monitor-only scrolling fix; afterwards all 36 Monitor tests and strict workspace
Clippy were repeated. One manual connection-count stress test remains ignored in the targeted
suite; earlier stress results are recorded below.

Integrator: keep `network-thread-experiment` off for normal builds; enabling it is an explicit
build-time choice (`cargo build --release -p slrusted --features network-thread-experiment`)
and reserves one logical CPU slot. Set `SLRUSTED_MONITOR_TELEMETRY` to a
loopback address to publish the read-only snapshot, then point `sl-monitor --telemetry` at its
`/v1/snapshot` URL. The existing enabled metrics endpoint is an alternative via
`sl-monitor --metrics`; select Russian or English with `--lang ru` or `--lang en`. Round 4.5
must decide joint integration, calibrate the shared CPU budget and establish real-client and
long-duration acceptance. The earlier throughput results do not prove equal delivered work.

## Historical investigation and measurements

The following sections preserve the chronology and measurements. Checkpoint status statements
describe only the time at which they were written and are superseded by Current outcome above.
The original baseline was `0139a9ad4de67efc4ae74797023452fbeb876fd6`.

## Historical source investigation: execution and evidence

The game owner holds `Session`, `World`, `MirrorServer`, `NetDriver`, `UdpHost` and `Host`.
The outer loop calls `NetDriver::poll_receive`: `UdpHost::poll` drains a bounded number of
socket events, calls `Host::update` and flushes datagrams, then the owner handles transport
events and synchronously decides connection requests. Mirror events and game/plugin handlers
run on the owner. `poll_send` broadcasts packed states, moves each Mirror transmit into
`Host::send`, and flushes UDP. The loop separately flushes pending traffic; the existing clocks
and phase ordering are unchanged.

`Host` owns peers, retransmission and ACK state, fragmentation, event and datagram queues.
Reliable admission uses existing per-peer and global byte budgets; rejection in the driver
causes disconnect. IDs can be reused (`next_peer_id` consumes `free_ids`), so an asynchronous
command addressed solely by the present numeric ID could reach a later connection. A transport
thread also needs a request/decision handshake without transferring preauthentication, plugins,
Mirror lifecycle or mutable game state away from the owner. Shutdown and connection errors need
an ordered, bounded response protocol. These are engineering constraints, not evidence that a
thread cannot be made safe or fast.

`World::prepare_tick` reuses a visibility index only when both revision and active slot assignment
are unchanged; shared owner/observer serialization and packed caches already exist. FPC packet
preparation mutates per-recipient send state on the owner; its existing scoped executor has a
128-by-128 staging limit and returns ordered results before sending. `Session::on_voice` checks
current speaker and recipient state on the owner and caches a packed voice frame per resulting
channel for that invocation. Moving those checks to a worker or retaining a recipient list across
state changes needs an explicit validity contract.

The preceding [network report](round4-network-report.md) measured synthetic Mirror broadcast and
batch drain without UDP; its 100-recipient, stable-dirty production-stage p95 was 467 → 297 µs
across that earlier change, under reported competing load. Its loopback tests were correctness
smokes and not transport throughput measurements. The earlier packing experiment showed no
consistent win; those historical results cannot measure a new independent transport thread.
`Probe::NetPoll` includes receive, host update, flush, and owner-side transport event handling;
`Probe::NetSend` includes replication broadcast, transport admission and UDP flush. Neither
separately measures transport CPU or voice. See also [Round 3.5](round35-network-optimization.md)
and the [runtime contract](round4-runtime-contract.md).

## Historical source investigation: candidate status and missing measurements

No candidate was implemented or benchmarked in this checkpoint. The independent transport thread,
limited socket-only split, voice changes and recipient-parallel preparation were **unassessed**,
not rejected by a pilot. No CPU slot was reserved, no queue contract or new telemetry was added,
and the sequential mode and production defaults remain unchanged. The source review alone does
not establish that transport is cheap, that a new thread is unprofitable, or that the goal has
been met.

During the investigation another Cargo release build targeting
`D:/SLRusted-night/17-gameplay-parallelism-target` was active. It was not stopped, and no
comparative benchmark was run concurrently. No shared benchmark-lock agreement was established.
A clean worktree and baseline were verified at the start; the D: volume had approximately 148 GiB
free. The game client was not launched. No data, extracted assets, keys or other worktrees were
modified.

The checkpoint identified the need to measure the transport on independent loopback connections,
including owner CPU, frame and network phase percentiles, datagrams, bytes, delivery latency,
queue/backlog and memory. Add controlled loss, fragments, slow peers, churn, restart and
multi-speaker voice fixtures, and distinguish real sockets from synthetic recipients. Establish a
shared lock with the Gameplay work and reject contaminated samples. For any proposed split,
bound both queue entries and bytes, preserve reliable failure semantics, tag all connection work
with generations, account for the network thread in the shared CPU budget, and test lifecycle,
ordering and failure paths before a matched A/B pilot. A network thread would require genuine
per-thread CPU and queue latency/depth telemetry; occupancy wall time is not CPU time. The
Monitor contract and integration tests must be extended only for metrics actually measured.

No new release builds or local A/B numbers are claimed here; the limited loopback run is described below. The prior
integration checks are recorded in [the integration report](round4-integration-report.md); they
are not a substitute for validating a future implementation. Full workspace retesting of the
unchanged production baseline was intentionally not repeated. Client acceptance remains open.

## Preliminary 20-connection loopback baseline

After the competing Cargo processes had exited, one local `sl-bot load` run used the existing
Round 4 integration release executables, private extracted data, 20 independent loopback
connections, seed 12345, and a six-second steady-state window after all joins. No named Cargo,
`rustc` or `runtime_session` process was observed in the process snapshots during the run, but
there was no agreed lock or continuous background-load measurement. This is a preliminary smoke,
not an isolated baseline, candidate comparison, or 120/255 TPS result. No voice, controlled
loss, churn or restart was exercised.

All 20 joined and remained alive; there were zero bot poll failures, unexpected disconnects,
undecodable messages or duplicate spawns. The report recorded 112 preauthentication rejections
across startup; their cause was not investigated, so they should not be interpreted as clean
connection admission. During the six-second window, 360 game-tick samples had histogram bucket
upper bounds p50/p95/p99 of 2.896/4.096/4.096 ms; 3181 frame samples had upper bounds
0.04525/2.896/4.096 ms. The two endpoints recorded 20 active connections and 653 objects;
RSS was 175,730,688 → 176,087,040 bytes. Send queue samples were zero and queue-drop counter
was zero, which does not establish a queue high-water mark or reliable delivery. The report
records 202 ms until the player gauge returned to baseline, not a proof of memory recovery.

Raw local output: `D:/SLRusted-night/16-network-parallelism-target/baseline20/load-20.json`.
Command: `sl-bot load --data <private-data> --binary <integration-slrusted> --clients 20
--seconds 6 --metrics --report <baseline20>`. Executable SHA-256: server
`F648DB99138C431D96D12159BA28BC89A43B70BA8192EFB9C8C4B25C60988430`, bot
`5E5A6D179E502F07DD05ECCBF39CAF614BFE6C6C37B6E09C6DEAF99B368F86C7`. These existing artifacts
were not rebuilt in this worktree; the reported hashes identify the binaries, not their source
provenance. Network phase, CPU, delivered latency, retransmission and allocator measurements are
absent from this bot report.

## Historical integration checkpoint

At this checkpoint no production files had been changed and no candidate was ready to enable.
The subsequent sections record the implementation and tests. The report commit can be
identified with `git log -- docs/round4-final-network-report.md`; a Git commit cannot contain its
own hash.

## Experimental network-thread pilot (work in progress)

An opt-in `network-thread-experiment` candidate moves `UdpHost` and `Host` to a persistent
thread; the owner retains Mirror and gameplay. Bounded message/byte queues fail the transport
explicitly on overflow, commands use peer generations, and request decisions check the pending
request identity. One CPU slot is reserved. Prometheus receives queue, cumulative latency,
wall-work/wait and sampled thread CPU data. The feature is not accepted: shutdown/restart,
loss/retransmission, lifecycle ordering, queue saturation and Monitor integration require further
validation, and no production default changed.

One six-second loopback pair at 120 TPS used distinct loopback IPs and 20/100/200 real protocol
connections. Frame p95 bucket upper bounds in milliseconds (sequential → threaded) were
4.096 → 2.896, 8.192 → 4.096, and 23.168 → 11.584. Net-poll p95 was 0.724 → 0.002828,
2.896 → 0.008, and 8.192 → 0.016. At 200, game ticks sampled 403 → 678 in six seconds;
neither result establishes stable 120 TPS. These single fixed-order runs lack a benchmark lock,
continuous competing-load monitoring, repeated pairs, delivery-latency and full equivalence
checks. They are exploratory, not acceptance. Reports and executable hashes are under
`D:/SLRusted-night/16-network-parallelism-target/pilot/`.

The earlier 112 preauth rejects were not individually recorded. A new three-client same-IP
control recorded 12 reason-12 (`RateLimit`) rejections, matching the server count of 12; the
20-client distinct-IP pilot had zero. The bot now supports distinct local loopback addresses.
The original count remains unattributed, but the control demonstrates the shared-IP limitation.

Default workspace Clippy passed. Workspace tests with private data passed on rerun after placing
the test server at the path expected by the fixture; the first attempt failed because the server
binary was absent there. Targeted threaded tests and the 20-client UDP loopback suite passed.
Further required work includes 255 TPS, matched repeated pilots, loss and voice workloads,
feature-combination checks, and integration of queue/CPU telemetry into Monitor.

## Repeated 15-second loopback comparisons

At commit `64633e0`, existing saved sequential and experimental release binaries were run in
three alternating-order pairs for each of 20, 100 and 200 independent loopback connections at
120 and 255 configured TPS. There were no named Cargo/compiler/server/bot processes at the start
of each run; this was not continuous process or system CPU monitoring, so isolation is not
established. Each steady-state window was 15 seconds after clients joined. All runs reported all
clients connected without bot poll errors. Results below are ranges of per-run histogram bucket
upper bounds (milliseconds), not pooled exact percentiles.

| Connections | Target TPS | Sequential frame p95 | Threaded frame p95 | Sequential observed TPS | Threaded observed TPS |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 20 | 120 | 2.896 | 2.896 | 119.9–120.1 | 120.0 |
| 20 | 255 | 4.096–5.792 | 2.896 | 222.7–252.6 | 253.5–253.8 |
| 100 | 120 | 8.192 | 4.096 | 118.0–119.5 | 119.9–120.0 |
| 100 | 255 | 8.192–11.584 | 5.792 | 130.4–143.8 | 194.2–209.5 |
| 200 | 120 | 16.384 | 8.192 | 78.2–86.8 | 118.4–119.4 |
| 200 | 255 | 16.384 | 8.192 | 86.4–91.8 | 145.9–154.3 |

TPS here is game-tick histogram count divided by the recorded load window; it is not a full
input/output equivalence measure. Bot-observed counts do not cover every delivered message. The
Mirror sent counter varied across repeats (for example 100/120 threaded 362,680–515,545), and
the end snapshots sometimes contained queued command bytes or reliable backlog. Thus equal
useful work, delivery latency, complete draining, process/owner CPU, ACK/retransmit rates and
absence of deferred work are **not established**. Do not accept the candidate from these numbers.
The local JSON reports are `D:/SLRusted-night/16-network-parallelism-target/pilot/final-*`.

The existing opt-in threaded UDP connection-count stress test passed for 1, 20, 50, 64, 100 and
200 sockets, checking ordered reliable messages. A separate 20-client threaded run with a
32-second window reported three reconnects, two scene restarts, no bot poll errors and clean
server shutdown. These tests do not establish correctness under controlled loss or slow clients,
peer-ID reuse coverage, shutdown delivery, memory plateau or voice under load. In particular,
thread shutdown drains submitted commands into the transport but does not wait for outstanding
reliable acknowledgements. This remains an integration blocker for any claim of graceful delivery.
Voice and recipient-parallel replication were not newly measured or optimized; the prior packing
result is not evidence about a new candidate. Monitor UI and telemetry schema integration remain
open. No production acceptance or Round 4 closure is claimed.

## Bounded shutdown and loss test

Status: **EXPERIMENTAL_WITH_LIMITATIONS**. The experimental server's explicit shutdown first
flushes Mirror, then drains accepted commands and services transport ACKs and retransmission for
up to two seconds. It logs deadline expiry, remaining reliable queue charges, charges discarded
on peer teardown during the drain, and reliable commands rejected during the drain. These are
transport byte charges and command counts, not counts of undelivered application messages. An
unexpected error or panic is reported as an error; `Drop` still uses an immediate deadline rather
than guaranteeing delivery on abnormal exits. No delivery guarantee is claimed on forced exit.

New focused tests exercise a fragmented reliable message acknowledged before shutdown, a silent
receiver whose backlog remains at the deadline, and a UDP proxy dropping one channeled fragment
before successful reassembly. They do not prove all loss, duplicate, ordering, reconnect or
slow-client cases. Existing threaded `sl-net` tests and differential replication tests passed.
`cargo fmt --all --check`, default workspace strict Clippy, combined-feature strict Clippy,
workspace tests with local extracted data, and an experimental release build passed. A 20-client
loopback smoke passed; the server logged zero outstanding/discarded reliable charges at shutdown,
after bots disconnected. These checks do not prove memory plateau or full game-client behavior.

Voice routing and recipient-parallel preparation remain **EXPERIMENTAL_WITH_LIMITATIONS** as
investigations: no new multi-speaker load, candidate, or performance acceptance has been completed.
The existing sequential implementations remain in place; no claim that further optimization is
unprofitable is made. Network Thread Monitor integration, controlled slow-peer isolation,
deterministic end-to-end message accounting and latency, repeated post-change A/B, and full
shutdown behavior on errors remain open. The feature remains off by default and should not be
integrated as accepted until these gaps are closed.

## Targeted delivery and Network Thread correctness

Status: **EXPERIMENTAL_WITH_LIMITATIONS**. The dedicated local transport fixture
`cargo run --release -p sl-net --example delivery_compare --features network-thread-experiment --
<sequential|threaded> <clients> [messages-per-client]` creates independent UDP sockets and
sends deterministic ordered reliable payloads. Each received message is checked for its
recipient, sequence, size and every payload byte; gaps, duplicates and reordering fail the run.
It measures elapsed time from admission attempt to client receive event using a bounded
microsecond histogram. Each wave waits for all clients; these are transport latencies including
fixture polling, not one-way network latency or live gameplay throughput. The fixture verifies
no additional messages in a 250 ms drain observation and requires the sampled queued command,
in-flight command and reliable transport bytes to reach zero. This last result is not proof
that all memory was returned to the operating system. Worker-owned in-flight command counts and
bytes were added to `Stats`: the worker can take a bounded queue batch while the owner refills
the queue, so the two must be considered together. These snapshots are not an atomic global
memory accounting and the existing per-peer/global Host budgets remain in force.

One fresh release comparison, 128 ordered messages per socket, on loopback; times are µs and
latency is measured at the recipient. The run did not monitor all competing OS load and is not
an acceptance benchmark.

| mode | sockets | sent = received | p50 | p95 | p99 | delivery wall ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| sequential | 100 | 12,800 | 2,568 | 4,459 | 8,075 | 641 |
| threaded | 100 | 12,800 | 2,629 | 3,644 | 4,357 | 633 |
| sequential | 200 | 25,600 | 5,368 | 8,774 | 13,696 | 1,145 |
| threaded | 200 | 25,600 | 3,652 | 5,877 | 6,918 | 913 |

A separate run before the in-flight accounting change used the same payload and 200 sockets for
8,000 waves: 1,600,000/1,600,000 messages delivered exactly in order, p50/p95/p99
3,681/5,849/7,315 µs and zero sampled backlog after 250 ms drain. The bounded-histogram fixture
and all 200 clients were in one process. Its RSS at seconds 10/30/50 was
12,111,872/12,144,640/12,144,640 bytes, private bytes 15,921,152/15,835,136/15,835,136.
The sample shows a short plateau with clients retained, not isolated server RSS or post-disconnect
memory recovery; sample data is local at
`D:/SLRusted-night/16-network-parallelism-target/delivery-bounded-soak-memory.json`.

A real UDP proxy suppressed all server-to-client channeled data for 12 seconds while allowing
control traffic: 32 fragmented messages arrived exactly once in order after the loss and the
sampled reliable backlog drained. This is not a full disconnect or arbitrary loss pattern. A
non-polling peer with a 64 KiB reliable limit was disconnected on overflow while a second peer
received its message; the command queue and reliable backlog drained afterwards. This is a
small two-client isolation fixture, not a fairness guarantee under global saturation. A separate
UDP test waits for peer-ID reuse, confirms its generation changes and verifies that a stale send
is rejected while the current-generation send is delivered. Ten repeated bursts also drained to
zero with bounded handoff counters. Queue-full and shutdown tests from the prior stage remain.

`cargo fmt --all --check`, strict Clippy for `sl-net` with the experimental feature and the
`sl-net` test suite passed. Workspace testing was deliberately not repeated. The live-server
workload, arbitrary loss/reordering/ACK loss, long slow-peer and churn soaks, stale event delivery,
long-term post-disconnect memory recovery, and a continuous-load throughput fixture remain unverified.
The thread therefore stays disabled by default; do not infer production acceptance from this
bounded transport fixture.

A follow-up with the same bounded fixture, 200 clients and 8,000 waves delivered
1,600,000/1,600,000 messages in 56.26 seconds (p50/p95/p99 3,647/5,739/7,206 µs).
After the delivery check it requested all disconnects, observed all peer-disconnect events,
dropped all client hosts and polled the server for eight seconds. Sampled handoff plus reliable
backlog was zero at both endpoints. Whole-process RSS decreased from 12,009,472 bytes at second
55 to 6,176,768 at seconds 61–65; private bytes fell from 15,716,352 to 9,859,072. This one
process includes the fixture, its bounded latency histogram and all clients, so the decrease is
not an independent accounting of server allocations and does not establish a long-term leak-free
server. Raw samples are at
`D:/SLRusted-night/16-network-parallelism-target/delivery-recovery-memory.json`.

## Voice and recipient preparation investigation

**Voice:** The current owner-thread router and shared per-output-channel frame encoding remain
in use. `crates/sl-game/examples/voice_route_bench.rs` creates 20/100/200 synthetic ready
Mirror recipients, 4 or 20 speaking humans, and calls the real `Session::on_voice` in stable
speaker order with 64 opaque bytes per frame. It verifies each recipient's speaker order,
channel and every payload byte, and prints a fingerprint. The fixture has 20 warmup and 100
measured groups; it excludes UDP, real microphones, codec, physics/LOS and game clients. It
uses one process and counts a group of speakers with the same timestamp, not parallel calls.

An opt-in `sl-game/profiling` build additionally records `voice_recipient_check`, `voice_pack`
and `voice_send_packed`; this is diagnostic wall time per scope, not uninstrumented end-to-end
cost. With 200 recipients and four speakers, 120 groups produced 96,480 check scopes (includes
self/host early exits), 95,520 send scopes and 480 pack scopes. Their p95 wall times were
300 ns, 400 ns and 700 ns respectively, with no samples dropped. Windows CPU clock granularity
made most individual CPU samples zero, so these numbers must not be interpreted as measured CPU
or added as a frame-time estimate. Profiling raised the group p50 from roughly 0.18 ms to
0.94 ms; A/B comparisons below use builds without profiling. The fixture separately times Mirror
flush and isolated frame packing, not UDP sending. Reports are local under
`D:/SLRusted-night/16-network-parallelism-target/voice-pilot/profile-*`.

A candidate replaced the per-frame hash map of encoded output channels with a small linear
vector, keeping all authoritative checks and immediate sends on the owner thread. Five
alternating pairs per population and speaker count used the same fixture; all expected recipient
messages, bytes, channel and order matched and the printed fingerprints matched. The table shows
medians of five run-level p95/p99 values, in µs for a complete group of `on_voice` calls. They are
not pooled percentiles. Before the first series no named compiler/server process was found; the
recorded second series did not repeat that check, and OS background CPU was not continuously
monitored.

| recipients | speakers | baseline p95 / p99 | candidate p95 / p99 |
| ---: | ---: | ---: | ---: |
| 20 | 4 | 18.5 / 26.5 | 17.2 / 21.8 |
| 20 | 20 | 86.4 / 115.8 | 91.4 / 108.5 |
| 100 | 4 | 113.4 / 146.6 | 110.9 / 124.1 |
| 100 | 20 | 411.2 / 475.1 | 364.2 / 524.2 |
| 200 | 4 | 220.4 / 233.6 | 207.2 / 241.9 |
| 200 | 20 | 778.5 / 842.8 | 720.6 / 1,139.6 |

**REJECTED:** retain the existing hash map. The candidate's measured p95 improvements at larger
populations were accompanied by unstable/worse p99, notably +35% at 200/20 and +10% at 100/20;
no full-frame or network benefit was established. Individual short runs are noisy; this result
does not prove a vector always regresses. Raw paired output is `voice-pilot/pairs.txt`.
Baseline/candidate binary SHA-256: `E69D35464B9C393E99D353511B1764B48F6E3EC2ECF6D392D6F9283257003190`
and `06C3871A115C02F8D7EA45FD1A4A53B958ED28B642AA6DA42D51810EDC47CA27`.
No alternate voice worker pool or asynchronous recipient snapshot was implemented. The
instrumented scopes are feature-gated and do not change the default path.

For actual local transport, `sl-bot load --voice-speakers N --distinct-loopback` runs in the
lobby with N speakers at an intended 100 ms interval and validates synthetic 64-byte frame
sequences and contents at each receiver after a two-second drain. The set-based UDP tracker does
not check arrival order; the synthetic Mirror fixture does. The bounded tracker fails on
missing, duplicate, unexpected, or overflow frames. It is not a codec or Unity-client test.
Six one-off six-second windows used 20/100/200 UDP connections and four/twenty speakers;
all expected recipient copies were observed, with zero missing/duplicate/unexpected/overflow:
4,256/21,280 at 20, 22,176/112,860 at 100, 44,576/222,880 at 200. Actual wave counts were
56 except 100/20, which had 57; the interval is not a guaranteed input rate. These are lobby
roles, not radio, proximity, SCP or spectator workload coverage. Timings include a two-second
drain in the reported metrics window. The raw local JSON is under `voice-pilot/udp-*`. The
six runs used the saved pre-instrumentation sequential server binary
`99FCDB73A46D4B373CF72CD4A5F8CC72FB4D1C5E7128AD7B7AE9EBBC9916166F`; after a tracker refactor,
a fresh four-client/two-speaker smoke saw 174/174 copies. No live-client audio acceptance is
claimed.

**Replication preparation:** no new candidate is accepted. `World::prepare_tick` reuses the
revision/slot-keyed visibility index and shared owner/observer serialization. Recipient-specific
FPC `prepare_position_packet` mutates `PositionHistory` on the owner; the existing
`TickRuntime::QueryWorker` can encode independently prepared packets in the shared scoped pool,
then the owner emits in original order. Its existing staging gate limits both dimensions to 128,
and production settings leave it disabled by default; 200-recipient preparation is sequential.
The earlier Round 4 packed EntityState experiment did not demonstrate a win and is not rerun
without a new basis. Existing FPC benchmark evidence in the Round 3 audit was mixed, involved
synthetic loads and did not establish a general crossover. This investigation did not create or
measure a new recipient-preparation worker candidate and does not prove that none can win;
any future work needs deterministic per-recipient state/bytes, revision/generation validation,
worker activity, barrier/CPU and full-frame measurements. No extra pool, scheduler, transport,
frequencies or production mode changed.

Checks: `cargo fmt --all --check`; strict Clippy for `sl-game` and `sl-bot` with `sl-game/profiling`;
`sl-game` voice integration and voice unit tests; the bot synthetic-frame decoder regression;
and the four-client UDP smoke. Full workspace tests were not repeated as requested. The
experimental transport remains opt-in.
