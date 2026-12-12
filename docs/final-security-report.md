# Security review (14.2.9)

Status: **in progress; compatibility and production readiness are not established**.
The reference was the installed dedicated server's `Assembly-CSharp.dll`; no game-derived
source, keys, or payloads are included here. Local tests use generated keys. No registration,
heartbeat, listing, verification, staff operation, or Central Server request was made for
this review. Online mode does start a public-key refresh; the review did not start it.

| Area | Evidence and remaining work |
|---|---|
| S&C bypass flags | Existing signed preauth checks and decision tests are in `sl-auth/tests/preauth.rs`. The complete configuration and refusal-order matrix has not yet been independently rechecked. |
| Global bans | `CheckBans` in 14.2.9 was compared with `sl-auth::auth::check_bans`; local bypass requires verified state. Issuing global bans is not implemented. Full end-to-end coverage remains outstanding. |
| Global voice and intercom mutes | The 14.2.9 `CheckBans` branches use separate config switches and clear mute flags for a signed `BypassBans` claim. Existing policy tests cover independent switches. Client and reload acceptance remain outstanding. |
| BadgeToken | Existing verification and binding tests cover signature, usage, serial, user and nickname. Complete negative-scenario review remains outstanding. |
| GlobalPerms and staff | The 14.2.9 `ProcessAuthenticationResponse` permission branches were compared with `sl-auth::badge::global_perms`. Verified-only bits and access switches match those inspected. An official test environment is needed for actual staff claims. |
| Badge visibility and sync | `sl-game/tests/auth_flow.rs` contains local visibility and rejection tests. Badge fields now distinguish null, empty and `(none)` as in the inspected 14.2.9 condition. Actual client rendering, toggling, reconnect and the complete reload matrix remain unverified. |
| Signatures and token validity | `SignedToken::verify` checks signature, version, usage, expiry, issuance and test mode; authentication tests include negative cases. Exhaustive review of binding and boundary cases remains outstanding. |
| Preauth and refusal order | Existing tests exercise signed flags, rate limits, challenges and malformed inputs. Full 14.2.9 ordering and every combination remain to be independently verified. |
| ECDH, AES-GCM, replay | Existing channel and crypto tests exercise agreement, authenticated encryption and replay rejection. 14.2.9 `EncryptedChannelManager` resets its receive counter at `u32::MAX`, as this implementation does; after wrap an old authenticated message can be accepted again. A safe interoperable remedy needs Northwood's decision; parity here is not a claim of unlimited replay protection. Cryptographic failure coverage remains incomplete. |
| Remote Admin | Existing `execute_as` code intersects the caller's mask with any existing target mask. `sl-game/tests/ra_commands_more.rs::execute_as_uses_full_perm_for_console_and_sender_permissions_for_players` covers denial, bounded execution and restoration of the target's local permissions. `admin::roles::tests::temporary_command_mask_restricts_local_and_global_rights` verifies masking and restoration of combined local and global bits. End-to-end `execute as` with global claims and a complete command-by-command authorization review remain outstanding. |
| Configuration and caches | The token-key cache now limits reads to 64 KiB and rechecks the master signature. Tests cover missing, invalid, oversized, wrong-key and recovered cache. Discovery cache has separate tests. Full reload and freshness review remains outstanding. |
| Central Server responses | `Authenticator.AuthenticatorQuery.ProcessResponse` in 14.2.9 returns immediately on failure after recording a complete challenge pair. The isolated model now does the same; failure cannot yield verification, token storage, actions or revocations. Legacy parsing chooses the first matching action. The model does not itself execute actions, disconnect players, register or verify a server. |
| Other security differences | Full review remains outstanding. Debug output for the encrypted channel and authenticator response now redacts the fields changed in this review; this is not a claim that every type or log path is redacted. |

## Northwood agreement needed

1. Written authorization, scope, permitted endpoints and accounts for an isolated official test
   environment; expected network isolation, credentials, data handling and cleanup rules.
2. Official test signing keys and positive/negative vectors for preauth, authentication and
   badges, including expiry boundaries, user/session binding, flags and staff permission masks.
3. A documented method to test verified-state transitions, registration, heartbeat, token
   revocation and each server action without listing or affecting production servers or users.
4. Explicit authorization and test identities for staff, management, Ban Team, global-ban and
   `gban_ban_ip` scenarios; expected permission and audit boundaries.
5. Expected recovery and rotation semantics for key and node caches, response failures and
   revoked verification tokens, including behavior during network outages.
6. A decision on replay-counter exhaustion and any interoperable rekey/disconnect procedure,
   and approved client tests for badges, voice and intercom.
7. Agreement on whether contact-address, experimental/test modes, listing configuration and
   UPnP are required, and exact permitted tests for each.

## Validation and release artifact

`cargo test --locked -p sl-auth -p sl-crypto --jobs 2` passed 53 tests; the live Central
Server key test was ignored. The test target and build directory were local to this worktree.
`cargo fmt --all -- --check` and `git diff --check` passed.
During workspace `server_ops` tests the temporary server ran offline and the observed Query
client connected over IPv4 loopback, but the server also bound the Query listener to IPv6
`[::]`. Thus that test was not strictly loopback-isolated; the listener was stopped with the
temporary server. No Central Server request was made by the offline test.
The first workspace build failed because a badge field type changed while Cargo was compiling
against an older dependency. The next run reached the tests but `sl-bot` failed because its
expected `target/release/slrusted.exe` was absent. The successfully built executable was copied
there; the same test then passed with its explicitly offline loopback server. The repeated
`cargo test --locked --workspace --jobs 2` completed successfully (exit code 0; ignored tests
remain ignored). The additional global-permission mask test was changed after this run began
and passed separately with `cargo test --locked -p sl-game --lib
temporary_command_mask_restricts_local_and_global_rights --jobs 2`. The
strict `cargo clippy --locked --workspace --all-targets --jobs 2 -- -D warnings` passed again
after the last test addition.

`cargo build --locked --release -p slrusted --jobs 2` passed and was repeated against the
current source. The executable is `target/security-release/release/slrusted.exe`; its SHA-256
is `EC3B9DDAC55C980DB351DD8250DA8DC76E7070D029AA7B818B27A6B7D69981A7`.

Do not treat this file as a completed compliance matrix or an attestation. See
`docs/central-server-gaps.md` for earlier work and historical limitations.
