# SLRusted Alpha 3

Version `0.1.0-alpha.3` · tag `alpha3-pre` · commit `7e1afb464649c222f914185b19240b11d277fd4d` · 2026-12-05.

Experimental independent server for SCP: Secret Laboratory 14.2.9. Not intended for production, not officially supported by Northwood Studios, and not a claim of full vanilla parity.

## Changes since Alpha 2

- Player movement skin width and collision handling; LCZ door curves from local Unity measurements.
- SCP-127 locker greeting/registration order, first draw, regenerated ammunition and chambering.
- Logicer empty reload charging and open-bolt magazine replication; shotgun Animator state speeds, reload/pump/interruption and full-load exit transition.
- Stationary ragdoll velocity correction, inventory updates and CASSIE improvements.

## Validation and limitations

Owner accepted movement at 120 TPS on `e7695f1`; SCP-127, earlier shotgun loading/pump and tested ragdolls on `27d49d8`; Logicer and tested automatic weapons on `a9f35cd`. The final shotgun transition remains pending client acceptance. Eight targeted shotgun regressions, affected-package Clippy and strict Windows fixture preflight are reported as passed for the release. Native Linux build exists; private preflight and original-client acceptance were not run for it. No full workspace or universal parity claim for the final revision.

The Experimental Weapon Locker, Jailbird and 3-X Particle Disruptor collision motion remains approximate; object physics, rare ragdoll launches, late SCP-018 contacts, dynamic Chaos transport, animation hitboxes and untested interactions remain open. Native out-of-tree Rust SLForge module loading is pending. No production Central Server support is claimed.

Windows and Linux x86_64 packages contain no game data; generate it locally. See [installation](alpha-install.md), [known issues](alpha-known-issues.md) and [validation record](alpha3-validation.md) for exact evidence and hashes. The release tag and published assets are unchanged by this later documentation update.
