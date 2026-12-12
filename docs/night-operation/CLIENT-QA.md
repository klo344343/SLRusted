# Client QA — night operation

The supervisor does **not** launch the official Unity client or a public server. Every item
below stays `CLIENT_QA_REQUIRED` until the owner tests a merged build.

## Owner handoff checklist

- Join, late join, reconnect and three consecutive restarts over the same UDP connection.
- Movement, stairs, elevators and hitboxes in the merged runtime/physics build.
- Firearm effects, ADS, reload/chamber animation events, SCP-127 sound compatibility.
- SCP-018/244/127 item effects and all night-run SCP abilities: role state, sounds, RPC
  visibility and interactions with doors/lights/Tesla.
- Replication order after mass spawn and late join (Spawn, TargetRpc, ChangeOwner,
  SyncVar, Despawn); confirm no stale serials or out-of-order packets.
- Voice channels, hints, CASSIE and any UI text touched by merged changes.
- Compare p95/p99 tails in a clean, exclusive run before claiming performance changes.

No checklist item has been executed in this operation.
