# Gameplay coverage — night operation

> Historical planning snapshot. Its missing-role and integration statuses are stale;
> see [the consolidation matrix](../gameplay-coverage-matrix.md).

Baseline source: `STATUS.md` at `103520a`. This file tracks night-run changes; it does not
claim client acceptance. No official client has been started.

| Area | Baseline status | Owner | Night-run change | Integration state |
|---|---|---|---|---|
| SCP-049 / 049-2 | attack/sense/call/revive, claws/consume/bloodlust implemented; gaps in lifecycle/RPC to audit | 06 | pending report | not integrated |
| SCP-096 | rage/slap/charge/cry implemented; PryGate open | 06 | pending report | not integrated |
| SCP-106 | attack/stalk/atlas/Pocket implemented; precondition open | 06 | pending report | not integrated |
| SCP-173 | observation/blink/teleport/snap/kill/breakneck/tantrum implemented; exact hitboxes open | 07 | pending report | not integrated |
| SCP-939 | claws/focus/lunge/cloud implemented; mimicry/ripples open | 07 | pending report | not integrated |
| SCP-079 | whole role missing | 07 | pending report | not integrated |
| SCP-3114 | whole role missing | 07 | pending report | not integrated |
| SCP-018 | physics/damage path implemented; client `Scp018Physics` RPC open | 08 | pending report | not integrated |
| SCP-244 | audit required | 08 | pending report | not integrated |
| SCP-127 | firearm implemented; sound compatibility unverified | 08 | first edits observed in `firearms/scp127.rs` and tests | not integrated |
| Item effects / damage / cooldown / lifecycle | partial matrix in STATUS | 08 | pending report | not integrated |
| Runtime / physics / replication | round 2.5 controls in place, opt-in parallel paths | 01–05 | first edits observed | not integrated |

Each integrated change must add or update a regression test. Data-dependent tests skip when
extracted fixtures are missing. `CLIENT_QA_REQUIRED` remains for all visual, audio and
network-visible behaviour.
