# Alpha 5 Windows prerelease

This build targets the 15.0.0 public beta schema. Compatibility with the stable game release is unverified. DisplayKit and the SCP-953 Ready lifecycle are integrated. The grapple rig still diverges from native PhysX after release. Generate world/grapple-rig-v2.json with tools/asset-extract/grapple_rig.py in addition to the normal private extraction. Strict packaging and native pose acceptance remain open.

## What changed for 15.0

- Data regenerated from the 15.0 dedicated server (schema 15.0.0, Unity 6000.4.11f1);
  extractor fixes for `[SerializeReference]` typetrees (warhead scenarios, SCP-953
  role data), the SCP-953 disguise registry, Gate A chamber inner-door panels
  (AnimatorOverrideController resolution), and door-collider dedup against static
  scene duplicates. Regenerate `data/` locally before testing.
- SCP-953 server gameplay: spawn disguise and loadout, slash (hex bonus,
  essence), fox hunt, pounce (charge/motor/overlap), bewitch, grapple with
  kill/disguise decisions and simulator fate replication, essence economy, kill
  assist, polymorphic/quick disguises with stolen identity, disguise expiration,
  disguised damage scaling. Without valid disguise data the role is excluded from
  the round-start pool and RA refuses it.
- Surface: ArtPass is the normal 15.0 surface; blast gates and the chopper live in
  the Christmas variant, now reachable through `active_holiday`. SZ exterior doors
  and the Miniwave/Gate elevator rework (travel curves, waypoint bounds) ported.
- `RoleSpawnFlags` threaded through the general role-change path and RA: the raw
  flags byte (15.0 adds `ShowIntroScreen` = 4, `All` = -1) is stored per role and
  sent to the owner ahead of the public spawn data. `UseSpawnpoint` gates spawn
  position and yaw; pitch is preserved when it is off.
- DrivableChaosCar (role 31): server-side frame relay and position-override RPCs;
  RA assigns it only when its extracted data is present.
- Physics: bodies resting in an elevator waypoint are no longer manually slept
  (they sank through cabin floors after stops); motor sweeps treat a starting
  sphere overlap as a zero-distance hit with the surface normal (a passenger
  could previously walk through a closed door after being placed against it).
- Oracle: `tools/oracle-plugin` rebuilt against the 15.0 assemblies
  (Northwood.SCPSL / DigitalDust MEC / Northwood.Versioning); elevator and
  decontamination probes are excluded from 15.0 builds pending API rework.
  `hitbox_poses.json` regenerated from an isolated loopback 15.0 dedicated
  server (19 models, including SCP-953).

## Known limitations

- Client visuals unverified without an original 15.0 client: SCP-953 grapple
  camera return, intro-screen display, grapple drag rendering, ChaosCar driving
  visuals. See CLIENT_QA_REQUIRED.
- The independent 11-body rig preserves the terminal root across disconnects.
  Its simulated pose differs from PhysX. Some audio and subtitle RPCs are incomplete.
- Private terminal traces belong in `data/scp953_oracle` and are excluded from Git.
- ChaosCar spawns at the player's current position (the AnimPlayer spawnpoint is
  not extracted); its health uses the generic pool.
- SCP-018/pickup PhysX differential checks against a 15.0 Oracle were not rerun
  this phase; no new regression was confirmed there.
