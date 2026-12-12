# SLRusted: notes for coding agents

SLRusted is an experimental independent Rust dedicated server targeting SCP: Secret Laboratory
**14.2.9** (Unity 6000.0.43f1). Real game clients connect to it. Vanilla behavior is the goal,
not an assertion of complete parity. The current published Alpha 3 baseline is `alpha3-pre` /
`7e1afb4`. Read STATUS.md and CLIENT_QA_REQUIRED.md before treating a scenario as accepted.

Read [README.md](README.md) for what works and how to run it, and [PLAN.md](PLAN.md) for the
roadmap. The person who owns this project writes in Russian, so reply to them in Russian. Code,
comments, commit messages and README stay in English. PLAN.md is in Russian.

## Legal rules (never break these)

- **Never commit anything derived from the game.** This covers `data/` (schema, extracted
  assets, `items.json` and the rest), decompiled code, archives of those such as `data.zip`, and
  dumps from the oracle plugin. The EULA forbids redistribution. `data/` is git-ignored, so keep
  it that way and never `git add -f` into it.
- **Never commit the Central Server master key** or any cached key. Never paste them into code,
  tests or logs either.
- Do not copy decompiled C# into the repo. Read it, then write original Rust. Naming the C# type
  or method in a comment is fine and expected.

## Layout

| Path | What |
|---|---|
| `crates/litenet` | LiteNetLib transport, wire compatible with the game's |
| `crates/sl-crypto`, `crates/sl-auth` | Preauthentication, Central Server key, player auth, encrypted channel |
| `crates/mirror-proto` | Mirror serialization, batching, message ids, SyncVars |
| `crates/sl-net` | Mirror server over the LiteNetLib host, network objects (`World`) |
| `crates/sl-proto` | Loads `schema.json` and `identities.json` (prefab templates, enums) |
| `crates/sl-mapgen` | Facility generation, matches the official server on reference seeds |
| `crates/sl-physics` | Collision world (BVH, raycasts and casts by layer mask) |
| `crates/sl-world` | Item database |
| `crates/sl-config` | `slrusted.toml` |
| `crates/sl-game` | Gameplay: roles, inventory, firearms, damage, doors, elevators, pickups, SCPs. `session.rs` ties it together |
| `crates/slrusted` | The server binary: startup, main loop, message routing, console commands |
| `crates/sl-admin`, `sl-console` | Admin files, permissions, console and Query infrastructure |
| `crates/sl-plugin-api` | Trusted statically registered synchronous Rust event handlers |
| `crates/sl-voice` | Minimal stub; active voice routing is in `sl-game/src/voice.rs` |
| `crates/slforge-inprocess`, `slforge-modules`, `slforge/` | Experimental managed host and built-in modules; dynamic native loading pending |
| `crates/sl-worker-pool`, `sl-dependencies`, `sl-scheduler`, `sl-multirate` | Owner-scoped preparation, dependency graph, scheduling and clocks |
| `tools/schema-extract` | C#: game DLLs → `data/schema/schema.json` |
| `tools/asset-extract` | Python/UnityPy: game assets → `data/world/*.json` |
| `tools/oracle-plugin` | LabApi plugin for the official server: reference dumps for tests |

## Commands

```sh
cargo build --locked --release -p slrusted --jobs 2
cargo fmt --all
cargo clippy --locked --workspace --all-targets --jobs 2 -- -D warnings
cargo test --locked --workspace --jobs 2     # record fixture availability and skips

SL="D:/SteamLibrary/steamapps/common/SCP Secret Laboratory Dedicated Server"
dotnet run -c Release --project tools/schema-extract -- "$SL/SCPSL_Data/Managed" data/schema/schema.json
tools/asset-extract/.venv/Scripts/python -I tools/asset-extract/extract.py "$SL/SCPSL_Data" data/world [identities|colliders|items|server_roles]
```

To read the game's code, decompile it into a git-ignored folder (`*.decompiled/`) or a temp
directory, for example
`ilspycmd -p -o Assembly-CSharp.decompiled "$SL/SCPSL_Data/Managed/Assembly-CSharp.dll"`.

## Rules (each one comes from a real mistake)

### Get facts from the game, never from memory

- **Every gameplay value and rule must be checked against the decompiled code, the schema or the
  extracted assets.** Do not use guesses, wiki numbers or what "seems right". Past mistakes of
  this kind:
  - Ammo was looked up as `ItemCategory` 9. Ammo is 8 and 9 is armor.
  - SCP-500 (`ItemType` 17) was believed to be adrenaline (33).
  - The server chambered a round only for uncocked weapons. The animator actually chambers on
    `ChamberedAmmo == 0`.
- **Prefer extracted data to hardcoded values.** If a value lives in a prefab, a ScriptableObject
  or an animator, extend `tools/asset-extract` and read it from `data/world`. Hardcode a value
  only when it is a C# constant. Then name its source in a comment, for example
  `// Painkillers: TotalRegenerationTime = 15`.
- **Some behaviour is driven by animations.** Reloads, chambering and draw cocking come from
  animation events and AnimatorController transitions. Check the controller's transitions and
  conditions before deciding when something happens.
- Enum values must come from `schema.json` (`enums`). Do not count enum members by hand.

### No magic numbers

- **Never write raw numbers for `RoleTypeId`, `ItemType`, `ItemCategory`, `Team`, layers,
  message headers, sync ids or other enum values.** Use named constants:
  - roles: `roles::role::*`, and helpers such as `is_human`, `is_ntf`, `is_chaos`, `is_scp`,
    `uses_unit_names`;
  - items: `inventory::item::*`;
  - categories: `inventory::category::*`;
  - teams: `roles::team::*`.
- If a constant is missing, add it next to its siblings and name it after the game's enum
  member. Never write `matches!(role, 4 | 8 | 11..=13)`, `if item_type == 35` or
  `if category == 9`.
- For sets with a meaning, such as "lights", "humans" or "medical items with effects", write one
  helper function or table and call it everywhere. Do not repeat the same list in several places.

### Code quality

- **No duplicated logic.** Before writing a function, look for an existing one. For example,
  dropping an item must go through one path, not two copies in `Session` and `Searches`.
- Match the surrounding code:
  - doc comments name the C# counterpart (`/// \`Inventory.ServerDropItem\`: ...`);
  - the comment density and naming follow the file;
  - `#[allow(clippy::too_many_arguments)]` is accepted for the existing
    world/server/players parameter style.
- **`cargo fmt` and a clean `cargo clippy --locked --workspace --all-targets --jobs 2 -- -D warnings` are required.** Do not leave
  warnings for someone else.
- Validate everything a client sends (lengths, ranges, finite floats, ownership of the serial or
  net id). A malformed message disconnects the sender: the handler returns `false`.
- Use no `unwrap()` on client input or on map lookups that can miss.

### Tests

- Every behaviour change gets a test. Put unit tests in the module. Put tests that need the
  extracted data in `crates/*/tests/`.
- Tests that need `data/` must **skip, not fail,** when the files are missing (see the existing
  `if !path.exists() { return; }` pattern). A test whose data is outdated may fail with a clear
  "regenerate items.json" style message.
- **If you change an extractor, regenerate the data and run the tests on it.** Say in your PR or
  report that `data/world` must be regenerated, and which file.
- Write a test that would have failed before the fix.

### Scope and honesty

- If something is not ported, say so plainly. List it in README's "Not yet" or in PLAN.md. Do
  not leave a feature half-working without saying so, as happened when adrenaline was silently
  unusable.
- Update README.md (what works, console commands) and PLAN.md (phase status) in the same change.
- Keep changes focused. A PR that mixes unrelated features is hard to review. Split it.

### Environment and process

- **Never launch the game client.** The owner tests with the client.
- Ask before killing processes, even the server.
- Windows with Git Bash and PowerShell. Files use CRLF/LF as git configures them. Run Python with
  `-I`.
- Commit messages: a short imperative subject, then a body explaining why. Push only when the
  owner asks for it or the workflow says so.

## Alpha 3 development boundaries

- Preserve the owner-thread architecture and accepted movement. Do not restart the project, begin a broad audit/refactor or reopen accepted cases without a regression.
- Use the existing Cargo target and `--jobs 2`; check free space on D:. Do not create duplicate large targets.
- Record the actual source SHA, build identity and exact client scenarios. Missing private fixtures are not PASS; use strict fixture guards where supported.
- Current primary references: installed 14.2.9 Dedicated Server `SCPSL_Data/Managed`; 14.2.8 and 14.1.3 decompilations are secondary/historical only. Never distribute them.
- `main`, existing tags, release assets and the owner's RAR stay untouched without explicit authorization. Never enable production listing/authentication tests without approved scope.
- Update active docs, keep dated reports as historical evidence. See [code map](docs/alpha3-code-map.md) and [release process](docs/release-process.md).
