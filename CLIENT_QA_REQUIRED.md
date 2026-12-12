# Original-client QA

Use the client version named in each section and an isolated local server. Record SHA, OS, game version, seed, TPS, exact steps, and PASS / FAIL / NOT TESTED. The historical Alpha 3 sections below apply to 14.2.9 at `7e1afb4`; previously accepted scenarios are listed in [Alpha 3 validation](docs/alpha3-validation.md).

## Alpha 5 (15.0) — CLIENT_QA_REQUIRED

Target: original 15.0 client on **2026-12-13**, against the exact Windows candidate SHA in [the server handoff](docs/alpha5-phase2-server-handoff.md). The following are **NOT TESTED**. Server-side tests do not establish camera, intro or rendering parity, and a client session does not close missing server fixtures:

- [ ] SCP-953 grapple camera: transition into the grapple camera, decision camera, and the return animation on normal completion; interruptions by attacker/victim death, role change and disconnect.
- [ ] Role intro/start screen with `ShowIntroScreen` set (default spawns) and cleared (RA `forcerole` flags byte without bit 4); confirm position/inventory independence on the client.
- [ ] SCP-953 grapple drag rendering (victim ragdoll carried by the client-side simulator), disguise transitions, bewitch jumpscare, fox-hunt camera offset, chase-theme/shake audio.
- [ ] DrivableChaosCar driving: first-person/third-person models, steering/braking visuals, position overrides after teleport-style events.
- [ ] Surface/Elevator visuals on ArtPass (and the Christmas variant): SZ doors, Gate A cabin inner doors, blast gates and chopper flyby.
- [ ] Join from a second stock client while a grapple or car is active, then from a fresh client after the grapple was abandoned and its owner left. Record the sequence and the terminal body pose separately. Existing-recipient traffic is not proof of late-join rendering.

Do not mark any of these PASS from server tests alone.

## Immediate: shotgun on the released build

At 120 TPS, seed 409001262, using fresh Alpha 3 item data:

- [ ] With exactly one shell missing: verify the appropriate insertion animation, actual shell count and transition to ready/pump when required.
- [ ] 14/16: verify the two-shell load and correct exit timing.
- [ ] Reload from empty; fire after the full cycle completes.
- [ ] Interrupt empty reload after insertion; verify chamber/pump, then fire.
- [ ] Interrupt partial reload; verify actual ammunition and ability to fire.
- [ ] Hold LMB while reloading/interruption; verify the client and server agree on readiness.
- [ ] Record visual timing, input and any mismatch between tube/chamber/UI separately from inability to shoot.

Do not infer that the latest extracted `normalizedTime` transition is accepted from a server regression alone. Logicer and the tested automatic weapons passed earlier and need retesting only when affected.

## When working on facility animation and physics

- [ ] Experimental Weapon Locker: compare collision poses to existing Oracle recording, open/close/reverse, walk and drop items near moving panels.
- [ ] Jailbird and 3-X Particle Disruptor containers: compare each prefab's own animation and collision trajectory; verify interactions separately.
- [ ] Ragdoll: capture a rare launch if reproduced, with role, damage source, movement immediately before death and client observations. No artificial velocity clamp.
- [ ] SCP-018: record initial and subsequent bounces separately; late trajectory discrepancy is already known.
- [ ] Chaos transport lethal trigger: check dynamic alignment and the relevant seasonal variant when implemented.

## Wider QA (next stabilization milestone)

- [ ] Multiple clients: join, reconnect, late join, observers, scene restart and replication.
- [ ] SCP-127 other voice triggers, owner/observer sound, late join and lifecycle cleanup.
- [ ] SCP-1344 visor detection/late join; PitDeath and elevator sound; SCP-1507 relocation steps and SCP-939 ripples.
- [ ] Remaining SCP roles, effects, inventory, weapons, CASSIE, Remote Admin, voice and facility interactions per their individual reports.
- [ ] Native Linux private fixture preflight and original-client validation; repeat affected Windows checks on the same SHA.
- [ ] Configuration startup/reload, disabled CLR without .NET, trusted managed plugin fixtures where enabled, graceful shutdown.

The [historical detailed checklist](docs/history/pre-documentation-CLIENT_QA_REQUIRED.md) retains individual role and voice cases. The earlier [Alpha 2 checklist](docs/alpha2-owner-acceptance.md) and [round validation](docs/round-validation.md) are reference material, not proof of completion. Avoid reopening accepted movement without a reproducible regression.
