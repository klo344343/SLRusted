//! The server's copy of every first person player's movement (`FirstPersonMovementModule`
//! updated on the server): stamina and the synced movement state, the position the server
//! accepts from the client, grounding and fall damage.

use mirror_proto::{NetworkWriter, message_id, pack};
use sl_net::server::RELIABLE;
use sl_net::world::{HOST_CONNECTION, World};
use sl_net::{ConnectionId, MirrorServer};
use sl_physics::Filter;

use super::{GameplayPreparation, Session};
use crate::damage::{DamageHandler, Outcome, translation};
use crate::effects::Effect as Status;
use crate::geometry::{Vec3, dot, normalized, scale, sub};
use crate::motor::{
    Capsule, Crouch, DEFAULT_GRAVITY, Follow, OVERRIDE_COOLDOWN, Stamina, StaminaSettings,
    Vertical, follow, role_speed, state as movement, sweep,
};
use crate::players::Players;
use crate::roles::is_human;
use crate::stats::{StatValues, stamina_mode_for_role};
use crate::systems::cooldown::Cooldown;
use crate::waypoints::RelativePosition;
use sl_physics::query_batch::{
    BatchStamp, IndexedQuery, Query, QueryOwner, QueryResult, QueryView,
};

pub(super) const FALL_DAMAGE_MESSAGE: &str =
    "PlayerRoles.FirstPersonControl.NetworkMessages.FpcFallDamageMessage";
/// `StaminaStat`'s index among the synced stats.
const STAMINA_SYNC_ID: u8 = 2;
/// `FpcNoclip.RecentTimeThreshold`.
const RECENT_NOCLIP_SECONDS: f64 = 2.5;
/// `dot(dir, normal)` below this counts as moving into an overlapped surface; at or above
/// it the motion separates or is tangential, so the overlap must not block the sweep.
const OVERLAP_OPPOSING_DOT: f32 = -1e-6;

/// `SLRUSTED_MOTOR_TRACE=1`: log the movement module's decisions (off by default). Only state
/// changes, rejections and sweep contacts are logged, never every quiet frame. A divergence line
/// carries the synced look (`yaw`, `rotH`, `rotV`), the waypoint the client sent and the waypoint
/// the server accepted, and the per-axis `delta = server - client`, so a turn at a wall can be
/// told apart from a lost packet or a stale waypoint frame without a client dump.
fn motor_trace() -> bool {
    static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRACE.get_or_init(|| std::env::var("SLRUSTED_MOTOR_TRACE").as_deref() == Ok("1"))
}

pub(super) fn motor_trace_player(conn: ConnectionId) -> bool {
    static FILTER: std::sync::OnceLock<Option<ConnectionId>> = std::sync::OnceLock::new();
    FILTER
        .get_or_init(|| {
            std::env::var("SLRUSTED_MOTOR_TRACE_CONN")
                .ok()?
                .parse()
                .ok()
        })
        .is_none_or(|selected| selected == conn)
}

/// Packet tracing requires an explicitly selected connection to bound diagnostic output.
pub(super) fn motor_packet_trace(conn: ConnectionId) -> bool {
    static FILTER: std::sync::OnceLock<Option<ConnectionId>> = std::sync::OnceLock::new();
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("SLRUSTED_MOTOR_PACKET_TRACE").as_deref() == Ok("1"))
        && FILTER
            .get_or_init(|| {
                std::env::var("SLRUSTED_MOTOR_TRACE_CONN")
                    .ok()?
                    .parse()
                    .ok()
            })
            .is_some_and(|selected| selected == conn)
}

/// The values a divergence line needs. Resolving the client's waypoint-relative position scans
/// `Waypoints`, so it is done only when tracing is enabled; the quiet path does none of it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct MotorTraceCapture {
    client_world: Option<[f32; 3]>,
    received_waypoint: Option<u8>,
    delta: [f32; 3],
}

impl MotorTraceCapture {
    /// Resolve the trace fields from `received`. `to_world` is never called when `trace` is
    /// false, so a disabled trace does not pay for the waypoint lookup.
    fn capture(
        trace: bool,
        received: Option<RelativePosition>,
        server_position: [f32; 3],
        to_world: impl FnMut(RelativePosition) -> [f32; 3],
    ) -> Self {
        if !trace {
            return Self::default();
        }
        let client_world = received.map(to_world);
        let delta = client_world.map_or([0.0; 3], |target| {
            [
                server_position[0] - target[0],
                server_position[1] - target[1],
                server_position[2] - target[2],
            ]
        });
        Self {
            client_world,
            received_waypoint: received.map(|r| r.waypoint),
            delta,
        }
    }
}

/// What the server keeps of a player's movement module besides its synced `FpcState`.
#[derive(Clone, Debug)]
pub(crate) struct Motor {
    /// `CurrentMovementState`: what the client asked for.
    requested: u8,
    /// `FpcMotor.ReceivedPosition`.
    received: Option<RelativePosition>,
    position_epoch: u64,
    stamina: Stamina,
    /// `FpcStateProcessor.CrouchPercent`.
    crouch: Crouch,
    /// The stamina last sent (`SyncedStatBase._lastSent`).
    sent_stamina: u8,
    vertical: Vertical,
    frame_velocity: Vec3,
    /// `_fallDamageImmunity` was started at this time.
    immunity_since: f64,
    /// `_lastOverrideTime`, expressed as the shared planning `Cooldown`.
    override_cooldown: Cooldown,
    /// SCP-173: when it was last not observed (`Scp173MovementModule._lookStopwatch`).
    free_at: f64,
    /// `FpcMotor._lastOverrideGracePeriod` for the movement lock (resurrection).
    lock_grace_at: f64,
    /// Most recent server update with the player's authorized Noclip flag enabled.
    last_noclip_at: Option<f64>,
    /// Local receive ordinal for opt-in diagnostics; this is not a wire sequence number.
    trace_packet_ordinal: u64,
    pub(super) footstep_phase: f64,
    pub(super) flamingo_relocation: Option<super::scp939::FlamingoRelocation>,
}

impl Motor {
    pub(crate) fn set_received(&mut self, received: Option<RelativePosition>) {
        self.received = received;
    }

    pub(crate) fn zero_vertical_velocity(&mut self) {
        self.vertical.velocity = 0.0;
    }

    pub(crate) fn set_stamina_use_rate(&mut self, use_rate: f32) {
        self.stamina.set_use_rate(use_rate);
    }

    pub(super) fn new(role: i8, settings: &StaminaSettings, now: f64) -> Self {
        // Scp3114MovementModule builds its FpcStateProcessor with DefaultUseRate even though
        // it is an SCP: the skeleton drains stamina.
        let uses_stamina = is_human(role) || role == crate::roles::role::SCP_3114;
        let stamina = Stamina::new(uses_stamina, settings, now);
        Self {
            requested: movement::WALKING,
            received: None,
            position_epoch: 0,
            sent_stamina: stamina.synced(),
            stamina,
            crouch: Crouch::default(),
            vertical: Vertical::default(),
            frame_velocity: [0.0; 3],
            immunity_since: now,
            // FpcMotor constructs a running Stopwatch, so the first correction is also delayed.
            override_cooldown: Cooldown::from_last_use(OVERRIDE_COOLDOWN, now),
            free_at: now,
            lock_grace_at: f64::NEG_INFINITY,
            last_noclip_at: None,
            trace_packet_ordinal: 0,
            footstep_phase: 0.0,
            flamingo_relocation: None,
        }
    }

    /// The server moved the player: what the client sent before no longer applies.
    pub(super) fn on_server_moved(&mut self) {
        self.received = None;
        self.position_epoch = self.position_epoch.wrapping_add(1);
        self.vertical.reset();
        self.frame_velocity = [0.0; 3];
        self.footstep_phase = 0.0;
        self.flamingo_relocation = None;
    }

    /// `FpcMotor.Velocity`: displacement over the last motor frame, even when stationary.
    pub(super) fn frame_velocity(&self) -> Vec3 {
        self.frame_velocity
    }

    fn record_frame_velocity(&mut self, start: Vec3, end: Vec3, dt: f32) {
        self.frame_velocity = if dt > 0.0 {
            sub(end, start).map(|axis| axis / dt)
        } else {
            [0.0; 3]
        };
    }

    /// `ServerOverridePosition`: restart the motor at the authoritative destination.
    pub(super) fn overwrite_position(&mut self, grounded: Option<bool>, now: f64) {
        // The native server rebuilds its movement from the rebased position. Discard the
        // previous client's claim and integrate from the continuous pose, which lives in Session.
        self.on_server_moved();
        self.override_cooldown.trigger(now);
        self.vertical.grounded = grounded.unwrap_or(false);
    }

    /// `FpcMotor.UpdatePosition` clears MoveDirection while noclip is active, but does not
    /// run CharacterController.Move and therefore leaves its last grounded result intact.
    fn update_noclip(&mut self, now: f64) {
        self.vertical.velocity = 0.0;
        self.immunity_since = now;
        self.last_noclip_at = Some(now);
        self.footstep_phase = 0.0;
    }

    fn recently_noclipped(&self, now: f64, permitted: bool) -> bool {
        permitted
            && self.last_noclip_at.is_some_and(|last| {
                let elapsed = now - last;
                (0.0..RECENT_NOCLIP_SECONDS).contains(&elapsed)
            })
    }

    /// `ServerOverridePosition` replaces the last received position and restarts the timer.
    fn correct_received_position(&mut self, position: RelativePosition, now: f64) {
        self.received = Some(position);
        self.position_epoch = self.position_epoch.wrapping_add(1);
        self.override_cooldown.trigger(now);
    }

    fn override_ready(&self, now: f64) -> bool {
        now - self.override_cooldown.last_use() > OVERRIDE_COOLDOWN
    }

    pub(super) fn trace_noclip_state(&self) -> (f32, bool, bool, f64, Option<RelativePosition>) {
        (
            self.vertical.velocity,
            self.vertical.grounded,
            self.vertical.wants_jump,
            self.immunity_since,
            self.received,
        )
    }

    pub(super) fn next_trace_packet(&mut self) -> u64 {
        self.trace_packet_ordinal = self.trace_packet_ordinal.saturating_add(1);
        self.trace_packet_ordinal
    }

    /// A config reload changed the stamina settings.
    pub(super) fn reload_stamina(&mut self, human: bool, settings: &StaminaSettings) {
        self.stamina.reload_settings(human, settings);
    }

    /// `FpcMotor.ReceivedPosition`: what the client last claimed (for `MovementDetected`).
    pub(crate) fn received(&self) -> Option<RelativePosition> {
        self.received
    }

    /// `PlayerFollower` and dummy motor actions assign `FpcMotor.ReceivedPosition` directly.
    pub(super) fn set_dummy_received(&mut self, position: RelativePosition) {
        self.received = Some(position);
    }

    /// `FpcJumpController.ForceJump` for a server-controlled dummy.
    pub(super) fn force_dummy_jump(&mut self, speed: f32) {
        self.vertical.grounded = false;
        self.vertical.velocity = speed;
        self.vertical.wants_jump = false;
    }

    /// `CharacterController.isGrounded` after a spawn teleport: a spawn point rests on the floor,
    /// sometimes a few millimetres *inside* it (Unity tolerates that penetration and reports
    /// grounded). Starting `grounded = false` makes the first frame free-fall with
    /// `0.5 * g * dt^2`; a role set mid-frame yields a dt near a second, i.e. 9.8 m of fall
    /// straight through the floor. `FpcStandardRoleBase.ReadSpawnData` leaves the motor
    /// grounded, so probe instead of guessing.
    pub(super) fn probe_ground(&mut self, grounded: bool) {
        if grounded {
            self.vertical.grounded = true;
            self.vertical.velocity = 0.0;
            self.vertical.wants_jump = false;
        }
    }

    /// `FpcSyncData.TryApply` and `FpcFromClientMessage.ProcessMessage`: the requested state,
    /// the position and a jump request from `FpcFromClientMessage`.
    pub(super) fn receive(&mut self, state: u8, position: Option<RelativePosition>, jump: bool) {
        self.requested = state;
        if position.is_some() {
            self.received = position;
        }
        if jump {
            self.vertical.wants_jump = true;
        }
    }

    /// Adrenaline and the like set the stamina directly.
    pub(super) fn set_stamina(&mut self, value: f32) {
        self.stamina.value = value.clamp(0.0, 1.0);
    }

    pub(super) fn add_stamina(&mut self, amount: f32) {
        self.set_stamina(self.stamina.value + amount);
    }

    /// `StaminaStat.CurValue`, for effects that read stamina directly (`SlowMetabolism.OnTick`).
    pub(super) fn stamina(&self) -> f32 {
        self.stamina.value
    }

    /// `StaminaStat.ToByte`: the synced byte a late snapshot must carry.
    pub(super) fn stamina_synced(&self) -> u8 {
        self.stamina.synced()
    }
}

/// Immutable collision inputs, checked against the authoritative motor immediately before use.
#[derive(Clone, Copy, Debug, PartialEq)]
struct MotorSolveInput {
    position_epoch: u64,
    player_incarnation: Option<u64>,
    start: Vec3,
    target: Option<Vec3>,
    capsule: Capsule,
    center: f32,
    max_speed: f32,
    jump_speed: f32,
    slope_limit: f32,
    gravity: Vec3,
    dt: f32,
    vertical: Vertical,
    mask: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct MotorSolveOutput {
    follow: Follow,
    position: Vec3,
    vertical: Vertical,
    landed: Option<f32>,
}

fn matching_motor_result(
    expected_owner: QueryOwner,
    expected_stamp: BatchStamp,
    expected_input: MotorSolveInput,
    current_owner: Option<QueryOwner>,
    current_stamp: BatchStamp,
    current_input: MotorSolveInput,
) -> bool {
    current_owner == Some(expected_owner)
        && current_stamp == expected_stamp
        && current_input == expected_input
}

/// A speculative motor collision calculation. The executor must finish all jobs before returning.
/// Results are committed only when their inputs and the physics revision still match.
pub struct MotorSolveJob<'a> {
    conn: ConnectionId,
    owner: QueryOwner,
    stamp: BatchStamp,
    physics: &'a sl_physics::PhysicsWorld,
    input: MotorSolveInput,
    output: Option<MotorSolveOutput>,
}

impl MotorSolveJob<'_> {
    /// Compute only collision response; this does not mutate gameplay state or invoke callbacks.
    pub fn solve(&mut self) {
        self.output = Some(solve_motor(self.physics, self.input, |_| {}));
    }

    pub fn discard(&mut self) {
        self.output = None;
    }
}

fn solve_motor(
    physics: &sl_physics::PhysicsWorld,
    input: MotorSolveInput,
    mut contact: impl FnMut(&sl_physics::Hit),
) -> MotorSolveOutput {
    let MotorSolveInput {
        position_epoch: _,
        player_incarnation: _,
        start,
        target,
        capsule,
        center,
        max_speed,
        jump_speed,
        slope_limit,
        gravity,
        dt,
        mut vertical,
        mask,
    } = input;
    let solid = Filter::solid(mask);
    let rise = target.map_or(0.0, |p| p[1] - start[1]);
    // The horizontal sweep and the vertical step must use the same offset for one frame. Compute
    // it once so a later refactor cannot make the two passes disagree about the step height.
    let step = capsule.step_offset(rise, jump_speed);
    let walkable = slope_limit.to_radians().cos();
    let followed = target.map_or(Follow::Moved(start), |target| {
        let limit = jump_speed.max(vertical.speed_for(rise));
        follow(start, target, max_speed, limit, dt, |from, mut to| {
            // FpcMotor.UpdatePosition projects DesiredMove on the support plane before
            // normalizing it. GetFrameMove then limits each horizontal axis to the claim.
            if let Some(hit) = physics.sphere_cast(
                from,
                capsule.radius,
                [0.0, -1.0, 0.0],
                capsule.height / 2.0,
                solid,
            ) && (hit.normal[0] != 0.0 || hit.normal[2] != 0.0)
            {
                let delta = [target[0] - from[0], 0.0, target[2] - from[2]];
                let projected = sub(delta, scale(hit.normal, dot(delta, hit.normal)));
                let movement = scale(normalized(projected), max_speed * dt);
                for axis in [0, 2] {
                    let remaining = delta[axis].abs();
                    to[axis] = from[axis] + movement[axis].clamp(-remaining, remaining);
                }
            }
            // FpcStateProcessor lowers the CharacterController's center as well as its height.
            let body_y = from[1] - center;
            let body_from = [from[0], body_y, from[2]];
            let body_to = [to[0], body_y, to[2]];
            let moved = sweep(
                body_from,
                body_to,
                &capsule,
                step,
                slope_limit,
                |origin, dir, max| {
                    // `sphere_cast` ignores a sphere that starts overlapped, so an opposing
                    // non-walkable overlap is a zero-distance hit and wins over any farther
                    // cast hit on this sphere; a walkable floor deeper than the wall does
                    // not mask it. Separating or tangential motion is not opposing, so the
                    // capsule can retreat or slide out of a slight penetration instead of
                    // sticking, while motion into it still stops (and slides).
                    if let Some(normal) = physics.sphere_overlap_normal_matching(
                        origin,
                        capsule.radius,
                        solid,
                        |normal| normal[1] < walkable && dot(dir, normal) < OVERLAP_OPPOSING_DOT,
                    ) {
                        return Some((0.0, normal));
                    }
                    physics
                        .sphere_cast_with_normal(
                            origin,
                            capsule.radius,
                            dir,
                            max,
                            solid,
                            |normal| normal[1] < walkable,
                        )
                        .map(|hit| {
                            contact(&hit);
                            (hit.distance, hit.normal)
                        })
                },
            );
            [moved[0], from[1], moved[2]]
        })
    });
    let mut position = match followed {
        Follow::Moved(position) => position,
        Follow::Rejected => start,
    };
    let mut body = position;
    body[1] -= center;
    let was_grounded = vertical.grounded;
    let step = vertical.step(
        body,
        &capsule,
        step,
        jump_speed,
        gravity,
        dt,
        |origin, dir, max| {
            let direction = [0.0, dir, 0.0];
            let hit = physics.sphere_cast(origin, capsule.radius, direction, max, solid)?;
            let flat_distance = step + capsule.skin_width;
            if was_grounded
                && dir < 0.0
                && hit.normal[1] < walkable
                && hit.distance + 1e-4 < flat_distance
            {
                // A steep lip alongside the player is a wall, not a rising step.
                // Keep the real walkable support instead of climbing an elevator leaf
                // moving down past the floor. When there is only a wall, do not gain height.
                return Some(
                    physics
                        .sphere_cast_with_normal(
                            origin,
                            capsule.radius,
                            direction,
                            max,
                            solid,
                            |normal| normal[1] >= walkable,
                        )
                        .map_or(flat_distance, |h| h.distance),
                );
            }
            Some(hit.distance)
        },
    );
    position[1] = step.y + center;
    MotorSolveOutput {
        follow: followed,
        position,
        vertical,
        landed: step.landed,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CrouchProbe {
    position_epoch: u64,
    player_incarnation: Option<u64>,
    owner: QueryOwner,
    query: Query,
}

impl Session {
    /// Re-evaluate the controller at the destination of a position override. The raised
    /// grounded probe also finds floors that already overlap the capsule's lowest sphere.
    pub(super) fn teleport_grounded(&self, conn: ConnectionId, mut position: Vec3) -> Option<bool> {
        if self.has_admin_flag(conn, super::admin::admin_flag::NOCLIP) {
            return Some(false);
        }
        let role = self.roles.get(&conn)?.role;
        let stats = self.spawnpoints.stats(i32::from(role))?;
        let motor = self.motors.get(&conn)?;
        let physics = self.physics.as_ref()?;
        let layer = physics.layers().index("Player")?;
        let scale = self.scale(conn);
        let (height, center) = motor
            .crouch
            .capsule(stats.height, stats.height * stats.crouch_height_ratio);
        position[1] -= center * scale[1];
        let capsule = Capsule {
            radius: stats.radius * scale[0].max(scale[2]),
            height: height * scale[1],
            step_offset: stats.step_offset,
            skin_width: stats.skin_width,
        };
        let (origin, reach) = capsule.ground_probe(position, capsule.step_offset(0.0, 0.0), 0.0);
        Some(
            physics
                .sphere_cast(
                    origin,
                    capsule.radius,
                    [0.0, -1.0, 0.0],
                    reach,
                    Filter::solid(physics.layers().colliding_with(layer)),
                )
                .is_some(),
        )
    }

    /// Reconstruct the entire query at commit time; earlier players can change gameplay state.
    fn crouch_probe_input(&self, conn: ConnectionId, players: &Players) -> Option<CrouchProbe> {
        let role = self.roles.get(&conn)?.role;
        let stats = self.spawnpoints.stats(role as i32)?;
        let motor = self.motors.get(&conn)?;
        let requested = stats.speeds.validate(motor.requested);
        if motor.crouch.percent <= 0.0 && requested != movement::CROUCHING {
            return None;
        }
        let physics = self.physics.as_ref()?;
        let mask = physics
            .layers()
            .index("Player")
            .map(|layer| physics.layers().colliding_with(layer))?;
        let scale = self.scale(conn);
        let radius = stats.radius * scale[0].max(scale[2]);
        let height = stats.height * scale[1];
        let position = self
            .roles
            .get(&conn)
            .map(|r| r.position)
            .filter(|p| p.iter().all(|v| v.is_finite()))
            .or_else(|| {
                self.fpc
                    .get(&conn)
                    .map(|f| self.waypoints.world(&f.position))
            })?;
        let player = players.get(conn)?;
        Some(CrouchProbe {
            position_epoch: motor.position_epoch,
            player_incarnation: self.player_meta.incarnation(conn),
            owner: QueryOwner::new(player.net_id, player.player_id as u32),
            query: Query::SphereCast {
                origin: [
                    position[0],
                    position[1] - (height / 2.0 - radius),
                    position[2],
                ],
                radius,
                dir: [0.0, 1.0, 0.0],
                max: height,
                filter: Filter::solid(mask),
            },
        })
    }

    /// `FpcStateProcessor.UpdateMovementState` lowers the camera by both the change in
    /// the capsule's half-height and the shift of its center toward the ground. The camera
    /// pivot is a child of the hub, so the hub's scale multiplies its height.
    pub(super) fn camera_height(&self, conn: ConnectionId, role: i8) -> f32 {
        self.spawnpoints.stats(role as i32).map_or(0.628, |stats| {
            let standing = stats.camera_height();
            let height = self.motors.get(&conn).map_or(standing, |motor| {
                let (_, offset) = motor
                    .crouch
                    .capsule(stats.height, stats.height * stats.crouch_height_ratio);
                standing - 2.0 * offset
            });
            height * self.scale(conn)[1]
        })
    }

    /// `FpcScaleController.Scale`: the player's scale, `Vector3.one` unless changed.
    pub fn scale(&self, conn: ConnectionId) -> Vec3 {
        self.scales.get(&conn).copied().unwrap_or([1.0; 3])
    }

    /// `FpcScaleController.Scale` setter: remember the value and send
    /// `SyncedScaleMessages.ScaleMessage` to every ready client.
    pub fn set_scale(
        &mut self,
        conn: ConnectionId,
        scale: Vec3,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        self.scales.insert(conn, scale);
        for receiver in players.connections() {
            if server.is_ready(receiver) {
                self.send_scale(receiver, conn, scale, players, server, now);
            }
        }
    }

    /// `FpcScaleController.OnPlayerAdded`: every FPC player's scale, for a new client.
    pub(crate) fn send_scales(
        &self,
        conn: ConnectionId,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let mut entries: Vec<(ConnectionId, Vec3)> =
            self.scales.iter().map(|(&c, &s)| (c, s)).collect();
        entries.sort_by_key(|(c, _)| *c);
        for (target, scale) in entries {
            // The C# sends only the scales of players with an IFpcRole right now.
            if self
                .roles
                .get(&target)
                .is_some_and(|r| crate::roles::is_fpc(r.role))
            {
                self.send_scale(conn, target, scale, players, server, now);
            }
        }
    }

    /// `SyncedScaleMessages.ScaleMessage`: the target's recyclable player id, then the scale.
    fn send_scale(
        &self,
        receiver: ConnectionId,
        target: ConnectionId,
        scale: Vec3,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(handle) = players.get(target) else {
            return;
        };
        let mut w = NetworkWriter::new();
        crate::fpc::write_player_id(&mut w, handle.player_id);
        w.write_f32(scale[0]);
        w.write_f32(scale[1]);
        w.write_f32(scale[2]);
        server.send_packed(
            receiver,
            &pack(self.network.scale_id, w.as_bytes()),
            RELIABLE,
            now,
        );
    }

    /// `FpcGravityController.GetGravity`: the player's gravity, `DefaultGravity` unless changed.
    pub fn gravity(&self, conn: ConnectionId) -> Vec3 {
        self.gravities
            .get(&conn)
            .copied()
            .unwrap_or(DEFAULT_GRAVITY)
    }

    /// `FpcGravityController.ServerSetGravity`: remember the value and send
    /// `SyncedGravityMessages.GravityMessage` to every ready client (the client needs the
    /// gravity of every player to predict them).
    pub fn set_gravity(
        &mut self,
        conn: ConnectionId,
        gravity: Vec3,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        self.gravities.insert(conn, gravity);
        for receiver in players.connections() {
            self.send_gravity(receiver, conn, gravity, players, server, now);
        }
    }

    /// `FpcGravityController.OnPlayerAdded`: the values changed before this client joined.
    pub(crate) fn send_gravities(
        &self,
        conn: ConnectionId,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let mut entries: Vec<(ConnectionId, Vec3)> =
            self.gravities.iter().map(|(&c, &g)| (c, g)).collect();
        entries.sort_by_key(|(c, _)| *c);
        for (target, gravity) in entries {
            self.send_gravity(conn, target, gravity, players, server, now);
        }
    }

    /// `SyncedGravityMessages.GravityMessage`: the target's recyclable player id, then the
    /// gravity vector.
    fn send_gravity(
        &self,
        receiver: ConnectionId,
        target: ConnectionId,
        gravity: Vec3,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(handle) = players.get(target) else {
            return;
        };
        let mut w = NetworkWriter::new();
        crate::fpc::write_player_id(&mut w, handle.player_id);
        w.write_f32(gravity[0]);
        w.write_f32(gravity[1]);
        w.write_f32(gravity[2]);
        server.send_packed(
            receiver,
            &pack(self.network.gravity_id, w.as_bytes()),
            RELIABLE,
            now,
        );
    }

    /// `FirstPersonMovementModule.UpdateMovement` on the server for every player, once per
    /// update before positions are distributed.
    pub(super) fn update_movement_with_preparation(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        dt: f32,
        now: f64,
        mut preparation: Option<&mut dyn GameplayPreparation>,
    ) {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::MOVEMENT);
        let mut conns: Vec<ConnectionId> = self.motors.keys().copied().collect();
        // The motor order is part of the simulation order; keep the sort. The trace flag is
        // read once for the tick instead of once per player.
        conns.sort_unstable();
        let trace = motor_trace();
        let mut prepared = std::collections::HashMap::new();
        if let (Some(executor), Some(physics)) = (preparation.as_deref_mut(), self.physics.as_ref())
            && executor.parallel_physics_queries(conns.len())
        {
            // The query batch is capped and the executor must finish before gameplay resumes.
            for chunk in conns.chunks(128) {
                let inputs: Vec<_> = chunk
                    .iter()
                    .filter_map(|&conn| {
                        self.crouch_probe_input(conn, players)
                            .map(|probe| (conn, probe))
                    })
                    .collect();
                if !executor.parallel_physics_queries(inputs.len()) {
                    continue;
                }
                let queries: Vec<_> = inputs
                    .iter()
                    .map(|(_, probe)| IndexedQuery {
                        owner: probe.owner,
                        query: probe.query,
                    })
                    .collect();
                let stamp = physics.batch_stamp();
                let result = executor
                    .run_for(
                        super::PhysicsQueryPhase::MotorClearance,
                        QueryView::new(physics),
                        &queries,
                    )
                    .ok()
                    .and_then(|batch| batch.commit(physics, |results| results).ok());
                if let Some(results) = result
                    && results.len() == inputs.len()
                    && results.iter().zip(&inputs).all(|(result, (_, probe))| {
                        result.owner == probe.owner && matches!(result.result, QueryResult::Hit(_))
                    })
                {
                    for ((conn, probe), result) in inputs.into_iter().zip(results) {
                        if let QueryResult::Hit(hit) = result.result {
                            prepared.insert(conn, (stamp, probe, hit.map(|h| h.distance)));
                        }
                    }
                }
            }
        }
        let mut solved = std::collections::HashMap::new();
        let mut motor_gate = if trace {
            super::MotorPreparationGate::TraceEnabled
        } else if self.physics.is_none() {
            super::MotorPreparationGate::PhysicsUnavailable
        } else {
            super::MotorPreparationGate::CandidateThreshold
        };
        let mut eligible_motors = 0;
        if !trace
            && let (Some(executor), Some(physics)) =
                (preparation.as_deref_mut(), self.physics.as_ref())
            && executor.parallel_motor_sweeps(conns.len())
        {
            let mut jobs: Vec<_> = conns
                .iter()
                .filter_map(|&conn| {
                    let role = self.roles.get(&conn)?;
                    let stats = self.spawnpoints.stats(role.role as i32)?;
                    let motor = self.motors.get(&conn)?;
                    let fpc = self.fpc.get(&conn)?;
                    let owner = players.get(conn)?;
                    if motor.crouch.percent != 0.0
                        || stats.speeds.validate(motor.requested) == movement::CROUCHING
                    {
                        return None;
                    }
                    let target = self.waypoints.world(&motor.received?);
                    let start = if role.position.iter().all(|v| v.is_finite()) {
                        role.position
                    } else {
                        self.waypoints.world(&fpc.position)
                    };
                    let scale = self.scale(conn);
                    let capsule = Capsule {
                        radius: stats.radius * scale[0].max(scale[2]),
                        height: stats.height * scale[1],
                        step_offset: stats.step_offset,
                        skin_width: stats.skin_width,
                    };
                    let (max_speed, jump_speed) =
                        role_speed(role.role, &stats.speeds, fpc.movement_state, None, 0.0);
                    let mask = physics
                        .layers()
                        .index("Player")
                        .map(|layer| physics.layers().colliding_with(layer))?;
                    Some(MotorSolveJob {
                        conn,
                        owner: QueryOwner::new(owner.net_id, owner.player_id as u32),
                        stamp: physics.batch_stamp(),
                        physics,
                        input: MotorSolveInput {
                            position_epoch: motor.position_epoch,
                            player_incarnation: self.player_meta.incarnation(conn),
                            start,
                            target: Some(target),
                            capsule,
                            center: 0.0,
                            max_speed,
                            jump_speed,
                            slope_limit: stats.slope_limit,
                            gravity: self.gravity(conn),
                            dt,
                            vertical: motor.vertical,
                            mask,
                        },
                        output: None,
                    })
                })
                .collect();
            eligible_motors = jobs.len();
            let enough_eligible = executor.parallel_motor_sweeps(jobs.len());
            motor_gate = if jobs.is_empty() {
                super::MotorPreparationGate::NoEligibleInputs
            } else if !enough_eligible {
                super::MotorPreparationGate::EligibleThreshold
            } else {
                super::MotorPreparationGate::Ready
            };
            if motor_gate == super::MotorPreparationGate::Ready {
                executor.solve_motors(&mut jobs);
            }
            for job in jobs {
                if let Some(output) = job.output {
                    solved.insert(job.conn, (job.owner, job.stamp, job.input, output));
                }
            }
        }
        if let Some(executor) = preparation.as_deref_mut() {
            executor.observe_motor_gate(motor_gate, conns.len(), eligible_motors);
        }
        let observe_sweeps = !solved.is_empty();
        let mut accepted_sweeps = 0;
        for conn in conns {
            let cached = prepared.remove(&conn).filter(|(stamp, probe, _)| {
                self.physics
                    .as_ref()
                    .is_some_and(|physics| physics.batch_stamp() == *stamp)
                    && self.crouch_probe_input(conn, players) == Some(*probe)
            });
            self.update_motor(
                conn,
                players,
                world,
                server,
                dt,
                now,
                trace && motor_trace_player(conn),
                cached,
                solved.remove(&conn),
                &mut accepted_sweeps,
            );
        }
        if observe_sweeps && let Some(executor) = preparation {
            executor.observe_motor_sweeps(accepted_sweeps);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn update_motor(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        dt: f32,
        now: f64,
        trace: bool,
        prepared_crouch: Option<(BatchStamp, CrouchProbe, Option<f32>)>,
        prepared_solve: Option<(QueryOwner, BatchStamp, MotorSolveInput, MotorSolveOutput)>,
        accepted_sweeps: &mut usize,
    ) {
        let Some(role) = self.roles.get(&conn).map(|r| r.role) else {
            return;
        };
        let Some(stats) = self.spawnpoints.stats(role as i32) else {
            return;
        };
        // FpcScaleController: the hub's localScale scales the CharacterController's world
        // radius and height (Unity applies lossyScale to both).
        let scale = self.scale(conn);
        let radius = stats.radius * scale[0].max(scale[2]);
        let height = stats.height * scale[1];
        let role_started_at = self.role_started_at.get(&conn).copied().unwrap_or(now);
        let active_time = now - role_started_at;
        let scp1853_immune =
            crate::scp1853::heavy_item_immune(self.effects.intensity(conn, Status::Scp1853));
        // `Inventory.RefreshModifiers`: body armor and the equipped item. `BodyArmor`'s
        // modifiers are inactive while `IHeavyItemPenaltyImmunity.IsImmune` holds (SCP-1853).
        let (armor_use, armor_speed) = if scp1853_immune {
            (1.0, 1.0)
        } else {
            self.inventories
                .as_ref()
                .and_then(|i| i.armor_mobility(conn))
                .map_or((1.0, 1.0), |a| a.multipliers(self.team_of(conn) as u8))
        };
        let cam_forward = self
            .roles
            .get(&conn)
            .map_or([0.0, 0.0, 1.0], |r| self.camera(conn, r).forward());
        let item_mobility = self
            .inventories
            .as_ref()
            .map_or_else(Default::default, |i| i.equipped_mobility(conn, cam_forward));
        let inv_stamina_mod = armor_use * item_mobility.stamina_usage_multiplier;
        let inv_speed_mult = armor_speed * item_mobility.movement_speed_multiplier;
        let inv_speed_limit = item_mobility.movement_speed_limit;
        let inv_sprint_mult = item_mobility.sprint_speed_multiplier;
        // Inventory.UpdateMovementModifiers runs for every IInventoryRole (humans and SCP-3114).
        if (is_human(role) || role == crate::roles::role::SCP_3114)
            && let Some(handle) = players.get(conn)
            && let Some(object) = world.get_mut(handle.net_id)
        {
            let _ = players.factory.set(
                object,
                "InventorySystem.Inventory",
                "_syncStaminaModifier",
                serde_json::json!(inv_stamina_mod),
            );
            let _ = players.factory.set(
                object,
                "InventorySystem.Inventory",
                "_syncMovementMultiplier",
                serde_json::json!(inv_speed_mult),
            );
            let _ = players.factory.set(
                object,
                "InventorySystem.Inventory",
                "_syncMovementLimiter",
                serde_json::json!(inv_speed_limit),
            );
            let _ = players.factory.set(
                object,
                "InventorySystem.Inventory",
                "_syncSprintMultiplier",
                serde_json::json!(inv_sprint_mult),
            );
        }
        let mut status_mobility = self.effects.mobility(
            conn,
            self.simulation_now,
            players.factory.disabled_speed_multiplier,
        );
        // `Exhausted.StaminaRegenMultiplier`: zero at 0.5 stamina or above, else 0.5.
        if self
            .effects
            .active(conn, Status::Exhausted, self.simulation_now)
        {
            let stamina = self.motors.get(&conn).map_or(1.0, |m| m.stamina());
            status_mobility.stamina_regen_multiplier *= if stamina < 0.5 { 0.5 } else { 0.0 };
        }
        // `FpcJumpController.Jump` multiplies every `IJumpModifierEffect` (`Lightweight` and
        // `HeavyFooted` on 14.2.9).
        let effect_jump = self.effects.jump_multiplier(conn, self.simulation_now);
        let cold_speed = self.cold_movement_modifier(conn);
        let cola_speed = self.cola_speed_multiplier(conn, players);
        let scp173 = self
            .scp173
            .get(&conn)
            .map(|s| (s.is_observed(), s.breakneck_active()));
        // Scp3114MovementModule: the disguised speeds are the stolen human role's, and the
        // skeleton drains stamina (at 1.8x) like a human.
        let scp3114_speeds = self.scp3114_speeds(conn);
        let scp3114_stamina = self.scp3114_stamina_multiplier(conn);
        let scp953_speeds = self.scp953_speeds(conn);
        let scp953_stamina = self.scp953_stamina_multiplier(conn);
        let scp1507_boost = self.scp1507_speed_boost(conn);
        // FpcMotor movement locks: the strangle attacker and its victim cannot move.
        let strangle_locked = self.scp3114_state(conn).is_some_and(|s| s.target.is_some())
            || self.scp3114_strangle_victim(conn);
        // `Scp049MovementModule`: the sprint speed while a sense target is held.
        let scp049_sense = self.scp049.get(&conn).is_some_and(|s| s.sense_active());
        // `ZombieMovementModule`: the bloodlust-adjusted speed.
        let zombie_speed = self.scp0492.get(&conn).map(|s| s.speed());
        // `Scp096MovementModule`: the rage/charge speed.
        let scp096_speed = self.scp096.get(&conn).map(|s| s.speed());
        let scp096_locked = self.scp096.get(&conn).is_some_and(|s| s.movement_locked());
        // `Scp106MovementModule`: the stalk/slowdown/boost speed.
        let scp106_speed = self.scp106.get(&conn).map(|s| s.speed());
        let scp106_locked = self
            .scp106
            .get(&conn)
            .is_some_and(|s| s.during_animation(now));
        let mut scp939_jump = None;
        if role == crate::roles::role::SCP_939 {
            let wants_grounded_jump = self
                .motors
                .get(&conn)
                .is_some_and(|motor| motor.vertical.grounded && motor.vertical.wants_jump);
            let role_state = self.roles.get(&conn).copied();
            let camera = role_state.map(|r| self.camera(conn, &r));
            let yaw = role_state.map(|r| self.view_yaw(conn, r.yaw));
            if wants_grounded_jump
                && let (Some(p), Some(state), Some(role_state), Some(camera), Some(yaw)) = (
                    self.scp939_params.as_ref(),
                    self.scp939.get_mut(&conn),
                    role_state,
                    camera,
                    yaw,
                )
                && let Some((speed, action)) =
                    state.start_grounded_lunge(p, yaw, camera.pitch, role_state.position)
            {
                scp939_jump = Some(speed);
                if let crate::scp939::Action::Rpc { index, payload, to } = action {
                    self.send_subroutine(conn, index, payload, &to, players, server, now);
                }
            }
            if wants_grounded_jump
                && scp939_jump.is_none()
                && self
                    .scp939
                    .get(&conn)
                    .is_some_and(|state| state.focus_state > 0.0 || state.cloud_target)
            {
                scp939_jump = Some(0.0);
            }
        }
        // `Scp953Motor.UpdateGrounded`: jump input (or the shoot request) at full
        // charge triggers the pounce; jump is suppressed while charging.
        let mut scp953_jump = None;
        let mut scp953_speed_gate = false;
        if role == crate::roles::role::SCP_953 {
            let wants_grounded_jump = self
                .motors
                .get(&conn)
                .is_some_and(|motor| motor.vertical.grounded && motor.vertical.wants_jump);
            let role_state = self.roles.get(&conn).copied();
            let camera = role_state.map(|r| self.camera(conn, &r));
            if let (Some(p), Some(state), Some(camera)) = (
                self.scp953_params.as_ref(),
                self.scp953.get_mut(&conn),
                camera,
            ) {
                let mut actions = Vec::new();
                let trigger = (wants_grounded_jump || state.pounce_requested_flag())
                    && state.pounce_trigger_ready(p, now);
                if trigger {
                    if let Some(speed) =
                        state.try_trigger_pounce(p, camera.pitch, now, &mut actions)
                    {
                        scp953_jump = Some(speed);
                    }
                } else if state.pounce_state == crate::scp953::pounce_state::CHARGING
                    && state.pounce_held_time_value() > 0.0
                {
                    scp953_jump = Some(0.0);
                }
                scp953_speed_gate = state.is_pouncing();
                for a in actions {
                    if let crate::scp953::Action::Rpc { index, payload, to } = a {
                        self.send_subroutine(conn, index, payload, &to, players, server, now);
                    }
                }
            }
        }
        // `Scp939Motor`: the focus/lunge/cloud speed multiplier (applied to the role speed).
        let scp939_speed = self
            .scp939_params
            .as_ref()
            .and_then(|p| self.scp939.get(&conn).map(|s| (p, s)));
        // `RagdollAbilityBase.LockMovement`: resurrecting locks SCP-049 in place, consuming
        // locks SCP-049-2 (`FpcMotor.DesiredMove`'s movementLocked branch).
        let grappled_locked = self
            .scp953
            .values()
            .any(|s| s.grapple_victim() == Some(conn));
        let movement_locked = grappled_locked
            || self
                .scp049
                .get(&conn)
                .is_some_and(|s| s.resurrect_in_progress())
            || self
                .scp0492
                .get(&conn)
                .is_some_and(|s| s.consume_in_progress())
            || scp096_locked
            || scp106_locked
            || strangle_locked;
        let lock_grace = if movement_locked {
            match self.motors.get_mut(&conn) {
                Some(motor) => {
                    // The grace period only starts once (FpcMotor sets _lastOverrideGracePeriod
                    // when it is more than a second behind, which holds for its initial zero).
                    if motor.lock_grace_at == f64::NEG_INFINITY {
                        motor.lock_grace_at = now;
                    }
                    now > motor.lock_grace_at + 0.1
                }
                None => false,
            }
        } else {
            if let Some(motor) = self.motors.get_mut(&conn) {
                motor.lock_grace_at = f64::NEG_INFINITY;
            }
            false
        };
        let player_mask = self.physics.as_ref().and_then(|p| {
            p.layers()
                .index("Player")
                .map(|layer| p.layers().colliding_with(layer))
        });
        let noclip = self.has_admin_flag(conn, super::admin::admin_flag::NOCLIP);
        let noclip_permitted = self.noclip_permitted(conn);
        // `FpcMotor.Position` (`MainModule.Position`) is the server's own continuous pose; the
        // synced `FpcState.position` is a 1/256 m fixed-point copy for the wire. Reading the wire
        // copy back every frame quantizes the server's pose a few millimetres at a time, and a
        // capsule that creeps into a panel starts *inside* it, where a sphere cast ignores the
        // overlap: the player then slides through a closed door. Physics stays on the continuous
        // pose.
        let continuous_position = self
            .roles
            .get(&conn)
            .map(|r| r.position)
            .filter(|p| p.iter().all(|v| v.is_finite()));
        // `FpcStateProcessor.GetMaxHeight`: how tall the capsule can be before it hits a
        // ceiling. Only needed while crouching or standing up.
        let crouch_probe = self.motors.get(&conn).and_then(|motor| {
            let requested = stats.speeds.validate(motor.requested);
            let needed = motor.crouch.percent > 0.0 || requested == movement::CROUCHING;
            let physics = self.physics.as_ref()?;
            let mask = player_mask?;
            if !needed {
                return None;
            }
            let position = continuous_position.or_else(|| {
                self.fpc
                    .get(&conn)
                    .map(|f| self.waypoints.world(&f.position))
            })?;
            let origin = [
                position[0],
                position[1] - (height / 2.0 - radius),
                position[2],
            ];
            let solid = Filter::solid(mask);
            Some(prepared_crouch.map_or_else(
                || {
                    physics
                        .sphere_cast(origin, radius, [0.0, 1.0, 0.0], height, solid)
                        .map_or(height, |h| h.distance + radius)
                },
                |(_, _, hit)| hit.map_or(height, |distance| distance + radius),
            ))
        });
        let gravity = self.gravity(conn);
        // `SLRUSTED_MOTOR_TRACE`: the sweep contact that stopped the move, when there was one.
        // The look is captured before the motor borrows `fpc`: it is the frame the movement input
        // was resolved in, which is the one a wall-turn report needs.
        let trace_look = if trace {
            let yaw = self
                .roles
                .get(&conn)
                .map(|r| self.camera(conn, r).yaw)
                .unwrap_or(0.0);
            self.fpc.get(&conn).map_or((yaw, 0, 0, 0), |f| {
                (yaw, f.rot_h, f.rot_v, f.position.waypoint)
            })
        } else {
            (0.0, 0, 0, 0)
        };
        // `IMovementInputOverride` (the Jailbird charge): computed before the motor borrows.
        let jailbird_override = self.jailbird_movement_override(conn);
        let jailbird_forward = self
            .roles
            .get(&conn)
            .map_or([0.0, 0.0, 1.0], |r| self.camera(conn, r).body_forward());
        let (Some(motor), Some(fpc)) = (self.motors.get_mut(&conn), self.fpc.get_mut(&conn)) else {
            return;
        };
        let requested = stats.speeds.validate(motor.requested);
        let stamina_sprinting_disabled = item_mobility.sprinting_disabled
            || status_mobility.sprinting_disabled
            || strangle_locked;
        fpc.movement_state = motor.stamina.update_with_regen(
            requested,
            dt,
            active_time,
            inv_stamina_mod
                * status_mobility.stamina_usage_multiplier
                * scp3114_stamina
                * scp953_stamina,
            status_mobility.stamina_regen_multiplier,
            stamina_sprinting_disabled,
            now,
        );
        let stamina = motor.stamina.synced();
        let stamina_changed = stamina != motor.sent_stamina;
        motor.sent_stamina = stamina;
        // FpcStateProcessor.UpdateMovementState: lower or raise the capsule before moving.
        // The crouch lerp runs in local (unscaled) units; the world capsule scales after.
        let crouch_height = stats.height * stats.crouch_height_ratio;
        motor.crouch.update(
            requested == movement::CROUCHING,
            stats.speeds.crouch,
            stats.height,
            crouch_height,
            dt,
            || crouch_probe.map_or(stats.height, |h| h / scale[1]),
        );
        let (capsule_height, capsule_center) = motor.crouch.capsule(stats.height, crouch_height);
        let capsule_height = capsule_height * scale[1];
        let capsule_center = capsule_center * scale[1];

        if scp173.is_some_and(|(observed, _)| !observed) {
            motor.free_at = now;
        }
        // `VelocityForState` applies the sprint modifier before blending into crouch speed.
        let mut speeds = scp3114_speeds.or(scp953_speeds).unwrap_or(stats.speeds);
        // Scp1507MovementModule: the swarm boost raises walk/sprint/crouch together.
        if scp1507_boost > 0.0 {
            speeds.walk += scp1507_boost;
            speeds.sprint += scp1507_boost;
            speeds.crouch += scp1507_boost;
        }
        speeds.sprint *= inv_sprint_mult;
        let (role_speed, jump_speed) = role_speed(
            role,
            &speeds,
            fpc.movement_state,
            scp173.map(|(observed, breakneck)| (observed, breakneck, now - motor.free_at)),
            motor.crouch.percent,
        );
        // Scp1507MovementModule sets one speed for every state.
        let role_speed = if crate::roles::is_flamingo(role) {
            speeds.walk
        } else if role == crate::roles::role::SCP_049 && scp049_sense {
            speeds.sprint
        } else if role == crate::roles::role::SCP_049_2 {
            zombie_speed.unwrap_or(role_speed)
        } else if role == crate::roles::role::SCP_096 {
            scp096_speed.unwrap_or(role_speed)
        } else if role == crate::roles::role::SCP_106 {
            scp106_speed.unwrap_or(role_speed)
        } else if role == crate::roles::role::SCP_939 {
            scp939_speed.map_or(role_speed, |(p, s)| s.speed(p, role_speed, now))
        } else if role == crate::roles::role::SCP_953 {
            match (self.scp953_params.as_ref(), self.scp953.get(&conn)) {
                (Some(p), Some(s)) if s.is_pouncing() => s.pounce_forward_speed(p),
                (Some(p), Some(s)) => role_speed * s.speed_modifiers(p, now).0,
                _ => role_speed,
            }
        } else {
            role_speed
        };
        let role_speed = role_speed
            * inv_speed_mult
            * status_mobility.movement_speed_multiplier
            * cold_speed
            * cola_speed;
        let scp953_limit = if role == crate::roles::role::SCP_953 {
            self.scp953_params
                .as_ref()
                .and_then(|p| self.scp953.get(&conn).map(|s| s.speed_modifiers(p, now).1))
                .unwrap_or(f32::MAX)
        } else {
            f32::MAX
        };
        let _ = scp953_speed_gate;
        let max_horiz_speed = if lock_grace || strangle_locked {
            0.0
        } else {
            role_speed.min(
                inv_speed_limit
                    .min(status_mobility.movement_speed_limit)
                    .min(scp953_limit),
            )
        };
        let jump_speed = scp939_jump.or(scp953_jump).unwrap_or(jump_speed) * effect_jump;
        let mut contact: Option<(Vec3, u32, usize, String)> = None;
        let start = continuous_position.unwrap_or_else(|| self.waypoints.world(&fpc.position));
        let was_grounded = fpc.grounded;
        let mut position = start;
        let mut rejected = false;
        let mut landing = None;
        if noclip {
            // `FpcNoclip.UpdateNoclip`: the server's copy lerps straight to the received
            // position, with no collision and no gravity.
            if let Some(received) = motor.received {
                let target = self.waypoints.world(&received);
                let delta = [
                    target[0] - position[0],
                    target[1] - position[1],
                    target[2] - position[2],
                ];
                let t = if delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2] > 25.0 {
                    1.0
                } else {
                    (16.0 * dt).min(1.0)
                };
                position = [
                    position[0] + delta[0] * t,
                    position[1] + delta[1] * t,
                    position[2] + delta[2] * t,
                ];
            }
            motor.update_noclip(now);
        } else if let (Some(physics), Some(mask)) = (&self.physics, player_mask) {
            let capsule = Capsule {
                radius,
                height: capsule_height,
                step_offset: stats.step_offset,
                skin_width: stats.skin_width,
            };
            let received_target = motor
                .received
                .map(|received| self.waypoints.world(&received));
            // `FpcMotor.DesiredMove`: after authorized Noclip, rebase to the received position
            // for the original 2.5 s window, then still run gravity and collision below. A
            // revoked permission ends this privilege immediately; unknown waypoints never enter it.
            let recent_target = motor.received.and_then(|received| {
                (motor.recently_noclipped(now, noclip_permitted)
                    && self.waypoints.has(received.waypoint))
                .then(|| self.waypoints.world(&received))
                .filter(|target| target.iter().all(|coordinate| coordinate.is_finite()))
            });
            let solve_start = recent_target.unwrap_or(start);
            let target = if recent_target.is_some() {
                None
            } else if lock_grace {
                // FpcMotor.DesiredMove holds position and overrides drift without a cooldown.
                rejected = received_target.is_some_and(|target| {
                    crate::geometry::length(crate::geometry::sub(target, position)) >= 0.1
                });
                None
            } else {
                received_target.map(|target| {
                    if jailbird_override {
                        let reach = max_horiz_speed * dt;
                        [
                            position[0] + jailbird_forward[0] * reach,
                            target[1],
                            position[2] + jailbird_forward[2] * reach,
                        ]
                    } else {
                        target
                    }
                })
            };
            let input = MotorSolveInput {
                position_epoch: motor.position_epoch,
                player_incarnation: prepared_solve
                    .as_ref()
                    .and_then(|_| self.player_meta.incarnation(conn)),
                start: solve_start,
                target,
                capsule,
                center: capsule_center,
                max_speed: max_horiz_speed,
                jump_speed,
                slope_limit: stats.slope_limit,
                gravity,
                dt,
                vertical: motor.vertical,
                mask,
            };
            let cached = prepared_solve.filter(|(owner, stamp, prepared, _)| {
                !trace
                    && !lock_grace
                    && !jailbird_override
                    && matching_motor_result(
                        *owner,
                        *stamp,
                        *prepared,
                        players
                            .get(conn)
                            .map(|p| QueryOwner::new(p.net_id, p.player_id as u32)),
                        physics.batch_stamp(),
                        input,
                    )
            });
            let solved = if let Some((_, _, _, result)) = cached {
                *accepted_sweeps += 1;
                result
            } else {
                solve_motor(physics, input, |hit| {
                    if trace {
                        let path = physics
                            .instance(hit.instance)
                            .map(|instance| instance.path.clone())
                            .unwrap_or_default();
                        contact = Some((hit.normal, hit.group, hit.instance, path));
                    }
                })
            };
            if solved.follow == Follow::Rejected {
                if trace && let (Some(target), Some(received)) = (target, motor.received) {
                    let dx = target[0] - start[0];
                    let dz = target[2] - start[2];
                    let rise = target[1] - start[1];
                    let limit = jump_speed.max(input.vertical.speed_for(rise));
                    eprintln!(
                        "motor trace conn={conn} now={now:.3} reject client={target:?} server={start:?} \
                         horiz={:.3} rise={rise:.3} speed_limit={max_horiz_speed:.3} \
                         vertical_limit={limit:.3} waypoint={}",
                        (dx * dx + dz * dz).sqrt(),
                        received.waypoint
                    );
                }
                if motor.override_ready(now) {
                    motor.override_cooldown.trigger(now);
                    rejected = true;
                }
            }
            position = solved.position;
            motor.vertical = solved.vertical;
            fpc.grounded = motor.vertical.grounded;
            landing = solved
                .landed
                .zip(stats.fall_damage)
                .and_then(|(speed, fall)| fall.on_landing(speed, now - motor.immunity_since));
        } else if lock_grace {
            // `FpcMotor.DesiredMove` while movement-locked: the server's position holds and a
            // client that drifted 0.1 m away is overridden back to it.
            if let Some(received) = motor.received {
                let target = self.waypoints.world(&received);
                if crate::geometry::length(crate::geometry::sub(target, position)) >= 0.1 {
                    rejected = true;
                }
            }
        } else {
            // Without a collision world the client's position is taken as is.
            if let Some(received) = motor.received {
                position = self.waypoints.world(&received);
            }
        }
        // Capture what the trace needs before the mutable borrows end. With tracing off none
        // of the waypoint scans run; the same values are only read inside `if trace` branches.
        let waypoints = &self.waypoints;
        let MotorTraceCapture {
            client_world,
            received_waypoint,
            delta,
        } = MotorTraceCapture::capture(trace, motor.received, position, |r| waypoints.world(&r));
        let accepted_waypoint = fpc.position.waypoint;
        let grounded = fpc.grounded;
        let moved = position != start;
        motor.record_frame_velocity(start, position, dt);
        // A stopped player outside their old cabin is no longer a passenger.
        if moved
            || self
                .waypoints
                .cabin_contains(fpc.position.waypoint, position)
                == Some(false)
        {
            fpc.position = match motor.received {
                Some(r)
                    if self.waypoints.world(&r) == position
                        && self.waypoints.cabin_contains(r.waypoint, position) != Some(false) =>
                {
                    r
                }
                _ => self.waypoints.relative(position),
            };
        }
        let relative = fpc.position;
        let movement_state = fpc.movement_state;
        let vertical_velocity = motor.vertical.velocity;
        if rejected {
            motor.correct_received_position(relative, now);
        }

        if moved {
            if let Some(r) = self.roles.get_mut(&conn) {
                r.position = position;
            }
            self.record_position(conn, position, now);
        }
        if dt > 0.0
            && (moved || was_grounded != grounded || crate::roles::is_flamingo(role))
            && let Some(player) = players.get(conn)
        {
            self.runtime
                .physics_events
                .movement
                .push(crate::physics_events::MovementEvent {
                    connection: conn,
                    net_id: player.net_id,
                    role,
                    role_started_at,
                    network_time: now,
                    simulation_time: self.simulation_now,
                    simulation_dt: dt,
                    from: start,
                    to: position,
                    movement_state,
                    max_horizontal_speed: max_horiz_speed,
                    was_grounded,
                    grounded,
                    noclip,
                });
        }
        if rejected {
            if trace {
                eprintln!(
                    "motor trace conn={conn} now={now:.3} override at {relative:?} \
                     yaw={:.2} rotH={} rotV={} recv_wp={:?} accepted_wp={} delta=({:.3},{:.3},{:.3})",
                    trace_look.0,
                    trace_look.1,
                    trace_look.2,
                    received_waypoint,
                    accepted_waypoint,
                    delta[0],
                    delta[1],
                    delta[2]
                );
            }
            self.send_position_override(conn, relative, server, now);
        }
        // Log only when something changed: a new sweep contact, or the divergence crossing a
        // 0.25 m bucket. Near-identical frames stay silent (no per-tick spam).
        if trace && (contact.is_some() || moved) {
            let divergence = client_world
                .map(|_| (delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2]).sqrt());
            let contact_instance = contact.as_ref().map(|(_, _, instance, _)| *instance);
            let bucket = divergence.map_or(0, |d| (d / 0.25) as u32);
            let signature = (contact_instance, bucket);
            let last = self.motor_trace_last.get(&conn).copied();
            let significant = contact.is_some() || divergence.is_some_and(|d| d > 0.05);
            if significant && last != Some(signature) {
                self.motor_trace_last.insert(conn, signature);
                eprintln!(
                    "motor trace conn={conn} now={now:.3} server={position:?} client={client_world:?} \
                     divergence={divergence:?} delta=({:.3},{:.3},{:.3}) yaw={:.2} rotH={} rotV={} \
                     recv_wp={:?} accepted_wp={} grounded={grounded} noclip={noclip} requested={requested} movement={} dt={dt:.6} speed={max_horiz_speed:.3} vertical_velocity={:.3} contact={contact:?}",
                    delta[0],
                    delta[1],
                    delta[2],
                    trace_look.0,
                    trace_look.1,
                    trace_look.2,
                    received_waypoint,
                    accepted_waypoint,
                    movement_state,
                    vertical_velocity,
                );
            }
        }
        if stamina_changed && let Some(target) = players.get(conn) {
            let stat = StatValues {
                sync_id: STAMINA_SYNC_ID,
                mode: stamina_mode_for_role(role),
                current: vec![stamina],
                max: Vec::new(),
            };
            self.send_current_stat(conn, target.net_id, &stat, server, now);
        }
        let mut capsule_position = position;
        capsule_position[1] -= capsule_center;
        let pit_contacts =
            self.physics
                .as_ref()
                .zip(player_mask)
                .map_or_else(Vec::new, |(physics, mask)| {
                    physics.pit_killer_contacts(capsule_position, radius, capsule_height, mask)
                });
        if self.update_pit_death(
            conn,
            pit_contacts,
            active_time,
            grounded,
            players,
            world,
            server,
            now,
        ) {
            return;
        }
        if let Some(damage) = landing {
            self.fall_damage(conn, damage, role, relative, players, world, server, now);
        }
    }

    /// `FpcMotor.ServerProcessFall`: the damage, then `FpcFallDamageMessage` to everyone when
    /// it was dealt.
    #[allow(clippy::too_many_arguments)]
    fn fall_damage(
        &mut self,
        conn: ConnectionId,
        damage: f32,
        role: i8,
        position: RelativePosition,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let handler = DamageHandler::universal(damage, translation::FALLDOWN);
        let (outcome, _) = self.deal_damage(conn, handler, None, players, world, server, now);
        if outcome == Outcome::Nothing {
            return;
        }
        let Some(handle) = players.get(conn) else {
            return;
        };
        let alive = self.roles.get(&conn).is_some_and(|r| r.is_alive());
        let mut w = NetworkWriter::new();
        write_fall_damage(&mut w, alive.then_some(handle.player_id), position, role);
        let packet = pack(message_id(FALL_DAMAGE_MESSAGE), w.as_bytes());
        for &receiver in &self.order {
            if receiver != HOST_CONNECTION {
                server.send_packed(receiver, &packet, RELIABLE, now);
            }
        }
    }

    /// `FirstPersonMovementModule.ServerOverrideRotation`: zeroes the victim's look angles
    /// (`TryOverrideRotation(Vector3.zero)`) and sends the `FpcRotationOverrideMessage`.
    pub(super) fn rotation_override(
        &mut self,
        conn: ConnectionId,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if let Some(fpc) = self.fpc.get_mut(&conn) {
            fpc.rot_h = 0;
            fpc.rot_v = 0;
        }
        let mut w = NetworkWriter::new();
        w.write_vector2([0.0; 2]);
        server.send_packed(
            conn,
            &pack(self.network.rotation_override_id, w.as_bytes()),
            RELIABLE,
            now,
        );
    }

    /// `FirstPersonMovementModule.ServerOverridePosition`.
    pub(super) fn send_position_override(
        &self,
        conn: ConnectionId,
        position: RelativePosition,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let mut w = NetworkWriter::new();
        position.write(&mut w);
        server.send_packed(
            conn,
            &pack(self.network.position_override_id, w.as_bytes()),
            RELIABLE,
            now,
        );
    }
}

/// `FpcFallDamageMessage.Write`: the living player, or (after a deadly fall) no player, the
/// position and the role it had.
fn write_fall_damage(
    w: &mut NetworkWriter,
    alive_player: Option<i32>,
    position: RelativePosition,
    role: i8,
) {
    match alive_player {
        Some(id) => crate::fpc::write_player_id(w, id),
        None => {
            crate::fpc::write_player_id(w, 0);
            position.write(w);
            w.write_i8(role);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_walkable_ramp_does_not_hide_a_low_wall() {
        use sl_physics::math::Affine;
        use sl_physics::{Layers, PhysicsWorld, Shape, TriangleMesh};

        let mesh = TriangleMesh::new(
            vec![
                [0.0, 0.35, -2.0],
                [0.0, 0.35, 2.0],
                [1.0, 0.60, 2.0],
                [1.0, 0.60, -2.0],
                [0.75, 0.0, -2.0],
                [0.75, 0.0, 2.0],
                [0.75, 1.1, 2.0],
                [0.75, 1.1, -2.0],
                // A second wall behind the first: its farther cast hit must not mask
                // an opposing overlap with the first wall.
                [0.95, 0.0, -2.0],
                [0.95, 0.0, 2.0],
                [0.95, 1.1, 2.0],
                [0.95, 1.1, -2.0],
            ],
            vec![
                [0, 1, 2],
                [0, 2, 3],
                [4, 5, 6],
                [4, 6, 7],
                [8, 9, 10],
                [8, 10, 11],
            ],
        );
        let physics = PhysicsWorld::new(
            Layers {
                names: vec!["Player".into()],
                collision_matrix: vec![1],
            },
            vec![mesh],
            vec![(Shape::Mesh(0), Affine::IDENTITY, 0, false, 0, 0)],
        );
        let input = MotorSolveInput {
            position_epoch: 0,
            player_incarnation: None,
            start: [0.0, 1.0, 0.0],
            target: Some([0.75, 1.0, 0.0]),
            capsule: Capsule {
                radius: 0.3,
                height: 1.8,
                step_offset: 0.3,
                skin_width: 0.03,
            },
            center: 0.0,
            max_speed: 4.0,
            jump_speed: 5.0,
            slope_limit: 45.0,
            gravity: [0.0, -9.81, 0.0],
            dt: 0.2,
            vertical: Vertical::default(),
            mask: 1,
        };
        let solve = |start: [f32; 3], target: [f32; 3]| {
            let mut input = input;
            input.start = start;
            input.target = Some(target);
            let output = solve_motor(&physics, input, |_| {});
            match output.follow {
                Follow::Moved(position) => position,
                Follow::Rejected => panic!("the motor rejected a reachable target"),
            }
        };
        let position = solve(input.start, [0.75, 1.0, 0.0]);
        assert!((position[0] - 0.42).abs() < 1e-4, "{position:?}");

        // Starting overlapped with the low wall: retreat and sliding along it move
        // freely, motion into it (also diagonally) does not advance past the start
        // and is not masked by the farther wall behind it. At this height the low
        // sphere is clear of the ramp, so the wall is the deepest overlap.
        let overlapped = [0.5, 1.2, 0.0];
        let retreated = solve(overlapped, [-0.5, 1.2, 0.0]);
        assert!(
            retreated[0] < 0.4,
            "retreat from an overlap sticks: {retreated:?}"
        );
        let slid = solve(overlapped, [0.5, 1.2, 1.0]);
        assert!(
            slid[2] > 0.4,
            "tangential slide from an overlap sticks: {slid:?}"
        );
        let diagonal = solve(overlapped, [1.5, 1.2, 1.0]);
        assert!(
            diagonal[0] <= overlapped[0] + 1e-4 && diagonal[2] > 0.4,
            "diagonal into an overlap must slide without entering: {diagonal:?}"
        );

        // At the original height the low sphere also overlaps the ramp, deeper
        // than the wall; the walkable ramp must not hide the wall overlap.
        let floored = solve([0.5, 1.0, 0.0], [1.5, 1.0, 0.0]);
        assert!(
            floored[0] <= 0.5 + 1e-4,
            "deeper ramp hid the wall overlap: {floored:?}"
        );
    }

    #[test]
    fn a_crouched_horizontal_sweep_clears_an_overhang_at_capsule_height() {
        use sl_physics::{Layers, PhysicsWorld, Shape, math::Affine};

        let roof = Affine([
            [0.5, 0.0, 0.0, 0.85],
            [0.0, 0.4, 0.0, 1.35],
            [0.0, 0.0, 2.0, 0.0],
        ]);
        let physics = PhysicsWorld::new(
            Layers {
                names: vec!["Player".into()],
                collision_matrix: vec![1],
            },
            Vec::new(),
            vec![(Shape::Box, roof, 0, false, 0, 0)],
        );
        let input = MotorSolveInput {
            position_epoch: 0,
            player_incarnation: None,
            start: [0.0, 0.9, 0.0],
            target: Some([1.0, 0.9, 0.0]),
            capsule: Capsule {
                radius: 0.3,
                height: 1.0,
                step_offset: 0.3,
                skin_width: 0.03,
            },
            center: 0.4,
            max_speed: 4.0,
            jump_speed: 5.0,
            slope_limit: 45.0,
            gravity: [0.0; 3],
            dt: 0.25,
            vertical: Vertical::default(),
            mask: 1,
        };
        assert_eq!(
            solve_motor(&physics, input, |_| {}).position,
            [1.0, 0.9, 0.0]
        );
    }

    #[test]
    fn horizontal_progress_is_projected_onto_the_walkable_slope() {
        use sl_physics::{Layers, PhysicsWorld, Shape, TriangleMesh, math::Affine};

        let ramp = TriangleMesh::new(
            vec![
                [-3.0, -1.5, -2.0],
                [-3.0, -1.5, 2.0],
                [3.0, 1.5, 2.0],
                [3.0, 1.5, -2.0],
            ],
            vec![[0, 1, 2], [0, 2, 3]],
        );
        let physics = PhysicsWorld::new(
            Layers {
                names: vec!["Player".into()],
                collision_matrix: vec![1],
            },
            vec![ramp],
            vec![(Shape::Mesh(0), Affine::IDENTITY, 0, false, 0, 0)],
        );
        let input = MotorSolveInput {
            position_epoch: 0,
            player_incarnation: None,
            start: [0.0, 0.95, 0.0],
            target: Some([2.0, 0.95, 0.0]),
            capsule: Capsule {
                radius: 0.3,
                height: 1.8,
                step_offset: 0.3,
                skin_width: 0.03,
            },
            center: 0.0,
            max_speed: 4.0,
            jump_speed: 5.0,
            slope_limit: 45.0,
            gravity: [0.0; 3],
            dt: 0.25,
            vertical: Vertical::default(),
            mask: 1,
        };
        let output = solve_motor(&physics, input, |_| {});
        let horizontal = 1.0 / 1.25_f32.sqrt();
        assert!(
            (output.position[0] - horizontal).abs() < 1e-5,
            "{:?}",
            output.position
        );
    }

    #[test]
    fn speculative_motor_solves_match_original_collision_path() {
        use sl_physics::math::Affine;
        use sl_physics::{Layers, PhysicsWorld, Shape};
        let physics = PhysicsWorld::new(
            Layers {
                names: vec!["Player".into()],
                collision_matrix: vec![1],
            },
            Vec::new(),
            vec![
                (
                    Shape::Box,
                    Affine::from_pose([0.0, -0.5, 0.0], [0.0, 0.0, 0.0, 1.0])
                        .then(&Affine::scaling([20.0, 1.0, 20.0])),
                    0,
                    false,
                    0,
                    0,
                ),
                (
                    Shape::Box,
                    Affine::from_pose([1.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0])
                        .then(&Affine::scaling([0.2, 2.0, 3.0])),
                    0,
                    false,
                    0,
                    0,
                ),
            ],
        );
        for target in [[0.5, 1.0, 0.0], [3.0, 1.0, 0.0], [0.0, 1.0, 8.0]] {
            let input = MotorSolveInput {
                position_epoch: 0,
                player_incarnation: None,
                start: [0.0, 1.0, 0.0],
                target: Some(target),
                capsule: Capsule {
                    radius: 0.3,
                    height: 1.8,
                    step_offset: 0.3,
                    skin_width: 0.03,
                },
                center: 0.0,
                max_speed: 4.0,
                jump_speed: 5.0,
                slope_limit: 45.0,
                gravity: [0.0, -9.81, 0.0],
                dt: 0.2,
                vertical: Vertical::default(),
                mask: 1,
            };
            let mut job = MotorSolveJob {
                conn: 1,
                owner: QueryOwner::new(1, 1),
                stamp: physics.batch_stamp(),
                physics: &physics,
                input,
                output: None,
            };
            job.solve();
            let actual = job.output.unwrap();
            let rise = target[1] - input.start[1];
            let step = input.capsule.step_offset(rise, input.jump_speed);
            let expected_follow = follow(
                input.start,
                target,
                input.max_speed,
                input.jump_speed.max(input.vertical.speed_for(rise)),
                input.dt,
                |from, to| {
                    sweep(
                        from,
                        to,
                        &input.capsule,
                        step,
                        input.slope_limit,
                        |origin, dir, max| {
                            physics
                                .sphere_cast(
                                    origin,
                                    input.capsule.radius,
                                    dir,
                                    max,
                                    Filter::solid(input.mask),
                                )
                                .map(|hit| (hit.distance, hit.normal))
                        },
                    )
                },
            );
            let mut position = match expected_follow {
                Follow::Moved(p) => p,
                Follow::Rejected => input.start,
            };
            let mut vertical = input.vertical;
            position[1] -= input.center;
            let step = vertical.step(
                position,
                &input.capsule,
                step,
                input.jump_speed,
                input.gravity,
                input.dt,
                |origin, dir, max| {
                    physics
                        .sphere_cast(
                            origin,
                            input.capsule.radius,
                            [0.0, dir, 0.0],
                            max,
                            Filter::solid(input.mask),
                        )
                        .map(|h| h.distance)
                },
            );
            position[1] = step.y + input.center;
            assert_eq!(
                actual,
                MotorSolveOutput {
                    follow: expected_follow,
                    position,
                    vertical,
                    landed: step.landed
                }
            );
            let owner = QueryOwner::new(1, 1);
            let stamp = physics.batch_stamp();
            assert!(matching_motor_result(
                owner,
                stamp,
                input,
                Some(owner),
                stamp,
                input
            ));
            let mut changed = input;
            changed.gravity[1] -= 1.0;
            assert!(!matching_motor_result(
                owner,
                stamp,
                input,
                Some(owner),
                stamp,
                changed
            ));
            assert!(!matching_motor_result(
                owner,
                stamp,
                input,
                Some(QueryOwner::new(1, 2)),
                stamp,
                input
            ));
            let stale = BatchStamp::new(stamp.world_id, stamp.revision + 1);
            assert!(!matching_motor_result(
                owner,
                stamp,
                input,
                Some(owner),
                stale,
                input
            ));
        }
    }

    #[test]
    fn crouch_clearance_batch_matches_direct_sphere_cast() {
        use sl_physics::math::Affine;
        use sl_physics::query_batch::{QueryBatch, SequentialExecutor};
        use sl_physics::{Layers, PhysicsWorld, Shape};

        let physics = PhysicsWorld::new(
            Layers {
                names: vec!["Player".into()],
                collision_matrix: vec![1],
            },
            Vec::new(),
            vec![
                (
                    Shape::Box,
                    Affine::from_pose([0.0, 2.0, 0.0], [0.0, 0.0, 0.0, 1.0])
                        .then(&Affine::scaling([2.0, 0.2, 2.0])),
                    0,
                    false,
                    0,
                    0,
                ),
                (
                    Shape::Box,
                    Affine::from_pose([3.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0])
                        .then(&Affine::scaling([2.0, 0.2, 2.0])),
                    0,
                    true,
                    0,
                    0,
                ),
            ],
        );
        let origins = [[0.0, 0.0, 0.0], [3.0, 0.0, 0.0], [6.0, 0.0, 0.0]];
        let queries: Vec<_> = origins
            .iter()
            .enumerate()
            .map(|(i, origin)| IndexedQuery {
                owner: QueryOwner::new(i as u32, 1),
                query: Query::SphereCast {
                    origin: *origin,
                    radius: 0.3,
                    dir: [0.0, 1.0, 0.0],
                    max: 3.0,
                    filter: Filter::solid(1),
                },
            })
            .collect();
        let batch = QueryBatch::new(QueryView::new(&physics), &SequentialExecutor)
            .run_indexed(&queries)
            .unwrap();
        let results = batch
            .commit_indexed(&physics, |_| true, |results| results)
            .unwrap();
        for (origin, result) in origins.into_iter().zip(results) {
            let QueryResult::Hit(hit) = result.result else {
                panic!("expected sphere cast")
            };
            assert_eq!(
                hit.map(|hit| hit.distance),
                physics
                    .sphere_cast(origin, 0.3, [0.0, 1.0, 0.0], 3.0, Filter::solid(1))
                    .map(|hit| hit.distance)
            );
        }
    }

    #[test]
    fn fall_damage_message_names_the_living_player_or_the_place() {
        let mut w = NetworkWriter::new();
        write_fall_damage(&mut w, Some(3), RelativePosition::NONE, 1);
        assert_eq!(w.as_bytes(), &[3]);
        let mut w = NetworkWriter::new();
        let at = RelativePosition {
            waypoint: 40,
            x: 1,
            y: 2,
            z: 3,
            out_of_range: false,
        };
        write_fall_damage(&mut w, None, at, 1);
        let mut expected = NetworkWriter::new();
        expected.write_u8(0);
        at.write(&mut expected);
        expected.write_i8(1);
        assert_eq!(w.as_bytes(), expected.as_bytes());
    }

    #[test]
    fn trace_capture_avoids_waypoint_lookup_unless_tracing() {
        let received = RelativePosition {
            waypoint: 7,
            x: 1,
            y: 2,
            z: 3,
            out_of_range: false,
        };
        let mut calls = 0;
        let off = MotorTraceCapture::capture(false, Some(received), [10.0, 12.0, 14.0], |r| {
            calls += 1;
            [r.x as f32, r.y as f32, r.z as f32]
        });
        assert_eq!(calls, 0);
        assert_eq!(off, MotorTraceCapture::default());

        let on = MotorTraceCapture::capture(true, Some(received), [10.0, 12.0, 14.0], |r| {
            calls += 1;
            [r.x as f32, r.y as f32, r.z as f32]
        });
        assert_eq!(calls, 1);
        assert_eq!(on.client_world, Some([1.0, 2.0, 3.0]));
        assert_eq!(on.received_waypoint, Some(7));
        assert_eq!(on.delta, [9.0, 10.0, 11.0]);

        let absent = MotorTraceCapture::capture(true, None, [1.0, 2.0, 3.0], |_| {
            calls += 1;
            [0.0; 3]
        });
        assert_eq!(calls, 1);
        assert_eq!(absent.client_world, None);
        assert_eq!(absent.received_waypoint, None);
        assert_eq!(absent.delta, [0.0; 3]);
    }

    #[test]
    fn teleport_reacquires_ground_at_pivot_and_rejects_prepared_input() {
        use crate::fpc::FpcState;
        use crate::roles::{PlayerRole, role, team};
        use crate::spawnpoints::{HumanRoleData, RoleSpawnpoints};
        use crate::waypoints::Waypoints;
        use serde_json::json;
        use sl_physics::math::Affine;
        use sl_physics::{Layers, PhysicsWorld, Shape};
        use std::sync::Arc;

        let role_data: HumanRoleData = serde_json::from_value(json!({
            "role": role::CLASS_D, "team": team::CLASS_D, "object": "Test model", "active": true,
            "movement": {"script": "HumanMovementModule", "height": 1.8, "radius": 0.3,
                         "skin_width": 0.03, "step_offset": 0.3, "walk_speed": 4.0, "sprint_speed": 6.0}
        }))
        .unwrap();
        let spawns =
            RoleSpawnpoints::new(&[role_data], &Default::default(), &mut rand::thread_rng());
        let schema = Arc::new(
            serde_json::from_value(json!({
                "messages": [], "behaviours": [], "writers": {}, "generated_writers": {}
            }))
            .unwrap(),
        );
        let floor = |position, size| {
            (
                Shape::Box,
                Affine::from_pose(position, [0.0, 0.0, 0.0, 1.0]).then(&Affine::scaling(size)),
                0,
                false,
                0,
                0,
            )
        };
        let physics = PhysicsWorld::new(
            Layers {
                names: vec!["Player".into()],
                collision_matrix: vec![1],
            },
            vec![],
            vec![
                floor([0.0, -0.5, 0.0], [20.0, 1.0, 20.0]),
                floor([4.0, 0.125, 0.0], [2.0, 0.25, 2.0]),
            ],
        );
        let mut session = Session::new(
            Default::default(),
            schema,
            spawns,
            Waypoints::from_net_ids(vec![(100, [0.0; 3])]),
            None,
            2,
        );
        session.waypoints.set_movable(
            7,
            [-4.0, 0.0, 0.0],
            crate::geometry::yaw_rotation(90.0),
            [0.0, 0.9, 0.0],
            [2.0, 4.0, 2.0],
        );
        session.set_physics(physics, &World::new());
        for conn in [1, 2] {
            session.roles.insert(
                conn,
                PlayerRole {
                    role: role::CLASS_D,
                    ..Default::default()
                },
            );
            session.fpc.insert(conn, FpcState::default());
            session
                .motors
                .insert(conn, Motor::new(role::CLASS_D, &Default::default(), 0.0));
        }

        let mut server = MirrorServer::new(Default::default());
        let ground = [0.0, 0.895, 0.0];
        let stair = [4.0, 1.145, 0.0];
        let cabin = [-4.0, 0.895, 0.0];
        let airborne = [0.0, 3.0, 0.0];

        let epoch = session.motors[&1].position_epoch;
        let mut input = MotorSolveInput {
            position_epoch: epoch,
            player_incarnation: Some(session.player_meta.touch(1)),
            start: ground,
            target: None,
            capsule: Capsule {
                radius: 0.3,
                height: 1.8,
                step_offset: 0.3,
                skin_width: 0.03,
            },
            center: 0.0,
            max_speed: 4.0,
            jump_speed: 5.0,
            slope_limit: 45.0,
            gravity: DEFAULT_GRAVITY,
            dt: 1.0 / 60.0,
            vertical: Vertical::default(),
            mask: 1,
        };
        // The previous overwrite reset the grounded flag. Its low cast starts inside the
        // floor, so the mesh query deliberately misses and the motor falls further into it.
        let legacy = solve_motor(session.physics().unwrap(), input, |_| {});
        assert!(legacy.position[1] < ground[1] && !legacy.vertical.grounded);

        assert!(session.teleport(2, ground, &mut server, 1.0));
        let target = session.role(2).unwrap().position;
        assert!(session.teleport(1, target, &mut server, 1.0));
        assert_eq!(session.role(1).unwrap().position, target);
        assert!(session.fpc_state(1).unwrap().grounded);

        let previous = input;
        input.position_epoch = session.motors[&1].position_epoch;
        let stamp = session.physics().unwrap().batch_stamp();
        let owner = QueryOwner::new(1, 1);
        assert!(!matching_motor_result(
            owner,
            stamp,
            previous,
            Some(owner),
            stamp,
            input
        ));
        let newer_incarnation = MotorSolveInput {
            player_incarnation: Some(session.player_meta.touch(1)),
            ..input
        };
        assert!(!matching_motor_result(
            owner,
            stamp,
            input,
            Some(owner),
            stamp,
            newer_incarnation
        ));
        input.vertical = session.motors[&1].vertical;
        let grounded = solve_motor(session.physics().unwrap(), input, |_| {});
        assert!(grounded.vertical.grounded && grounded.position[1] >= ground[1]);

        // A player is never the support collider in the motor query.
        assert!(session.teleport(2, airborne, &mut server, 2.0));
        assert!(session.fpc_state(1).unwrap().grounded);
        assert!(session.teleport(1, stair, &mut server, 2.0));
        assert!(session.fpc_state(1).unwrap().grounded);

        let motor = session.motors.get_mut(&1).unwrap();
        motor.vertical.velocity = -5.0;
        motor.vertical.wants_jump = true;
        assert!(session.teleport(1, airborne, &mut server, 3.0));
        assert!(!session.fpc_state(1).unwrap().grounded);
        assert_eq!(session.motors[&1].vertical.velocity, 0.0);
        assert!(!session.motors[&1].vertical.wants_jump);
        let mut after_override = input;
        after_override.start = airborne;
        after_override.vertical = session.motors[&1].vertical;
        let falling = solve_motor(session.physics().unwrap(), after_override, |_| {});
        assert!(falling.position[1] < airborne[1] && falling.vertical.velocity < 0.0);

        assert!(session.teleport(1, cabin, &mut server, 3.1));
        assert_eq!(session.fpc_state(1).unwrap().position.waypoint, 7);
        assert!(session.fpc_state(1).unwrap().grounded);
        assert_eq!(session.motors[&1].vertical.velocity, 0.0);
        assert!(
            session.view_yaw(1, 0.0).abs() < 0.01
                || (session.view_yaw(1, 0.0) - 360.0).abs() < 0.01
        );
        assert!(session.teleport(1, ground, &mut server, 3.1));
        assert_eq!(session.motors[&1].received(), None);
        assert_eq!(session.role(1).unwrap().position, ground);
        assert!(!session.teleport(1, [f32::NAN, 0.0, 0.0], &mut server, 3.2));
    }

    #[test]
    fn pickup_velocity_uses_the_latest_motor_frame_and_clears_on_stop_or_override() {
        let mut motor = Motor::new(
            crate::roles::role::CLASS_D,
            &StaminaSettings::default(),
            0.0,
        );
        let start = [12.0, 10.0, 2.0];
        let end = [11.96875, 10.0, 2.0];
        motor.record_frame_velocity(start, end, 1.0 / 120.0);
        assert!((motor.frame_velocity()[0] + 3.75).abs() < 1e-6);
        motor.record_frame_velocity(end, end, 1.0 / 120.0);
        assert_eq!(motor.frame_velocity(), [0.0; 3]);
        motor.record_frame_velocity(start, end, 0.0);
        assert_eq!(motor.frame_velocity(), [0.0; 3]);
        motor.record_frame_velocity(start, end, 1.0 / 120.0);
        motor.on_server_moved();
        assert_eq!(motor.frame_velocity(), [0.0; 3]);
    }

    #[test]
    fn motor_forgets_the_client_position_when_the_server_moves_it() {
        let mut m = Motor::new(
            crate::roles::role::CLASS_D,
            &StaminaSettings::default(),
            0.0,
        );
        m.receive(movement::SPRINTING, Some(RelativePosition::NONE), false);
        m.receive(movement::WALKING, None, true);
        assert_eq!(m.received, Some(RelativePosition::NONE));
        assert_eq!(m.requested, movement::WALKING);
        assert!(m.vertical.wants_jump);
        m.on_server_moved();
        assert_eq!(m.received, None);
        assert!(!m.vertical.wants_jump);
        m.set_stamina(2.0);
        assert_eq!(m.stamina.value, 1.0);
    }

    #[test]
    fn noclip_clears_vertical_motion_without_forging_a_ground_contact() {
        let mut motor = Motor::new(
            crate::roles::role::CLASS_D,
            &StaminaSettings::default(),
            0.0,
        );
        motor.vertical.grounded = true;
        motor.vertical.velocity = -12.0;
        motor.update_noclip(3.0);
        assert_eq!(motor.vertical.velocity, 0.0);
        assert!(motor.vertical.grounded);
        assert_eq!(motor.immunity_since, 3.0);
        motor.vertical.grounded = false;
        motor.vertical.velocity = 4.0;
        motor.update_noclip(3.1);
        assert!(!motor.vertical.grounded);
        assert_eq!(motor.vertical.velocity, 0.0);
    }

    #[test]
    fn recent_noclip_is_time_limited_and_requires_current_permission() {
        let mut motor = Motor::new(
            crate::roles::role::CLASS_D,
            &StaminaSettings::default(),
            0.0,
        );
        assert!(!motor.recently_noclipped(1.0, true));
        motor.update_noclip(1.0);
        assert!(motor.recently_noclipped(3.49, true));
        assert!(!motor.recently_noclipped(3.5, true));
        assert!(!motor.recently_noclipped(1.1, false));
        assert!(!motor.recently_noclipped(0.9, true));
    }

    #[test]
    fn initial_override_waits_for_the_native_stopwatch_and_strict_boundary() {
        let motor = Motor::new(
            crate::roles::role::CLASS_D,
            &StaminaSettings::default(),
            1.0,
        );
        assert!(!motor.override_ready(1.0));
        assert!(!motor.override_ready(1.0 + OVERRIDE_COOLDOWN));
        assert!(motor.override_ready(1.0 + OVERRIDE_COOLDOWN + 0.000_001));
    }

    #[test]
    fn correction_rebases_last_received_position_without_resetting_vertical_motion() {
        let mut motor = Motor::new(
            crate::roles::role::CLASS_D,
            &StaminaSettings::default(),
            0.0,
        );
        motor.receive(movement::WALKING, Some(RelativePosition::NONE), false);
        motor.vertical.velocity = -3.0;
        let epoch = motor.position_epoch;
        let corrected = RelativePosition {
            waypoint: 1,
            ..RelativePosition::NONE
        };
        motor.correct_received_position(corrected, 5.0);
        assert_eq!(motor.received(), Some(corrected));
        assert_eq!(motor.position_epoch, epoch + 1);
        assert_eq!(motor.vertical.velocity, -3.0);
        assert!(!motor.override_cooldown.is_ready(5.1));
        assert!(motor.override_cooldown.is_ready(5.5));
    }

    #[test]
    fn camera_height_tracks_the_capsule_during_crouch() {
        use crate::roles::{role, team};
        use crate::spawnpoints::{HumanRoleData, RoleSpawnpoints};
        use serde_json::json;
        use std::sync::Arc;

        let role = role::SCP_096;
        let data: HumanRoleData = serde_json::from_value(json!({
            "role": role, "team": team::SCPS, "object": "Test model", "active": true,
            "movement": {"script": "Scp096MovementModule", "height": 1.8, "radius": 0.36,
                         "crouch_height_ratio": 0.5, "walk_speed": 4.0, "sprint_speed": 6.0}
        }))
        .unwrap();
        let spawnpoints =
            RoleSpawnpoints::new(&[data], &Default::default(), &mut rand::thread_rng());
        let schema = serde_json::from_value(json!({
            "messages": [], "behaviours": [], "writers": {}, "generated_writers": {}
        }))
        .unwrap();
        let mut session = Session::new(
            Default::default(),
            Arc::new(schema),
            spawnpoints,
            crate::waypoints::Waypoints::from_net_ids(Vec::new()),
            None,
            20,
        );
        let conn = 1;
        let standing = session.camera_height(conn, role);
        let mut motor = Motor::new(role, &StaminaSettings::default(), 0.0);
        motor.crouch.percent = 0.5;
        session.motors.insert(conn, motor);
        assert!((standing - session.camera_height(conn, role) - 0.45).abs() < 1e-6);
        session.motors.remove(&conn);
        assert_eq!(session.camera_height(conn, role), standing);
    }
}
