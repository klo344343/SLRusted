# Remaining blockers — night operation

Updated 2026-11-30 MSK.

1. **Spawn pacing.** TargetRpc and other direct paths can bypass observer membership. Cross-channel
   delivery has no application-order guarantee. See the [publication design](adaptive-spawn-budget.md)
   for the inventory and acceptance needed before implementing partial publication.
2. **Queue pressure.** LiteNetLib bounds datagrams and reliable queued/in-flight bytes. Mirror
   can materialize a burst in its batchers before LiteNetLib applies its cap. Global fairness under
   simultaneous slow receivers and a pre-transport memory cap remain open.
3. **Physics cadence.** Gameplay speed scales with its simulation clock. Rapier still samples the
   existing fixed step and stall cap. Proving equivalent interactions for a different dispatch
   cadence requires traces for moving collision geometry, lifts and CCD.
4. **Capture-backed hitbox validation.** Extracted schema and world assets are available. The
   optional hitbox pose capture is absent from the tested checkout.
5. **Client and gameplay handoff.** The official Unity client is reserved for owner QA. The
   gameplay worktree awaits its final report and acceptance together with the runtime changes.

See the [integration report](FINAL-REPORT.md) for command results and measurement limitations.
