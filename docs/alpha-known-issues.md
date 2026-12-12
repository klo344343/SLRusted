# Alpha 3 known issues

Applies to `0.1.0-alpha.3` / `alpha3-pre` (`7e1afb4`). Experimental, not for production. The following list is a set of known limitations, not an exhaustive compatibility audit.

| State | Issue | Next evidence |
|---|---|---|
| CLIENT_QA_REQUIRED | Final shotgun transition, single-shell reload, 14/16, interruption and empty reload. | Original-client retest; four cases failed on `a9f35cd` before the latest transition fix. |
| PARITY_MISMATCH | Experimental Weapon Locker, Jailbird and 3-X Particle Disruptor collision motion is approximate. | Existing 600-frame Oracle recording for the experimental locker plus prefab-specific captures; compare poses and interruption. |
| PARITY_MISMATCH | Other animated colliders may differ; LCZ curves are implemented but not a universal Unity Animator replacement. | Reproduce and compare the affected prefab. |
| INVESTIGATION | Rare ragdoll launch and general object dynamics. Stationary stale velocity fixed; tested cases passed. | Capture the actual event before attributing cause. |
| PARITY_MISMATCH | SCP-018 later bounces, contact normals and trajectory; first handoff improvements do not imply full flight parity. | Existing [Alpha 2 physics report](alpha2-physics.md), fresh differential capture if needed. |
| OPEN | Dynamic Chaos transport lethal trigger, animation hitboxes and remaining PhysX/Rapier differences. | Targeted moving-collider and pose checks. |
| IMPLEMENTED_CLIENT_QA_REQUIRED | SCP-1344 late join/detection, PitDeath, SCP-1507 relocation footsteps and SCP-939 ripple timing. | Fresh private roles/collider data and original clients. SCP-1507 step handling is present in `session/scp939.rs`, not missing wholesale. |
| PARTIAL | Untested SCP, weapon, effect, item, network and seasonal paths, including voice observers and Mimicry. | Subsystem-specific tests and client results. |
| PARTIAL | Standalone configuration defaults may differ from the official active template. | Compare specific keys, see [configuration](vanilla-configuration.md). |
| EXPERIMENTAL | Elevated TPS, optional worker/physics modes and SLForge managed Stage 1. | Separate mode/platform validation; dynamic native Rust module loading and LabAPI/EXILED/Harmony compatibility remain unsupported. |
| EXTERNAL | Official Central Server interoperability and verified/staff workflows. | Explicitly authorized Northwood test process. Offline package keeps listing and key refresh disabled. |
| PLATFORM_QA_REQUIRED | Linux native build exists; private preflight and client acceptance not run for this release. | Native Linux private checks on released SHA. |
| TOOLING | Alpha 3 package manifest/names differ from the current `tools/release/verify.py` expected schema. | Verify hashes directly for published artifacts; reconcile packaging scripts before claiming automated package verification. |

Do not publish protected game data or private captures to demonstrate a bug. See [current QA](../CLIENT_QA_REQUIRED.md), [status](../STATUS.md) and [validation record](alpha3-validation.md).
