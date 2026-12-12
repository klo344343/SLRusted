//! SCP-953 grapple simulation and waypoint snapshots.
use serde::Deserialize;
use sl_net::ConnectionId;
pub use sl_physics::dynamics::grapple::BodyState;
use sl_physics::dynamics::{
    Dynamics,
    grapple::{Articulation, Rig},
};

use crate::geometry::{Vec3, add, conjugate, length, multiply, normalize_quaternion, scale, sub};

/// Prefab-driven `Scp953GrapplePhysicsDragger.PhysicsParams`.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DraggerSettings {
    pub stiffness: f32,
    pub damping: f32,
    pub max_acceleration: f32,
    pub softening_distance: f32,
    pub softening_exponent: f32,
}

/// One measured or simulated frame of the root and its animated attachment.
#[derive(Clone, Copy, Debug)]
pub struct DraggerInput {
    pub attachment_position: Vec3,
    pub previous_attachment_position: Option<Vec3>,
    pub attachment_rotation: [f32; 4],
    pub root_position: Vec3,
    pub root_rotation: [f32; 4],
    pub root_velocity: Vec3,
    pub root_angular_velocity: Vec3,
    pub total_mass: f32,
    pub fixed_delta: f32,
}

/// The native dragger either applies a force or moves an excessively distant root.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Translation {
    Force(Vec3),
    Snap { position: Vec3, velocity: Vec3 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DraggerOutput {
    pub translation: Translation,
    /// `ForceMode.Acceleration`, not torque in mass-dependent force units.
    pub angular_acceleration: Vec3,
}

fn clamp_magnitude(value: Vec3, limit: f32) -> Vec3 {
    let magnitude = length(value);
    if magnitude > limit && magnitude > 0.0 {
        scale(value, limit / magnitude)
    } else {
        value
    }
}

/// Compute the next dragger inputs; returns `None` for invalid physics data.
pub fn dragger_step(settings: DraggerSettings, input: DraggerInput) -> Option<DraggerOutput> {
    if ![
        settings.stiffness,
        settings.damping,
        settings.max_acceleration,
        settings.softening_distance,
        settings.softening_exponent,
        input.total_mass,
        input.fixed_delta,
    ]
    .into_iter()
    .all(f32::is_finite)
        || input.fixed_delta <= 0.0
        || input.total_mass <= 0.0
        || settings.softening_distance <= 0.0
        || settings.softening_exponent < 0.0
        || settings.max_acceleration < 0.0
        || !input
            .attachment_position
            .into_iter()
            .chain(input.root_position)
            .chain(input.root_velocity)
            .chain(input.root_angular_velocity)
            .chain(input.attachment_rotation)
            .chain(input.root_rotation)
            .chain(
                input
                    .previous_attachment_position
                    .unwrap_or(input.attachment_position),
            )
            .all(f32::is_finite)
    {
        return None;
    }

    let previous = input
        .previous_attachment_position
        .unwrap_or(input.attachment_position);
    let attachment_velocity = scale(
        sub(input.attachment_position, previous),
        1.0 / input.fixed_delta,
    );
    let velocity_error = sub(attachment_velocity, input.root_velocity);
    // `Scp953GrapplePhysicsDragger.SnapDistanceSqr`.
    const SNAP_DISTANCE_SQUARED: f32 = 100.0;
    let translation =
        if crate::geometry::dot(velocity_error, velocity_error) > SNAP_DISTANCE_SQUARED {
            Translation::Snap {
                position: input.attachment_position,
                velocity: attachment_velocity,
            }
        } else {
            let soft = (length(velocity_error) / settings.softening_distance).clamp(0.0, 1.0);
            let stiffness = settings.stiffness * soft.powf(settings.softening_exponent);
            let dt = input.fixed_delta;
            let denominator = 1.0 + settings.damping * dt + stiffness * dt * dt;
            let positional = scale(
                sub(input.attachment_position, input.root_position),
                stiffness / denominator,
            );
            let damping = scale(
                velocity_error,
                (settings.damping + stiffness * dt) / denominator,
            );
            Translation::Force(scale(
                clamp_magnitude(add(positional, damping), settings.max_acceleration),
                input.total_mass,
            ))
        };

    let q = normalize_quaternion(multiply(
        input.attachment_rotation,
        conjugate(input.root_rotation),
    ));
    let half_angle = q[3].clamp(-1.0, 1.0).acos();
    let sine = half_angle.sin();
    let mut angle = half_angle * 2.0;
    if angle > std::f32::consts::PI {
        angle -= std::f32::consts::TAU;
    }
    let axis = if sine != 0.0 {
        [q[0] / sine, q[1] / sine, q[2] / sine]
    } else {
        [1.0, 0.0, 0.0]
    };
    let angular_acceleration = clamp_magnitude(
        sub(
            scale(axis, angle * settings.stiffness),
            scale(input.root_angular_velocity, settings.damping),
        ),
        settings.max_acceleration,
    );
    let translation_finite = match translation {
        Translation::Force(force) => force.into_iter().all(f32::is_finite),
        Translation::Snap { position, velocity } => {
            position.into_iter().chain(velocity).all(f32::is_finite)
        }
    };
    if !translation_finite || !angular_acceleration.into_iter().all(f32::is_finite) {
        return None;
    }
    Some(DraggerOutput {
        translation,
        angular_acceleration,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (DraggerSettings, DraggerInput) {
        (
            DraggerSettings {
                stiffness: 4.0,
                damping: 2.0,
                max_acceleration: 10.0,
                softening_distance: 2.0,
                softening_exponent: 1.0,
            },
            DraggerInput {
                attachment_position: [1.0, 0.0, 0.0],
                previous_attachment_position: None,
                attachment_rotation: [0.0, 0.0, 0.0, 1.0],
                root_position: [1.0, 0.0, 0.0],
                root_rotation: [0.0, 0.0, 0.0, 1.0],
                root_velocity: [0.0; 3],
                root_angular_velocity: [0.0; 3],
                total_mass: 1.0,
                fixed_delta: 0.02,
            },
        )
    }

    #[test]
    fn still_attachment_and_root_apply_no_force() {
        let (settings, input) = fixture();
        let out = dragger_step(settings, input).expect("valid physics");
        assert_eq!(out.translation, Translation::Force([0.0; 3]));
        assert_eq!(out.angular_acceleration, [0.0; 3]);
    }

    #[test]
    fn fast_attachment_snaps_instead_of_applying_spring_force() {
        let (settings, mut input) = fixture();
        input.previous_attachment_position = Some([0.0; 3]);
        let out = dragger_step(settings, input).expect("valid physics");
        assert_eq!(
            out.translation,
            Translation::Snap {
                position: [1.0, 0.0, 0.0],
                velocity: [50.0, 0.0, 0.0]
            }
        );
    }

    #[test]
    fn invalid_timestep_is_rejected() {
        let (settings, mut input) = fixture();
        input.fixed_delta = 0.0;
        assert!(dragger_step(settings, input).is_none());
    }
}

/// Extracted by tools/asset-extract/grapple_rig.py.
#[derive(Deserialize)]
pub struct GrapplePrefab {
    #[serde(flatten)]
    rig: Rig,
    dragger: DraggerSettings,
    pause_drag: u8,
}

struct Live {
    articulation: Articulation,
    previous: Option<Vec3>,
    remainder: f64,
}

/// Physics lifetime is independent of the attacker's role and connection.
/// The prefab's RootRigidbody is first in the solver's body array.
#[derive(Default)]
pub struct Simulator {
    live: Option<Live>,
    pub(crate) owner: Option<ConnectionId>,
    pub(crate) terminal_fate: Option<u8>,
    frame: Option<Box<[BodyState; 11]>>,
    frozen: Option<(Vec3, [f32; 4])>,
    fixed_time: Option<f64>,
}

impl Simulator {
    pub fn spawn(
        prefab: &GrapplePrefab,
        map: &sl_physics::PhysicsWorld,
        owner: ConnectionId,
        victim_position: Vec3,
        body_rotation: [f32; 4],
        now: f64,
    ) -> Option<Self> {
        let articulation = prefab.rig.spawn(map, victim_position, body_rotation)?;
        let mut sim = Self::default();
        if !sim.advance(now, articulation.states()) {
            return None;
        }
        sim.owner = Some(owner);
        sim.live = Some(Live {
            articulation,
            previous: None,
            remainder: 0.,
        });
        Some(sim)
    }

    /// Read-only body state, in AllRigidbodies order.
    pub fn bodies(&self) -> Option<&[BodyState; 11]> {
        self.frame.as_deref()
    }

    pub fn attachment(&self, position: Vec3, rotation: [f32; 4]) -> Option<(Vec3, [f32; 4])> {
        Some(
            self.live
                .as_ref()?
                .articulation
                .attachment(position, rotation),
        )
    }

    pub fn abandon(&mut self) {
        if self.terminal_fate.is_none() {
            self.finish_drag(super::fate::ABANDONED);
        }
    }

    pub(crate) fn finish_drag(&mut self, fate: u8) {
        self.terminal_fate = Some(fate);
        self.owner = None;
        // Scp953GrappleReceiverDeathAnimation destroys physics immediately on disguise.
        // On a headless server the default Abandoned freeze time is int.MaxValue.
        if fate == super::fate::DISGUISED {
            self.freeze();
            return;
        }
        if fate == super::fate::ABANDONED
            && let Some(live) = &mut self.live
        {
            live.articulation.abandoned();
        }
    }

    pub fn simulate(
        &mut self,
        prefab: &GrapplePrefab,
        map: &Dynamics,
        actor: Option<(Vec3, [f32; 4])>,
        elapsed: f64,
    ) {
        let Some(mut live) = self.live.take() else {
            return;
        };
        let dt = map.fixed_step();
        live.remainder += elapsed
            .max(0.)
            .min(dt * f64::from(sl_physics::dynamics::MAX_STEPS_PER_UPDATE));
        while live.remainder + dt * 1e-6 >= dt {
            live.remainder = (live.remainder - dt).max(0.);
            let rig = &mut live.articulation;
            if let Some((pos, rot)) = actor
                && prefab.pause_drag == 0
            {
                let (point, rotation) = rig.attachment(pos, rot);
                let root = rig.states()[0];
                let Some(step) = dragger_step(
                    prefab.dragger,
                    DraggerInput {
                        attachment_position: point,
                        previous_attachment_position: live.previous,
                        attachment_rotation: rotation,
                        root_position: root.position,
                        root_rotation: root.rotation,
                        root_velocity: root.velocity,
                        root_angular_velocity: root.angular_velocity,
                        total_mass: rig.mass,
                        fixed_delta: dt as f32,
                    },
                ) else {
                    self.frame = None;
                    return;
                };
                live.previous = Some(point);
                let force = match step.translation {
                    Translation::Force(f) => f,
                    Translation::Snap { position, velocity } => {
                        rig.snap(position, velocity);
                        [0.; 3]
                    }
                };
                rig.apply(force, step.angular_acceleration);
            }
            rig.step(map);
            if !self.advance(self.fixed_time.unwrap_or_default() + dt, rig.states()) {
                self.frame = None;
                return;
            }
        }
        self.live = Some(live);
    }

    /// Accept only complete, strictly ordered solver frames. No network input.
    pub fn advance(&mut self, time: f64, bodies: [BodyState; 11]) -> bool {
        if self.frozen.is_some()
            || !time.is_finite()
            || self.fixed_time.is_some_and(|last| time <= last)
            || bodies.iter().any(|b| {
                let norm = b.rotation.iter().map(|x| x * x).sum::<f32>();
                !norm.is_finite()
                    || norm <= f32::EPSILON
                    || b.position
                        .iter()
                        .chain(&b.velocity)
                        .chain(&b.angular_velocity)
                        .any(|x| !x.is_finite())
            })
        {
            return false;
        }
        if let Some(frame) = &mut self.frame {
            **frame = bodies;
        } else {
            self.frame = Some(Box::new(bodies));
        }
        self.fixed_time = Some(time);
        true
    }

    pub fn root(&self) -> Option<(Vec3, [f32; 4])> {
        self.frozen
            .or_else(|| self.frame.as_ref().map(|f| (f[0].position, f[0].rotation)))
    }

    /// `DestroyPhysics` releases bodies but retains the last world transform.
    pub fn freeze(&mut self) -> bool {
        if self.terminal_fate.is_none() || self.frame.is_none() {
            return false;
        }
        self.frozen = self.root();
        self.live = None;
        self.frame = None;
        true
    }

    pub(crate) fn write_terminal(
        &self,
        serial: u16,
        waypoints: &crate::waypoints::Waypoints,
        w: &mut mirror_proto::NetworkWriter,
    ) -> bool {
        let (Some(fate), Some((position, rotation))) = (self.terminal_fate, self.root()) else {
            return false;
        };
        let relative = waypoints.relative(position);
        w.write_u16(serial).write_u8(fate).write_u16(serial);
        relative.write(w);
        crate::geometry::write_low_precision_quaternion(
            w,
            waypoints.relative_rotation(relative.waypoint, rotation),
        );
        true
    }
}

#[cfg(test)]
mod simulator_tests {
    use super::*;
    #[test]
    fn terminal_retains_solver_root_and_rejects_stale_frames() {
        let mut sim = Simulator {
            terminal_fate: Some(crate::scp953::fate::ABANDONED),
            ..Default::default()
        };
        let wp = crate::waypoints::Waypoints::from_net_ids(vec![(19, [1., 2., 3.])]);
        let mut w = mirror_proto::NetworkWriter::new();
        assert!(!sim.write_terminal(42, &wp, &mut w));
        assert!(w.as_bytes().is_empty());
        let mut bodies = [BodyState {
            position: [1., 2., 3.],
            rotation: [0., 0., 0., 1.],
            velocity: [0.; 3],
            angular_velocity: [0.; 3],
        }; 11];
        assert!(sim.advance(1., bodies));
        bodies[0].position[0] += 1.;
        assert!(!sim.advance(1., bodies));
        assert!(sim.advance(2., bodies));
        assert!(sim.freeze());
        assert!(!sim.advance(3., bodies));
        assert_eq!(sim.root(), Some((bodies[0].position, bodies[0].rotation)));
        assert!(sim.write_terminal(42, &wp, &mut w));
        let mut r = mirror_proto::NetworkReader::new(w.as_bytes());
        assert_eq!(r.read_u16().unwrap(), 42);
        assert_eq!(r.read_u8().unwrap(), crate::scp953::fate::ABANDONED);
        assert_eq!(r.read_u16().unwrap(), 42);
        let pos = crate::waypoints::RelativePosition::read(&mut r).unwrap();
        assert_eq!(wp.world(&pos), bodies[0].position);
        crate::geometry::read_low_precision_quaternion(&mut r).unwrap();
        assert_eq!(r.remaining(), 0);
    }
}
