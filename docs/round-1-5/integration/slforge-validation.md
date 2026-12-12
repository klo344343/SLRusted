# SLForge validation and safety contract

Game API state is published only for the synchronous owner-thread console-command call; it is
unavailable in player, connection and damage events. It is cleared even if the command unwinds.
Native callbacks check the runtime owner and a per-context reentry guard. Opaque tokens resolve
only on the owner thread to `Rc<RefCell<...>>` contexts, whose mutable borrows are checked at
runtime; the service context owns its `GameApp`. Nested managed callbacks cannot access Game API,
and nested service operations are rejected while the service context is in use. The SDK checks the managed owner thread before
reading dispatch pointers. Trusted managed/native code is still capable of violating the FFI
contract; this is not a sandbox or a proof by a dynamic undefined-behavior detector.

ABI version 2 adds a monotonic operation ID. One pending bounded response is retained until the
same ID and exact request are retried; a different request cannot evict it and a completed ID
cannot replay. An abandoned pending response blocks new operations until shutdown. `service_drain`
does not remove new events while replaying a pending response. Counter events are bounded and
losses logged. Restart drops pending state; token IDs and handle generations are not reused.
Plugins and host must be rebuilt together: the host rejects version 1 before dispatch setup.

The production event bus holds weak host references and expires owner-scoped subscriptions.
CLR tests exercise in-process host restart and host release. A server/bot smoke exercised two
connections, stale player/object handles, command reload/unload/load, service calls, wrong-thread
rejection and clean shutdown. The two connections received distinct IDs; identical-ID reuse is
covered by the handle-table regression rather than that smoke. See `test-results.md` for exact
scope. A game client was not launched.
