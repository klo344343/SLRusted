# Semantic integration review

- `World` lifecycle invalidation and replication revision are separate mechanisms: destroying an
  identity advances the epoch, removes cached payloads, and advances observer revision. Scene
  clear invalidates both. Monotonic IDs and differential replication tests exercise these paths.
- Dirty tracking reconciles encoded `SyncVars`, including external writes; its byte-scanning cost
  is a performance question and still needs the isolated workload comparison.
- Managed callbacks may run while event or gameplay state is borrowed. The server now withholds
  Game API pointers on those paths; direct console commands use an explicit scoped publication.
  Nested service and Game API calls that could alias an active context are rejected.
- Optional profiling changes timing but should not affect update order; its retained data and
  scope nesting are bounded. Undrained results or open spans block the next collection session;
  snapshots count open spans as incomplete and shutdown is serialized with report collection.
- Physics sweep padding affects broad-phase candidates, not intended geometry; the offset-center
  regression found and fixed a case where sampled bounds were not conservative.

These targeted observations are not a proof of complete game, protocol or threading equivalence.
