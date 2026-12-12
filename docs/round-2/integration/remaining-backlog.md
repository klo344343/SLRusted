# Round 2 remaining work

- **Adaptive Spawn Budget.** A pending observer must be distinct from an active observer. Late join
  publishes Started, all initial observers, Finished and then the local player. TargetRpc may
  bypass observers, and a second delivery channel has no ordering relation to the spawn channel.
  Introduce a single owner-controlled publication point, track explicit object references,
  retire or update pending entries on destroy/ownership/restart, and bound bytes and records before
  testing the four pacing profiles. Keep current immediate spawn behavior until this is verified.
- **Adaptive Physics.** The final source audit `05f96679e3616d42a0716c31396d450c03b77d09` fixes
  perpetual fallback from static kinematic bodies, but a missing or mismatched shared pool
  can prevent adaptive steps and the legacy feature path can inherit the global Rayon pool.
  Revise the bridge and provide a stable mandatory fallback with a fixed time ledger before
  attaching it. Variable sampling of doors/lifts, CCD and Stable transitions need parity evidence.
- **Gameplay.** Movement, hitbox preparation and other mechanics still run on the owner. Expand the
  graph only at a measured call site with known transitive reads and writes. Preserve the seven
  gameplay systems currently gated by position send until differential traces cover their timers,
  cooldowns, stamina and status effects. Rate-grid tests alone cannot establish gameplay parity.
- **SLForge.** Add scoped authoritative projections and composed world/plugin/player/object stamps
  before accepting any deferred plugin results. Establish stable per-plugin CPU attribution and
  policy inputs before using them for admission. Keep synchronous event behavior in the owner stage.
- **Transport.** Poll per-peer and global queue gauges under sustained slow receivers. Determine
  allocator overhead and simultaneous-client behavior. Audit higher-level Mirror buffering limits
  separately from LiteNetLib. The Micro-HID memory growth still needs a heap and workload trace.
- **Performance.** Confirm measured tail improvements with sustained equivalent mixed workloads,
  real clients and higher target rates after gameplay clocks are validated. Profile the idle CPU
  regression and 20/64-player session tails before changing worker defaults. Runtime Monitor can
  consume the sources listed in the architecture document as Phase I gains coverage.
