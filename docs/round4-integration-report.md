# Round 4 integration report

Status: integrated locally; **performance and client acceptance remain open**. The Monitor has English and Russian labels, but some dynamic messages remain English and visual acceptance is incomplete. This is not a claim that the full original specification has been accepted.

## Sources and commits

Base: `572d7bb1f0ab8d1851190f61cbe0ec9d6c4694cf` (`integration/round3-round35`). Runtime, Network and Gameplay branch histories were merged. Simulation had no branch commit beyond the base: its tracked and untracked results were copied without changing its worktree and committed as `6b09717`. Monitor `1e3a8b9` had uncommitted follow-up work when its prior session was stopped; that work was copied unchanged to a separate clean snapshot commit `1b44c79`, then merged. Neither source worktree was modified. The snapshot is not the prior agent’s claimed final acceptance.

Integrated commits through the code snapshot `e2558ca1e6e74877f527eb498c4ed01a5c2de631`:

```
e2558ca1e6e74877f527eb498c4ed01a5c2de631 Connect Round 4 runtime and replication telemetry
5052ff4fe73aebae6e72227f7d1a9305ba0a7438 Merge Round 4 monitor snapshot
1b44c7937a855b414dfe06a5f020e006c32bca3c Preserve Round 4 monitor fixes
b9116ab838548c5b7a80d6f06dce87e428fe7f83 Merge Round 4 gameplay investigation
85d271eb3d33c7f6010c2bfa7ae7852a68a489c3 Merge Round 4 network work
6b09717e50f0df1b7e4b21858aa8977045dea689 Integrate Round 4 simulation snapshot
6900f82609126ee389267dd404127969490e0002 Record Round 4 integration checkpoint
44c63a47e7e8952d286cd63686c2c70b1fa0fd2c Merge Round 4 runtime work
f11730e389b0a9fc903e4bf24d54b99d7801fe0d Close gameplay optimization investigation
1e3a8b92384c03b70841be67588282d15f3038e8 Stabilize monitor process identity and idle targets
ad92e9499889813e63f853d7977a64b58dd62218 Record gameplay optimization experiments
16972e775c5057d24e8e2400a58cd35b394f88ea Record gameplay worker pilot
b2d57d4ba0503d473e6b2440f102fca7d3de1297 Record final monitor verification
7b232d545d66c62499103b675604ac18a83f2476 Report replication volume and measure the stage without decoders
1681d3a5d49ef18457da5bb3eaa81eccc9c31038 Cut per-message work and redundant preparation from the send tick
7d2c353adfa7b5a48460d7ab9faf5e2bf6dba24e Serialize identical owner and observer payloads once
117cc38f9b88cbf3e9b55f93fed7bf2c2954ca50 Document round 4 runtime monitor
fcc4ffade7d5f9c8c595d7795102bc3680d1a755 Publish server runtime telemetry for the monitor
2719320f407a8deca2741f00260f03b613944c88 Add sl-monitor terminal runtime monitor
77c2917c228c2afc0fdb99dfc666e89d20eab08e Add versioned loopback telemetry endpoint
201502f2c1b48414c480053cba955854aa53c4c2 Trace moving Dummy dispatch preconditions
824d81f8bc8fdf325f1481381fd748a7b1ff46d4 Record alternating Dummy runtime comparison
bf9b6aa16e018f06bde18ff0673f3fee76e66690 Record remaining runtime validation gap
4245a59191b60bbba29d98f8c86efe60e3907d7e Expire stale batch cost estimates
2e44667ba6c628af227fc3fcc7e66ccadb169416 Record guarded runtime measurement attempt
fa50b32f6b74d9a61909f74bb287a2eaee743440 Measure authoritative barrier wait
17c38ce0302e7616dc8f37e7358a65c6ce42ebe8 Harden adaptive cost observations
e0f19134946611b283a7bee3c91d46582301094b Preserve shared capacity alongside Rapier
d4d23754dadb1d2b1244dee1831f9353ef0014c2 Separate pool scheduling experiment
e2ddedba85b83b6d5e637ef2087076c2f5771642 Centralize shared CPU reservations
cc2a7af7b3842ccc61ec9e1a680a7d61bedd2ccb Report worker occupancy and fallback causes
e2f11b7d7421b83bb5b1a532922a6f175a8cebf3 Expose scheduler decision in runtime snapshot
a30188ec3dced4b7ed15bbc8a4355605dcd4b829 Gate unmeasured runtime policy
caacd34c12b921b4e57f1e93dda5099bf7996c5e Harden and measure runtime experiment
90304e8ec29d93291deaa89437465077e8d6554e Prototype owner assisted runtime batches
ff11e6f3b15de933a941e8ad944623f89e1d5a5a Measure worker inline and scope join wall time
3499174d322b20bee3839e44401c3fe856480ed4 Document runtime investigation and execution contract
f1a03d3f41c39ba2f499aded2cc999f75ea15170 Add scoped runtime comparison harness
```

Use `git rev-parse HEAD` to obtain the exact current integration commit (a Git commit cannot contain its own hash). The next-stage worktrees should point to the same final integration commit.

## Integration decisions

No textual merge conflicts occurred. The physics benchmark had a redundant error conversion rejected by strict Clippy and was corrected. Monitor now reads the existing `TickRuntime::metrics()` pool counters, worker wall occupancy, owner assistance, barrier wait, fallback reasons, last scheduler decision and actual startup capacity reservations. It exposes the latest send tick’s shared/packed payloads, entity states and batches, and the world visibility rebuild count. Network transmit bytes and reliable backlog remain the existing transport counters. Rapier mode, step counts, available stage timings and collider count remain connected. Cumulative wall time is not CPU time; reasons may overlap and are not additive. No new pool was created, defaults stay sequential and experimental features remain opt-in.

Runtime preparation Timeline entries are event-driven and have no configured fixed Hz; the monitor now reports delivered events per wall second after two valid samples. Preparation timing, some physics body splits, per-worker CPU and reliable/unreliable message split remain unavailable. In particular profiling-only stage values must not be interpreted as measured zeros. Monitor supports `--lang en|ru` for its main interface labels; some dynamic diagnostic text remains English and full visual review is unfinished. Prometheus fallback exposes last-send replication values where its counters exist; missing values remain unavailable. See branch reports for remaining gameplay and network acceptance limitations.

## Verification

- `cargo fmt --all --check`: passed.
- `cargo clippy --workspace --all-targets -- -D warnings`: passed; strict Clippy also passed for `slrusted` with `rapier-parallel,round4-runtime-experiment,round4-pool-experiment`.
- `cargo test --workspace --jobs 2`: first run failed at the known random-sensitive `guard_shoots_class_d` (three hits instead of glass); isolated rerun and complete second workspace run passed. Do not treat this as fixing the flaky test.
- Combined-feature `cargo test -p slrusted --bin slrusted --features rapier-parallel,round4-runtime-experiment,round4-pool-experiment`: 35 passed after the follow-up. Each of those three features also passed an individual `cargo check -p slrusted`.
- Release `slrusted`, `sl-monitor`, `sl-bot` and experimental `runtime_session` built. Server/Monitor smoke: offline loopback server, matching server PID, Monitor `--check --json` exit 0, fixed mode with two workers and populated occupancy fields, graceful server exit 0. No official game client was launched.
- Workspace tests used locally extracted data through an ignored junction to `14-final-integration/data`. No extracted data or keys were staged. Automated tests provide coverage, not complete real-client confirmation of joins, reconnect, role change, teleport, movement, doors, elevators, hitboxes, inventory, weapons, SCP-018, HE, cleanup, reliable delivery or restarts.

## Moving-Dummy pilots

One run per combination, 16 settle and 32 measured ticks, one simulated observer, identical moving inputs, sequential Rapier, four requested preparation workers. The benchmark explicitly used `SLRUSTED_BENCH_MOTOR_MIN_PLAYERS=16` to exercise the existing gate; production defaults were not changed. The benchmark binary was built with both runtime experiment flags. Jobs and fallback are aggregate over settle and measured ticks. Output is histogram-based microseconds, not pooled exact percentiles. The limited fingerprints cover selected state, geometry revision and FPC movement wire, not the entire game state or all protocol traffic.

Within each of the six cases those fingerprints and total Mirror bytes matched across all four modes. Workers executed jobs in every parallel run. No named competing benchmark or build was detected, but estimated background CPU ranged from 0.47 to 2.47 core equivalents; this short fixed-order, single-run matrix is not isolated acceptance evidence and does not establish a speedup. Raw logs and JSONL are local under `D:/SLRusted-night/round4-integration-pilots.*`.

| TPS | Dummy | Mode | p50 µs | p95 µs | p99 µs | Jobs | Fallback |
|---:|---:|---|---:|---:|---:|---:|---:|
| 120 | 20 | sequential | 512.0 | 709.8 | 709.8 | — | — |
| 120 | 20 | fixed | 512.0 | 660.7 | 660.7 | 144 | 0 |
| 120 | 20 | auto | 512.0 | 571.4 | 571.4 | 144 | 0 |
| 120 | 20 | hybrid | 724.0 | 1024.0 | 1276.4 | 3 | 46 |
| 120 | 100 | sequential | 1448.0 | 1666.2 | 1666.2 | — | — |
| 120 | 100 | fixed | 1448.0 | 1519.5 | 1519.5 | 144 | 0 |
| 120 | 100 | auto | 1439.6 | 1439.6 | 1439.6 | 144 | 0 |
| 120 | 100 | hybrid | 1448.0 | 1808.8 | 1808.8 | 48 | 1 |
| 120 | 200 | sequential | 2896.0 | 4353.5 | 4353.5 | — | — |
| 120 | 200 | fixed | 2048.0 | 2265.5 | 2265.5 | 144 | 0 |
| 120 | 200 | auto | 2896.0 | 3617.2 | 3617.2 | 144 | 0 |
| 120 | 200 | hybrid | 2721.6 | 2721.6 | 2721.6 | 48 | 1 |
| 255 | 20 | sequential | 512.0 | 654.9 | 654.9 | — | — |
| 255 | 20 | fixed | 512.0 | 724.0 | 779.7 | 144 | 0 |
| 255 | 20 | auto | 512.0 | 589.6 | 589.6 | 144 | 0 |
| 255 | 20 | hybrid | 512.0 | 682.9 | 682.9 | 3 | 46 |
| 255 | 100 | sequential | 1448.0 | 1656.2 | 1656.2 | — | — |
| 255 | 100 | fixed | 1448.0 | 1448.0 | 1453.9 | 144 | 0 |
| 255 | 100 | auto | 1448.0 | 1448.0 | 1485.9 | 144 | 0 |
| 255 | 100 | hybrid | 1448.0 | 1890.6 | 1890.6 | 48 | 1 |
| 255 | 200 | sequential | 2896.0 | 3670.7 | 3670.7 | — | — |
| 255 | 200 | fixed | 2675.4 | 2675.4 | 2675.4 | 144 | 0 |
| 255 | 200 | auto | 2048.0 | 2961.6 | 2961.6 | 144 | 0 |
| 255 | 200 | hybrid | 2834.8 | 2834.8 | 2834.8 | 48 | 1 |

## Release launch (PowerShell)

```powershell
$bin = 'D:\SLRusted-night\15-round4-integration-target\release'
$data = 'D:\SLRusted-night\14-final-integration\data'
$env:SLRUSTED_MONITOR_TELEMETRY = '127.0.0.1:9700'
& "$bin\slrusted.exe" --offline --bind 127.0.0.1 --port 7777 --data $data
# In another shell:
& 'D:\SLRusted-night\15-round4-integration-target\release\sl-monitor.exe'
& 'D:\SLRusted-night\15-round4-integration-target\release\sl-monitor.exe' --check --json
& 'D:\SLRusted-night\15-round4-integration-target\release\sl-bot.exe' load --data 'D:\SLRusted-night\14-final-integration\data' --binary 'D:\SLRusted-night\15-round4-integration-target\release\slrusted.exe' --clients 1 --seconds 10
```

`--offline` is for local testing; production authentication and server settings require the owner’s own configuration. No push or merge into main was made. Next-stage worktrees are local, from the report commit, and contain no further optimization work.

## Follow-up after initial integration

Monitor now supports `--lang en|ru` for main labels and help, retains raw server names and logs, and makes the network counters scrollable. Prometheus last-send volume preserves absent fields as unavailable. Timeline frequency derives from explicitly counted delivered events over a wall-time sampling interval, rather than the periodic-clock counter, which does not count queued events. First samples and counter resets have no derived rate. The final `cargo fmt --all --check`, strict workspace Clippy, full workspace tests, and 35 combined-feature server tests passed. Tests cover language selection, unchanged snapshot data, event delivery counts, rate resets, and partial Prometheus metrics. Some dynamic messages remain English, and a real terminal and client acceptance remain open.
