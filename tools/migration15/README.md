# Migration diff tooling (15.0 preparation)

Read-only comparison helpers for the 14.2.9 → 15.0 migration. They never
touch the game path and never commit anything derived from the game:
all outputs go to private paths (e.g. `AppData/development/migration15/`).

- `dll_inventory.py <managed-a> <managed-b>` — added/removed/changed DLLs
  (name, size, SHA-256 prefix) between two `SCPSL_Data/Managed` folders.
- `schema_diff.py <a.json> <b.json>` — diffs of two `tools/schema-extract`
  outputs: enum added/removed/renumbered members, Mirror message
  id/field changes, NetworkBehaviour changes, writer/reader table changes.

Baseline command (14.2.9, validated 2026-12-10):

```powershell
dotnet run -c Release --project tools/schema-extract -- `
  "D:\SCP Secret Laboratory Dedicated Server\SCPSL_Data\Managed" `
  "AppData/development/migration15/schema-14.2.9.json"
python3 -I tools/migration15/schema_diff.py `
  data/schema/schema.json AppData/development/migration15/schema-14.2.9.json
```

For 15.0, point both tools at the 15.0 server `Managed` folder and diff
against the 14.2.9 baseline. See `docs/15.0-migration-map.md`.
