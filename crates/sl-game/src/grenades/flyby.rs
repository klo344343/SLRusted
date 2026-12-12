//! `FlybyDetectorProjectile`: the seasonal throwables whose server hook runs on the first
//! player hitbox a capsule swept along the flight touches every frame.
//!
//! `SingleTrajectoryProjectile` / `TrajectoryPhysics` precompute the whole flight at the throw:
//! ten sphere casts per second of flight against the static world find the landing point, and
//! the pickup then lerps between the two positions along a parabola. `FlybyDetectorProjectile`
//! sweeps `OverlapCapsule(previous position, position, ProjectileRadius)` on the `Hitbox` layer
//! every frame while the destination is not reached; a `_stopProjectileOnImpact` RPC only stops
//! the clients, so the server keeps flying until the destination. `SnowballProjectile` damages
//! and snows, `Scp2536Projectile` teleports the hit human to the nearest SCP, and the plain
//! `FlybyDetectorProjectile` (coal) does nothing beyond consuming the hit.

use std::collections::HashSet;

use mirror_proto::NetworkWriter;
use sl_net::ConnectionId;
use sl_physics::PhysicsWorld;

use crate::geometry::{Vec3, add, length, scale};
use crate::waypoints::Waypoints;

use super::RawProjectile;

/// `SnowballProjectile.BaseDamage`.
pub(crate) const SNOWBALL_DAMAGE: f32 = 15.0;
/// `SnowballProjectile.SnowedDuration`.
pub(crate) const SNOWED_DURATION: f32 = 5.0;
/// `SnowballItem.CookingTime`.
pub(crate) const COOKING_TIME: f64 = 4.0;

/// `Physics.gravity / 2f` (`TrajectoryPhysics.HalfGravity`).
const HALF_GRAVITY: Vec3 = [0.0, -4.905, 0.0];
/// `Physics.gravity.y`.
const GRAVITY_Y: f32 = -9.81;
/// `TrajectoryPhysics` casts one sphere per tenth of a second of flight.
const FLIGHT_STEP: f64 = 0.1;
/// A zero velocity or an unexpected collider would loop forever in the original; the server
/// caps the precomputation so a throw can never stall the round.
const MAX_FLIGHT_STEPS: usize = 600;

/// Which `ServerProcessHit` the projectile runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// `SnowballProjectile`: `Snowed` and a `SnowballDamageHandler` (headshot and cooked double).
    Snowball,
    /// `FlybyDetectorProjectile` without an override (coal): consumes the hit, nothing else.
    Coal,
    /// `Scp2536Projectile`: moves a hit human to the nearest SCP.
    SpecialCoal,
}

/// `FlybyDetectorProjectile.FriendlyFireInteraction`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FriendlyFire {
    /// `HitboxIdentity.IsDamageable(RoleTypeId, RoleTypeId)`: enemies, or everybody with
    /// friendly fire on.
    Config,
    /// `CollideWithEveryone`.
    Everyone,
    /// `CollideWithOnlyEnemies`.
    OnlyEnemies,
}

#[derive(Clone, Debug)]
pub(crate) struct Config {
    /// `<ProjectileRadius>`: the capsule radius of the sweep and of the landing sphere casts.
    pub(crate) radius: f32,
    /// `SingleTrajectoryProjectile._collisionMask`.
    pub(crate) collision_mask: Option<u32>,
    /// `_destroyTime`: the pickup is removed this long after the destination is reached.
    pub(crate) destroy_time: f64,
    /// `_selfDamageDelay`: the thrower cannot be hit for this many seconds of flight.
    pub(crate) self_damage_delay: f32,
    pub(crate) friendly_fire: FriendlyFire,
    pub(crate) kind: Kind,
}

impl Config {
    /// Resolve the `SingleTrajectoryProjectile` fields of the extracted projectile component.
    pub(crate) fn resolve(raw: &RawProjectile, kind: Kind) -> Option<Self> {
        let number = |name: &str| {
            let value = raw.fields.get(name)?;
            let value = value
                .as_f64()
                .or_else(|| value.as_u64().map(|v| v as f64))
                .or_else(|| value.as_bool().map(f64::from))?;
            value.is_finite().then_some(value)
        };
        let friendly_fire = match number("_friendlyFireInteraction")? as i64 {
            1 => FriendlyFire::Everyone,
            2 => FriendlyFire::OnlyEnemies,
            _ => FriendlyFire::Config,
        };
        Some(Self {
            radius: number("<ProjectileRadius>k__BackingField")? as f32,
            collision_mask: raw.fields["_collisionMask"]
                .as_i64()
                .map(|mask| mask as u32),
            destroy_time: number("_destroyTime")?,
            self_damage_delay: number("_selfDamageDelay")? as f32,
            friendly_fire,
            kind,
        })
    }
}

/// `TrajectoryPhysics.ServerSetup`: the landing point, the flight duration and the vertical
/// velocity the parabola starts from, using the projectile's authored detection mask.
pub(crate) fn flight(
    physics: &PhysicsWorld,
    mask: u32,
    start: Vec3,
    velocity: Vec3,
    radius: f32,
    waypoints: &Waypoints,
) -> (Vec3, f64, f32) {
    let vertical_velocity = velocity[1];
    let mut position = start;
    let mut velocity = velocity;
    let mut elapsed = 0.0f64;
    for _ in 0..MAX_FLIGHT_STEPS {
        velocity = add(velocity, scale(HALF_GRAVITY, FLIGHT_STEP as f32));
        let speed = length(velocity);
        let direction = if speed > 1e-5 {
            scale(velocity, 1.0 / speed)
        } else {
            [0.0; 3]
        };
        let hit = physics.sphere_cast(position, radius, direction, speed * 0.1, mask);
        velocity = add(velocity, scale(HALF_GRAVITY, FLIGHT_STEP as f32));
        let blocked = match hit {
            Some(hit) => {
                position = add(hit.point, scale(hit.normal, radius));
                true
            }
            None => {
                position = add(position, scale(direction, speed * 0.1));
                false
            }
        };
        elapsed += FLIGHT_STEP;
        if blocked
            || waypoints.relative(position).out_of_range
            || physics.check_sphere(position, radius + 0.04, mask)
        {
            break;
        }
    }
    (position, elapsed, vertical_velocity)
}

/// `TrajectoryPhysics.UpdateTrajectory`: the interpolated position at `elapsed` seconds into a
/// flight that lasts `duration`.
pub(crate) fn position_at(
    start: Vec3,
    end: Vec3,
    vertical_velocity: f32,
    elapsed: f64,
    duration: f64,
) -> Vec3 {
    if duration <= 0.0 {
        return end;
    }
    let t = elapsed.clamp(0.0, duration) as f32;
    let ratio = t / duration as f32;
    let drop = -vertical_velocity * t - HALF_GRAVITY[1] * (t * t);
    let mut position = [
        start[0] + (end[0] - start[0]) * ratio,
        start[1] + (end[1] - start[1]) * ratio,
        start[2] + (end[2] - start[2]) * ratio,
    ];
    let curve = ratio * ratio * ratio * ratio;
    position[1] = (start[1] - drop) + (end[1] - (start[1] - drop)) * curve;
    position
}

/// `TrajectoryPhysics.LastVelocity`: the horizontal velocity is the constant lerp rate, the
/// vertical one is the parabola's derivative.
pub(crate) fn velocity_at(
    start: Vec3,
    end: Vec3,
    vertical_velocity: f32,
    elapsed: f64,
    duration: f64,
) -> Vec3 {
    if duration <= 0.0 {
        return [0.0; 3];
    }
    let t = elapsed.clamp(0.0, duration) as f32;
    let rate = 1.0 / duration as f32;
    [
        (end[0] - start[0]) * rate,
        vertical_velocity + GRAVITY_Y * t,
        (end[2] - start[2]) * rate,
    ]
}

/// `TrajectoryPhysics.ServerSetup(startTime, endTime, startPosition, endPosition, vertical)`
/// as the `PhysicsModuleSyncData` payload every client replays.
pub(crate) fn sync_data(state: &ProjectileState, waypoints: &Waypoints) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_f64(state.start_time).write_f64(state.end_time);
    waypoints.relative(state.start).write(&mut w);
    waypoints.relative(state.end).write(&mut w);
    w.write_f32(state.vertical_velocity);
    w.into_bytes()
}

/// One frame of the sweep, drained by `Grenades::update` for the session.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Event {
    /// The position at the previous frame (`_prevPosition`).
    pub(crate) from: Vec3,
    /// The position now (`base.Position`).
    pub(crate) to: Vec3,
    /// `TrajPhysics.LastVelocity` at the frame.
    pub(crate) velocity: Vec3,
    /// `_selfDamageDelay` still left (`> 0` means the thrower is immune).
    pub(crate) self_damage: f32,
    /// `SnowballItem.IsCooked(serial, thrown: true)`.
    pub(crate) cooked: bool,
}

/// The per-projectile `TrajectoryPhysics` state.
#[derive(Clone, Debug)]
pub(crate) struct ProjectileState {
    pub(crate) start: Vec3,
    pub(crate) end: Vec3,
    pub(crate) start_time: f64,
    pub(crate) end_time: f64,
    pub(crate) vertical_velocity: f32,
    /// `_prevPosition`, updated every frame.
    pub(crate) previous: Vec3,
    /// `_selfDamageDelay`, counted down every frame until the destination is reached.
    pub(crate) self_damage: f32,
    pub(crate) cooked: bool,
    /// `_alreadyHitPlayers` (all three shared projectiles keep `_allowMultipleTriggering` off).
    pub(crate) already_hit: HashSet<ConnectionId>,
}

impl ProjectileState {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        config: &Config,
        start: Vec3,
        end: Vec3,
        start_time: f64,
        end_time: f64,
        vertical_velocity: f32,
        cooked: bool,
    ) -> Self {
        Self {
            start,
            end,
            start_time,
            end_time,
            vertical_velocity,
            previous: start,
            self_damage: config.self_damage_delay,
            cooked,
            already_hit: HashSet::new(),
        }
    }

    pub(crate) fn duration(&self) -> f64 {
        self.end_time - self.start_time
    }

    /// `TrajectoryPhysics.UpdateTrajectory` for one frame: returns the sweep event while the
    /// destination is not reached and advances `_prevPosition`.
    pub(crate) fn advance(&mut self, now: f64) -> Option<Event> {
        if now >= self.end_time {
            self.previous = self.end;
            return None;
        }
        let elapsed = now - self.start_time;
        let position = position_at(
            self.start,
            self.end,
            self.vertical_velocity,
            elapsed,
            self.duration(),
        );
        let velocity = velocity_at(
            self.start,
            self.end,
            self.vertical_velocity,
            elapsed,
            self.duration(),
        );
        let event = Event {
            from: self.previous,
            to: position,
            velocity,
            self_damage: self.self_damage,
            cooked: self.cooked,
        };
        self.previous = position;
        Some(event)
    }

    /// `AlreadyCollided` (`TrajPhysics.DestinationReached`).
    pub(crate) fn reached(&self, now: f64) -> bool {
        now >= self.end_time
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_parabola_matches_the_original_interpolation() {
        let start = [0.0, 1.5, 0.0];
        let end = [0.0, 0.0, 10.0];
        // Eleven metres per second up over ten metres of flight in one second.
        let (duration, vertical) = (1.0, 11.0);
        assert_eq!(position_at(start, end, vertical, 0.0, duration), start);
        assert_eq!(position_at(start, end, vertical, duration, duration), end);
        let middle = position_at(start, end, vertical, 0.5, duration);
        // `num5 = -11 * .5 - (-4.905) * .25 = -4.27375`, so the y lerp starts at 5.77375.
        let drop = -vertical * 0.5 - HALF_GRAVITY[1] * 0.25;
        let expected = (start[1] - drop) + (end[1] - (start[1] - drop)) * 0.5f32.powi(4);
        assert!((middle[1] - expected).abs() < 1e-5);
        assert!((middle[2] - 5.0).abs() < 1e-5);
    }

    #[test]
    fn the_landing_velocity_is_the_parabola_derivative() {
        let start = [0.0, 0.0, 0.0];
        let end = [4.0, 0.0, 0.0];
        let velocity = velocity_at(start, end, 2.0, 0.5, 2.0);
        assert!((velocity[0] - 2.0).abs() < 1e-5);
        assert!((velocity[1] - (2.0 - 9.81 * 0.5)).abs() < 1e-5);
    }

    #[test]
    fn the_flight_stops_at_the_wall() {
        let physics = PhysicsWorld::new(
            sl_physics::Layers {
                names: vec!["Default".into()],
                collision_matrix: vec![0b1],
            },
            Vec::new(),
            vec![(
                sl_physics::Shape::Box,
                sl_physics::math::Affine::from_rows(&[
                    10.0, 0.0, 0.0, 0.0, //
                    0.0, 10.0, 0.0, 1.0, //
                    0.0, 0.0, 1.0, 3.0,
                ]),
                0,
                false,
                0,
                0,
            )],
        );
        let mask = physics.layers().colliding_with(0);
        let (end, duration, vertical) = flight(
            &physics,
            mask,
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 10.0],
            0.1,
            &Waypoints::default(),
        );
        // The wall's near face is at z = 2.5; the radius keeps the centre 0.1 m short of it.
        assert!(end[2] > 2.0 && end[2] < 2.5, "end = {end:?}");
        assert!(duration > 0.0 && duration < 1.0, "duration = {duration}");
        // The flight never keeps going past the wall.
        assert_eq!(
            position_at([0.0, 1.0, 0.0], end, vertical, duration, duration),
            end
        );
    }

    #[test]
    fn config_reads_the_extracted_projectile_fields() {
        let raw = RawProjectile {
            asset_id: 1,
            fields: serde_json::json!({
                "<ProjectileRadius>k__BackingField": 0.1,
                "_collisionMask": 134234625,
                "_destroyTime": 2.0,
                "_selfDamageDelay": 1.0,
                "_friendlyFireInteraction": 1,
                "_stopProjectileOnImpact": true,
                "_allowMultipleTriggering": false
            }),
            curves: Default::default(),
            radius: 0.1,
            bounciness: 0.0,
            dynamic_friction: 0.6,
            linear_damping: 0.0,
            angular_damping: 0.0,
            layer: None,
            root_layer: None,
        };
        let config = Config::resolve(&raw, Kind::Snowball).unwrap();
        assert_eq!(config.radius, 0.1);
        assert_eq!(config.collision_mask, Some(134234625));
        assert_eq!(config.destroy_time, 2.0);
        assert_eq!(config.friendly_fire, FriendlyFire::Everyone);
        assert_eq!(config.kind, Kind::Snowball);
    }
}
