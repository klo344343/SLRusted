# Alpha 2 physics investigation

Base: `ba4ef08`, dedicated server 14.2.9, Unity 6000.0.43f1. The existing
Rapier and BVH worlds remain in use. The original game client was not launched.

## SCP-018 activation

The LabAPI Oracle was rebuilt against the local dedicated-server assemblies and
run on the existing isolated, loopback-only server. It recorded the collision
callback, including its impulse, separation, normal and body state. The dump
and extracted game data remain private and are not part of this repository.

For the recorded wall impact, Rust and the dedicated server agree on position
and velocity immediately before the collision. Their outgoing linear velocities
agree within 0.000004 m/s. Before this change, the raw handoff position differed
by about 8.7 mm along the contact normal. The contact separation exceeds the
speculative CCD threshold, so the PhysX 4.1 PGS contact preparation applies a
position bias of 0.8 times separation, rather than the full separation. The
velocity solve retains the restitution response. This is the solver coefficient
from [PhysX contact preparation](https://github.com/NVIDIAGameWorks/PhysX/blob/4.1/physx/source/lowleveldynamics/src/DyContactPrep.cpp)
and [constraint construction](https://github.com/NVIDIAGameWorks/PhysX/blob/4.1/physx/source/lowleveldynamics/src/DyContactPrepShared.h),
not a trajectory-specific adjustment. After the change, the recorded raw handoff
position agrees to the precision printed by the trace. The synthetic regression
checks both the biased and unbiased branches and failed before the correction.

The three earlier recordings and the new capture all reproduce the quantized
handoff position exactly. In the new capture, the first two predicted contacts
also agree in position, time and vertical speed to the printed precision. At the
contact about 1.467 s after launch, the outgoing vertical speeds differ by about
0.0035 m/s and the native trace has about 0.0010 m/s of lateral speed while Rust
has none. A separate native sphere cast using the Rust trace's origin, direction
and radius hit the named tunnel collider at a distance differing by under 0.2 µm.
Its normal had lateral components approximately -0.000041 and -0.000163; Rust
reported a flat normal. This measurement is consistent with the normal estimated
from the original recording's incoming and outgoing velocities. Both native runs
used the same map seed, but their dummy spawns and breakable-door states differed.

[PhysX computes sphere-triangle impact normals](https://github.com/NVIDIAGameWorks/PhysX/blob/4.1/physx/source/geomutils/src/sweep/GuSweepTriangleUtils.cpp)
from the sphere center and closest triangle point. An experimental world-space implementation still
returned the flat Rust normal for this cast, so it was discarded. Coordinate
transforms, triangle selection and floating-point operation order need further
investigation before a general fix. Later contacts and random recovery also remain
open; the diagnostic cast is not an interception of the original prediction call.

One replay of each old capture gave these maximum position differences over six
seconds. These are trajectory diagnostics, not acceptance thresholds; later
contacts can invoke a random recovery direction.

| Capture | Before, m | After, m |
| --- | ---: | ---: |
| A | 11.0875 | 11.0654 |
| B | 0.3079 | 0.3281 |
| C | 7.4471 | 12.2555 |

The new capture had a 7.9545 m maximum in one replay after the correction.
Full trajectory parity, cast normals and frame-publication timing remain open.

## Other physics checks

`FpcMotor.UpdateGrounded` moves with `StickToGroundForce` before clearing the
vertical velocity when the controller loses its support. Rust previously began
the gravity step immediately, except after a recent noclip rebase. The same
grounded-to-floating transition now applies regardless of the previous movement
mode. A regression checks both the unsupported grounded frame and the following
gravity frame. Native controller contact timing at ledge edges remains subject
to the existing movement approximation.

Existing motor tests cover steps, slopes, jumping, collision and correction.
Existing hitbox and waypoint tests cover supported recorded poses, history and
coordinate transforms. Pickup, HE, Flashbang, door and elevator tests exercise
their existing Rust paths. These checks do not establish native parity for all
animations, moving supports, lag conditions, friction or late projectile contacts.
See [the earlier physics report](final-physics-report.md) for the recorded
coverage and remaining client checks.
