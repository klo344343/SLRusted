//! FPC engine and timing regressions on the extracted Facility: packet rate, one-way delay,
//! jitter, loss, duplicates and server tickrate must not turn a legal walk — including sharp
//! turns around corners — into an `FpcPositionOverrideMessage`. Idle mode scales Unity time by
//! 0.01, so the motor must use simulation time, not wall time. Illegal teleports and speed hacks
//! must still be overridden. Needs `data/` (skipped otherwise); every network effect is
//! simulated locally and deterministically, so this is **not** a replacement for a real client
//! with real network conditions.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mirror_proto::{NetworkWriter, message_id, unbatch, unpack};
use rand::{Rng, SeedableRng, rngs::StdRng};
use serde::Deserialize;
use sl_game::collision::build_collisions;
use sl_game::fpc::SyncData;
use sl_game::geometry::{Vec3, length, sub};
use sl_game::inventory::{Inventories, ItemData};
use sl_game::map::map_objects;
use sl_game::motor::{Capsule, state, sweep};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::waypoints::Waypoints;
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, ServerConfig};
use sl_physics::Filter;
use sl_physics::data::ColliderFile;

const OVERRIDE: &str = "PlayerRoles.FirstPersonControl.NetworkMessages.FpcPositionOverrideMessage";

#[test]
fn movement_events_describe_the_committed_motor_step_and_expire_on_the_next_tick() {
    let Some(data) = load() else { return };
    let mut h = Harness::new(&data, 12345);
    let start = h.position();
    let target = [
        start[0] + h.heading[0] * 0.1,
        start[1],
        start[2] + h.heading[2] * 0.1,
    ];
    h.send(state::WALKING, target);
    h.tick_scaled(1.0 / 60.0, 1.0 / 60.0);
    let batch = h.session.physics_events();
    let event = batch
        .movement()
        .iter()
        .find(|event| event.connection == 1)
        .unwrap();
    assert_eq!(event.role, role::CLASS_D);
    assert_eq!(event.from, start);
    assert_eq!(event.to, h.position());
    assert_ne!(event.from, event.to);
    assert!(!event.noclip);
    h.tick_scaled(1.0 / 60.0, 0.0);
    assert!(h.session.physics_events().movement().is_empty());
}

#[derive(Deserialize)]
struct UnityMotorTrace {
    format: String,
    seed: i32,
    cases: Vec<UnityMotorCase>,
}

#[derive(Deserialize)]
struct UnityMotorCase {
    target_tps: u16,
    start: Vec3,
    samples: Vec<UnityMotorSample>,
}

#[derive(Deserialize)]
struct UnityMotorSample {
    phase: String,
    dt: f64,
    target: Vec3,
    position: Vec3,
    movement_state: String,
    grounded: bool,
}

#[test]
fn replay_native_dummy_motor_inputs_on_the_same_facility() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../data/research/round52-reference/fpc-dummy-v1.json");
    if !path.exists() {
        eprintln!("skipped: native FPC reference missing");
        return;
    }
    let Some(data) = load() else { return };
    let trace: UnityMotorTrace = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(trace.format, "sloracle-fpc-dummy-v1");
    assert_eq!(trace.cases.len(), 3);
    for case in trace.cases {
        let mut h = Harness::new(&data, trace.seed);
        assert!(h.session.teleport(1, case.start, &mut h.server, h.now));
        h.take_overrides();
        let mut errors = [0.0_f32; 5];
        let mut grounded_differences = [0; 5];
        let mut overrides = [0; 5];
        let mut entered_fall = false;
        for sample in case.samples {
            let phase = match sample.phase.as_str() {
                "walking" => 0,
                "sprint" => 1,
                "crouch" => 2,
                "stop" => 3,
                "fall" => 4,
                other => panic!("unknown native scenario {other}"),
            };
            let movement = match sample.movement_state.as_str() {
                "Sprinting" => state::SPRINTING,
                "Crouching" => state::CROUCHING,
                "Walking" => state::WALKING,
                other => panic!("unexpected native state {other}"),
            };
            if phase == 4 && !entered_fall {
                assert!(h.session.teleport(1, sample.target, &mut h.server, h.now));
                h.take_overrides();
                entered_fall = true;
            }
            assert!(sample.dt.is_finite() && sample.dt > 0.0);
            h.send(movement, sample.target);
            overrides[phase] += h.tick_scaled(sample.dt, sample.dt);
            let error = length(sub(h.position(), sample.position));
            assert!(error.is_finite());
            errors[phase] = errors[phase].max(error);
            let grounded = h.session.fpc_state(1).unwrap().grounded;
            grounded_differences[phase] += usize::from(sample.grounded != grounded);
        }
        assert!(entered_fall && h.session.fpc_state(1).unwrap().grounded);
        assert_eq!(&overrides[..4], &[0; 4], "legal horizontal inputs");
        eprintln!(
            "Unity motor target={} max_error_m={errors:?} grounded_disagreement_frames={grounded_differences:?} Rust overrides={overrides:?}",
            case.target_tps
        );
    }
}

/// The extracted data the harness builds a Facility from.
struct Data {
    schema: Arc<sl_proto::Schema>,
    templates: sl_proto::Templates,
    roles: Vec<HumanRoleData>,
    items_path: PathBuf,
    colliders_path: PathBuf,
    mapgen_path: PathBuf,
}

fn load() -> Option<Data> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/roles.json",
        "world/colliders.json",
        "world/items.json",
    ]
    .map(|p| root.join(p));
    if paths.iter().any(|p| !p.exists()) {
        eprintln!("skipped: extracted data missing");
        return None;
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(&paths[3]).unwrap()).unwrap();
    Some(Data {
        schema,
        templates,
        roles,
        items_path: paths[5].clone(),
        colliders_path: paths[4].clone(),
        mapgen_path: paths[2].clone(),
    })
}

/// What the simulated client emits and what the server sees.
#[derive(Clone, Copy)]
struct Net {
    /// Client packet interval (s).
    packet_dt: f64,
    /// Extra one-way delay added to every packet (s).
    delay: f64,
    /// Peak random one-way jitter (s).
    jitter: f64,
    /// Every Nth packet is dropped (0 = none).
    drop_every: usize,
    /// Every Nth packet is delivered twice (0 = none).
    duplicate_every: usize,
    /// Server gameplay tick (s).
    tick: f64,
}

impl Net {
    const fn ideal() -> Self {
        Self {
            packet_dt: 1.0 / 60.0,
            delay: 0.0,
            jitter: 0.0,
            drop_every: 0,
            duplicate_every: 0,
            tick: 1.0 / 60.0,
        }
    }
}

/// A heading sequence. Every client step is swept against the same collision world the server
/// uses, so the positions the client claims are reachable by a `CharacterController`.
#[derive(Clone, Copy, Debug)]
enum Route {
    Straight,
    Turn90,
    Reverse,
    Zigzag,
    /// Walk into a wall and turn along it: two planes are in contact at the turn.
    Corner,
}

impl Route {
    /// `CharacterController` heading for a point of the walk (0..1).
    fn heading(&self, base: Vec3, progress: f64) -> Vec3 {
        let perp = [-base[2], 0.0, base[0]];
        let rotate = |v: Vec3, a: f32| {
            let (s, c) = a.sin_cos();
            [v[0] * c + v[2] * s, 0.0, v[2] * c - v[0] * s]
        };
        match self {
            Self::Straight => base,
            Self::Turn90 | Self::Corner => {
                if progress < 0.5 {
                    base
                } else {
                    perp
                }
            }
            Self::Reverse => {
                if progress < 0.5 {
                    base
                } else {
                    [-base[0], 0.0, -base[2]]
                }
            }
            Self::Zigzag => rotate(
                base,
                if ((progress * 8.0) as usize).is_multiple_of(2) {
                    std::f32::consts::FRAC_PI_4
                } else {
                    -std::f32::consts::FRAC_PI_4
                },
            ),
        }
    }
}

fn received(server: &mut MirrorServer, now: f64) -> Vec<(ConnectionId, Vec<u8>)> {
    server.broadcast(now, |_| vec![]);
    let mut out = Vec::new();
    while let Some(t) = server.poll_transmit() {
        out.extend(
            unbatch(&t.data)
                .unwrap()
                .1
                .into_iter()
                .map(|m| (t.conn, m.to_vec())),
        );
    }
    out
}

fn count_overrides(messages: &[(ConnectionId, Vec<u8>)]) -> usize {
    messages
        .iter()
        .filter(|(c, m)| *c == 1 && unpack(m).unwrap().0 == message_id(OVERRIDE))
        .count()
}

/// A fully wired player on a generated Facility, sharing the harness between scenarios.
struct Harness {
    session: Session,
    players: Players,
    world: World,
    server: MirrorServer,
    waypoints: Waypoints,
    ready: Vec<(ConnectionId, String)>,
    physics: sl_physics::PhysicsWorld,
    solid: Filter,
    now: f64,
    sim_now: f64,
    start: Vec3,
    heading: Vec3,
    capsule: Capsule,
    speed: f32,
}

impl Harness {
    fn new(data: &Data, seed: i32) -> Self {
        let facility = MapGenerator::new(&MapGenData::load(&data.mapgen_path).unwrap())
            .unwrap()
            .generate(seed);
        let (objects, _) = map_objects(&facility, &data.templates);
        let owners: HashMap<(usize, String), u32> = objects
            .iter()
            .enumerate()
            .map(|(i, o)| ((o.instance, o.path.clone()), 100 + i as u32))
            .collect();
        let (physics, _) = build_collisions(
            &ColliderFile::load(&data.colliders_path).unwrap(),
            &facility,
            &owners,
            Default::default(),
        )
        .unwrap();
        let layer_mask = physics
            .layers()
            .colliding_with(physics.layers().index("Player").unwrap());
        let solid = Filter::solid(layer_mask);
        let waypoints = Waypoints::from_net_ids(
            objects
                .iter()
                .enumerate()
                .map(|(i, o)| (100 + i as u32, o.world_position))
                .collect(),
        );
        let mut rng = StdRng::seed_from_u64(seed as u64 ^ 0x5EED);
        let mut session = Session::new(
            SessionConfig::default(),
            data.schema.clone(),
            RoleSpawnpoints::new(&data.roles, &facility, &mut rng),
            waypoints.clone(),
            None,
            60,
        );
        let stats = RoleSpawnpoints::new(&data.roles, &facility, &mut rng)
            .stats(role::CLASS_D as i32)
            .expect("regenerate roles.json: CLASS_D stats missing");
        let capsule = Capsule {
            radius: stats.radius,
            height: stats.height,
            step_offset: stats.step_offset,
            skin_width: stats.skin_width,
        };
        let speed = stats.speeds.sprint;
        let items = ItemData::parse(&std::fs::read_to_string(&data.items_path).unwrap()).unwrap();
        session.set_physics(physics.clone(), &World::new());
        session.set_inventories(Inventories::new(items));
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let factory = PlayerFactory::new(
            data.schema.clone(),
            &data.templates,
            PlayerConfig::default(),
            0,
        )
        .unwrap();
        let mut players = Players::new(factory, "salt".into());
        players.spawn_host(&mut world, &mut server, 0.0).unwrap();
        server.on_connected(1, 0.0);
        players
            .on_add_player(&mut world, &mut server, 1, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(1);
        let ready = vec![(1, "ID_Offline_1".to_owned())];
        session.update(&players, &mut world, &mut server, &ready, 0.0);
        session.set_role(
            1,
            role::CLASS_D,
            &players,
            &mut world,
            &mut server,
            1.0,
            &mut rng,
        );
        let spawn = session.role(1).unwrap().position;
        // A direction with enough clear floor for a meaningful walk. The client is swept
        // against the same colliders, so remaining walls only shorten the path, never make it
        // illegal.
        let heading = (0..32)
            .map(|k| {
                let a = (k as f32 + (seed & 7) as f32) * std::f32::consts::PI / 16.0;
                [a.cos(), 0.0, a.sin()]
            })
            .find(|d| {
                (0..=8).all(|i| {
                    let at = i as f32 * 0.25;
                    physics
                        .raycast(
                            [spawn[0] + d[0] * at, spawn[1], spawn[2] + d[2] * at],
                            *d,
                            0.3,
                            layer_mask,
                        )
                        .is_none()
                })
            })
            .unwrap_or([1.0, 0.0, 0.0]);
        // Let the player settle on the floor before the walk.
        let mut now = 1.0;
        for _ in 0..60 {
            now += 1.0 / 60.0;
            session.update(&players, &mut world, &mut server, &ready, now);
        }
        let start = session.role(1).unwrap().position;
        Self {
            session,
            players,
            world,
            server,
            waypoints,
            ready,
            physics,
            solid,
            now,
            sim_now: now,
            start,
            heading,
            capsule,
            speed,
        }
    }

    /// `FpcFromClientMessage.ProcessMessage`.
    fn send(&mut self, state: u8, at: Vec3) {
        let data = SyncData {
            movement_state: state,
            position: Some(self.waypoints.relative(at)),
            rotation: None,
            custom: false,
        };
        let mut w = NetworkWriter::new();
        data.write(&mut w);
        assert!(self.session.on_fpc_from_client(1, w.as_bytes()));
    }

    /// A packet that changes only the look angles: the client repeats its current position.
    fn send_yaw(&mut self, at: Vec3, yaw: u16) {
        self.send_look(state::WALKING, at, yaw, 0);
    }

    /// One `FpcFromClientMessage` with an arbitrary movement state and both look axes.
    fn send_look(&mut self, movement_state: u8, at: Vec3, yaw: u16, pitch: u16) {
        let data = SyncData {
            movement_state,
            position: Some(self.waypoints.relative(at)),
            rotation: Some((yaw, pitch)),
            custom: false,
        };
        let mut w = NetworkWriter::new();
        data.write(&mut w);
        assert!(self.session.on_fpc_from_client(1, w.as_bytes()));
    }

    /// One normal gameplay tick (`Session::update`).
    fn tick(&mut self) -> usize {
        self.now += 1.0 / 60.0;
        self.session.update(
            &self.players,
            &mut self.world,
            &mut self.server,
            &self.ready,
            self.now,
        );
        self.take_overrides()
    }

    /// A tick with scaled Unity time: `IdleMode` advances simulation at 0.01x wall time.
    fn tick_scaled(&mut self, wall_dt: f64, sim_dt: f64) -> usize {
        self.now += wall_dt;
        self.session.update_with_simulation(
            &self.players,
            &mut self.world,
            &mut self.server,
            &self.ready,
            self.now,
            self.sim_now,
            sim_dt,
        );
        self.sim_now += sim_dt;
        self.take_overrides()
    }

    fn take_overrides(&mut self) -> usize {
        count_overrides(&received(&mut self.server, self.now))
    }

    /// The client's `CharacterController.Move` sample: swept, so it cannot walk through walls.
    fn client_step(&self, from: Vec3, heading: Vec3, stride: f32) -> Vec3 {
        let target = [
            from[0] + heading[0] * stride,
            from[1],
            from[2] + heading[2] * stride,
        ];
        let solid = self.solid;
        sweep(
            from,
            target,
            &self.capsule,
            self.capsule.step_offset,
            45.0,
            |o, d, m| {
                self.physics
                    .sphere_cast(o, self.capsule.radius, d, m, solid)
                    .map(|h| (h.distance, h.normal))
            },
        )
    }

    fn position(&self) -> Vec3 {
        self.session.role(1).unwrap().position
    }
}

/// The client-side swept walk until a collider stops it. Returns the accepted points and whether
/// the last step was blocked by something other than numerical noise.
fn walk_path(h: &Harness, from: Vec3, dir: Vec3, steps: usize) -> (Vec<Vec3>, bool) {
    let mut at = from;
    let mut path = Vec::new();
    let mut travelled = 0.0;
    for _ in 0..steps {
        let next = h.client_step(at, dir, h.speed / 60.0);
        let step = length(sub(next, at));
        at = next;
        path.push(at);
        travelled += step;
        if step < 0.001 {
            return (path, travelled > 0.5);
        }
    }
    (path, false)
}

/// Replay the client's swept points through the real motor so the server ends up at the wall.
fn drive(h: &mut Harness, path: &[Vec3]) {
    for &at in path {
        h.send(state::SPRINTING, at);
        let _ = h.tick();
    }
    // Let the last packet catch up before the yaw-only packets below.
    if let Some(&at) = path.last() {
        for _ in 0..10 {
            h.send(state::WALKING, at);
            let _ = h.tick();
        }
    }
}

fn horizontal(a: Vec3, b: Vec3) -> f32 {
    (a[0] - b[0]).hypot(a[2] - b[2])
}

/// `FpcMouseLook.GetSyncValues` for waypoint 0, mirrored from the game for the wire harness.
fn sync_horizontal(yaw: f32) -> u16 {
    let mut y = yaw % 360.0;
    if y < 0.0 {
        y += 360.0;
    }
    ((y / 360.0).clamp(0.0, 1.0) * 65535.0).round_ties_even() as u16
}

/// The look-only wire patterns a real client emits while its capsule is pinned against a plane:
/// slow and fast full revolutions in both directions, a one-quantum drift along the wall, a
/// crouched turn and a vertical sweep. No pattern may move the server or send an override.
fn turn_suite(h: &mut Harness, at: Vec3, along: Vec3, label: &str) {
    let before = h.position();
    let mut corrected = 0;
    for i in 0..36 {
        h.send_look(state::WALKING, at, sync_horizontal(i as f32 * 10.0), 32768);
        corrected += h.tick();
    }
    for i in 0..36 {
        h.send_look(state::WALKING, at, sync_horizontal(-i as f32 * 10.0), 32768);
        corrected += h.tick();
    }
    for i in 0..6 {
        h.send_look(state::WALKING, at, sync_horizontal(i as f32 * 60.0), 32768);
        corrected += h.tick();
    }
    for i in 0..6 {
        h.send_look(state::WALKING, at, sync_horizontal(-i as f32 * 60.0), 32768);
        corrected += h.tick();
    }
    // 4 mm is just above the wire's 1/256 m fixed point: the smallest legal translation.
    let nudge = [at[0] + along[0] * 0.004, at[1], at[2] + along[2] * 0.004];
    for i in 0..6 {
        h.send_look(
            state::WALKING,
            nudge,
            sync_horizontal(45.0 + i as f32),
            32768,
        );
        corrected += h.tick();
    }
    for i in 0..12 {
        h.send_look(
            state::CROUCHING,
            nudge,
            sync_horizontal(-45.0 - i as f32 * 15.0),
            32768,
        );
        corrected += h.tick();
    }
    for pitch in [0u16, 1000, 65000, 65535, 32768] {
        h.send_look(state::WALKING, nudge, sync_horizontal(180.0), pitch);
        corrected += h.tick();
    }
    assert_eq!(corrected, 0, "{label}: a turn packet caused an override");
    assert!(
        horizontal(h.position(), before) < 0.02,
        "{label}: turning moved the capsule from {before:?} to {:?}",
        h.position()
    );
}

/// Drive a legal client walk through the full receive → tick → motor path. Returns the number of
/// overrides, the final distance from the last position the server received, and the start point.
fn walk(data: &Data, seed: i32, net: Net, route: Route, duration: f64) -> (usize, f32, Vec3) {
    let mut h = Harness::new(data, seed);
    // Sample the client's `CharacterController.Move` path at packet rate.
    let mut queue: VecDeque<(f64, Vec3)> = VecDeque::new();
    let mut client = h.start;
    let mut rng = StdRng::seed_from_u64(0x5EED ^ seed as u64);
    let mut t = 0.0;
    let mut packet_no = 0usize;
    while t < duration {
        client = h.client_step(
            client,
            route.heading(h.heading, t / duration),
            h.speed * net.packet_dt as f32,
        );
        let late = net.delay + rng.r#gen::<f64>() * net.jitter;
        if net.drop_every == 0 || !packet_no.is_multiple_of(net.drop_every) {
            let at = h.now + t + late;
            queue.push_back((at, client));
            if net.duplicate_every > 0 && packet_no.is_multiple_of(net.duplicate_every) {
                queue.push_back((at + 0.002, client));
            }
        }
        packet_no += 1;
        t += net.packet_dt;
    }

    let mut corrections = 0;
    let mut last_received = h.start;
    let end_at = h.now + duration;
    while h.now < end_at {
        while queue.front().is_some_and(|(at, _)| *at <= h.now) {
            let (_, p) = queue.pop_front().unwrap();
            last_received = p;
            h.send(state::SPRINTING, p);
        }
        h.now += net.tick;
        h.session
            .update(&h.players, &mut h.world, &mut h.server, &h.ready, h.now);
        corrections += h.take_overrides();
    }
    let end = h.position();
    let lag = ((end[0] - last_received[0]).powi(2) + (end[2] - last_received[2]).powi(2)).sqrt();
    (corrections, lag, h.start)
}

/// The legal client path must never be corrected, whatever the packet/tick timing.
#[test]
fn legal_walk_stays_uncorrected_under_packet_timing() {
    let Some(data) = load() else {
        return;
    };
    let cases = [
        // packet Hz, delay, jitter, drop, duplicate, tick Hz.
        Net {
            packet_dt: 1.0 / 30.0,
            delay: 0.0,
            jitter: 0.0,
            drop_every: 0,
            duplicate_every: 0,
            tick: 1.0 / 30.0,
        },
        Net {
            packet_dt: 1.0 / 60.0,
            delay: 0.02,
            jitter: 0.0,
            drop_every: 0,
            duplicate_every: 0,
            tick: 1.0 / 30.0,
        },
        Net {
            packet_dt: 1.0 / 60.0,
            delay: 0.05,
            jitter: 0.05,
            drop_every: 0,
            duplicate_every: 0,
            tick: 1.0 / 60.0,
        },
        Net {
            packet_dt: 1.0 / 20.0,
            delay: 0.03,
            jitter: 0.02,
            drop_every: 7,
            duplicate_every: 0,
            tick: 1.0 / 30.0,
        },
        Net {
            packet_dt: 1.0 / 60.0,
            delay: 0.02,
            jitter: 0.01,
            drop_every: 0,
            duplicate_every: 5,
            tick: 1.0 / 30.0,
        },
        Net {
            packet_dt: 1.0 / 30.0,
            delay: 0.0,
            jitter: 0.0,
            drop_every: 0,
            duplicate_every: 0,
            tick: 1.0 / 10.0,
        },
    ];
    for net in cases {
        let (corrections, lag, start) = walk(&data, 12345, net, Route::Turn90, 0.6);
        let label = format!(
            "packet={:.0}Hz delay={:.3} jitter={:.3} drop={} dup={} tick={:.0}Hz",
            1.0 / net.packet_dt,
            net.delay,
            net.jitter,
            net.drop_every,
            net.duplicate_every,
            1.0 / net.tick
        );
        eprintln!("{label}: corrections={corrections} lag={lag:.3} start={start:?}");
        assert_eq!(
            corrections, 0,
            "{label} corrected a legal walk at {start:?}"
        );
        assert!(
            lag < 1.0,
            "{label}: legal walk lags {lag:.3} m at {start:?}"
        );
    }
}

/// 90-degree turns, diagonal reversal, zigzags and wall corners across several Facility seeds.
#[test]
fn sharp_turns_are_not_corrected() {
    let Some(data) = load() else {
        return;
    };
    for (seed, route) in [
        (12345, Route::Straight),
        (12345, Route::Turn90),
        (12345, Route::Reverse),
        (12345, Route::Zigzag),
        (12345, Route::Corner),
        (777, Route::Turn90),
        (2024, Route::Corner),
    ] {
        let (corrections, lag, start) = walk(&data, seed, Net::ideal(), route, 0.6);
        eprintln!(
            "seed={seed} route={route:?}: corrections={corrections} lag={lag:.3} start={start:?}"
        );
        assert_eq!(
            corrections, 0,
            "seed={seed} route={route:?} corrected at {start:?}"
        );
        assert!(
            lag < 1.0,
            "seed={seed} route={route:?} lags {lag:.3} m at {start:?}"
        );
    }
}

/// A yaw-only packet repeats the client's position. Turning in place while the capsule touches a
/// wall (and then a second plane at a corner) must not move the player or send a correction: no
/// delay or teleport threshold is needed, the follow step already treats a zero horizontal delta
/// as `Moved(current)`.
#[test]
fn yaw_only_turns_at_a_wall_and_corner_keep_the_server_pose() {
    let Some(data) = load() else {
        return;
    };
    let mut h = Harness::new(&data, 12345);
    let _ = h.take_overrides();

    let wall = (0..16)
        .map(|k| {
            let a = k as f32 * std::f32::consts::PI / 8.0;
            [a.cos(), 0.0, a.sin()]
        })
        .find_map(|dir| {
            let (path, blocked) = walk_path(&h, h.start, dir, 180);
            blocked.then_some((dir, path))
        })
        .expect("no wall reachable from the test start point");
    let (wall_dir, wall_path) = wall;
    drive(&mut h, &wall_path);
    let at_wall = *wall_path.last().unwrap();
    assert!(
        horizontal(h.position(), at_wall) < 0.2,
        "the server did not follow the client to the wall: {:?} vs {at_wall:?}",
        h.position()
    );
    // The client stops a skin width from the wall; the server's continuous pose can settle a few
    // millimetres short of that point. What matters is that looking around does not move it.
    let before_wall = h.position();

    let mut corrected = 0;
    for i in 0..60 {
        h.send_yaw(at_wall, (i * 700) as u16);
        corrected += h.tick();
    }
    assert_eq!(
        corrected, 0,
        "yaw-only packets at a wall caused a position override at {at_wall:?}"
    );
    assert!(
        horizontal(h.position(), before_wall) < 0.01,
        "yaw-only packets pushed the player away from the wall: {before_wall:?} -> {:?}",
        h.position()
    );
    assert_eq!(h.session.fpc_state(1).unwrap().rot_h, 59 * 700);

    // Follow the wall until the second plane stops the capsule: a concave corner.
    let perp = [-wall_dir[2], 0.0, wall_dir[0]];
    let corner = [
        perp,
        [-perp[0], 0.0, -perp[2]],
        wall_dir,
        [-wall_dir[0], 0.0, -wall_dir[2]],
    ]
    .into_iter()
    .find_map(|dir| {
        let (path, blocked) = walk_path(&h, at_wall, dir, 180);
        blocked.then_some((dir, path))
    })
    .expect("no corner reachable from the wall");
    let (_, corner_path) = corner;
    drive(&mut h, &corner_path);
    let at_corner = *corner_path.last().unwrap();
    assert!(
        horizontal(h.position(), at_corner) < 0.2,
        "the server did not follow the client into the corner: {:?} vs {at_corner:?}",
        h.position()
    );
    let before_corner = h.position();

    let mut corrected = 0;
    for i in 0..60 {
        h.send_yaw(at_corner, (30000 + i * 37) as u16);
        corrected += h.tick();
    }
    assert_eq!(
        corrected, 0,
        "yaw-only packets in a corner caused a position override at {at_corner:?}"
    );
    assert!(
        horizontal(h.position(), before_corner) < 0.01,
        "yaw-only packets pushed the player out of the corner: {before_corner:?} -> {:?}",
        h.position()
    );
}

/// A full revolution is not a single packet: the client sends a yaw on every `Update` frame.
/// Slow (10°) and fast (60°) steps, both directions, a minimal translation, crouch and pitch must
/// all stay correction-free against one plane and against the two planes of a corner. This is the
/// wire-level regression for the yaw-frame fix; it does not replace a real client check.
#[test]
fn full_yaw_revolutions_at_wall_and_corner_are_uncorrected() {
    let Some(data) = load() else {
        return;
    };
    let mut h = Harness::new(&data, 12345);
    let _ = h.take_overrides();

    let wall = (0..16)
        .map(|k| {
            let a = k as f32 * std::f32::consts::PI / 8.0;
            [a.cos(), 0.0, a.sin()]
        })
        .find_map(|dir| {
            let (path, blocked) = walk_path(&h, h.start, dir, 180);
            blocked.then_some((dir, path))
        })
        .expect("no wall reachable from the test start point");
    let (wall_dir, wall_path) = wall;
    drive(&mut h, &wall_path);
    let at_wall = *wall_path.last().unwrap();
    assert!(horizontal(h.position(), at_wall) < 0.2);
    let along = [-wall_dir[2], 0.0, wall_dir[0]];
    turn_suite(&mut h, at_wall, along, "wall");

    let corner = [
        along,
        [-along[0], 0.0, -along[2]],
        wall_dir,
        [-wall_dir[0], 0.0, -wall_dir[2]],
    ]
    .into_iter()
    .find_map(|dir| {
        let (path, blocked) = walk_path(&h, h.position(), dir, 180);
        blocked.then_some(path)
    })
    .expect("no corner reachable from the wall");
    drive(&mut h, &corner);
    let at_corner = *corner.last().unwrap();
    assert!(horizontal(h.position(), at_corner) < 0.2);
    turn_suite(&mut h, at_corner, wall_dir, "corner");
}

/// `IdleMode` scales Unity time by 0.01. The motor's `dt` must be that scaled time: using wall
/// time applies 100x gravity and stamina use, falls through the floor and overrides the client.
#[test]
fn idle_scaled_time_keeps_the_motor_in_sync() {
    let Some(data) = load() else {
        return;
    };
    let mut h = Harness::new(&data, 12345);
    let start = h.start;
    let ahead = [
        start[0] + h.heading[0] * 2.0,
        start[1],
        start[2] + h.heading[2] * 2.0,
    ];
    h.send(state::WALKING, ahead);
    // One 5 Hz idle tick: a fifth of a wall second is only 0.002 s of Unity time.
    let corrections = h.tick_scaled(0.2, 0.002);
    let end = h.position();
    let moved = ((end[0] - start[0]).powi(2) + (end[2] - start[2]).powi(2)).sqrt();
    eprintln!(
        "idle: corrections={corrections} start={start:?} end={end:?} moved={moved:.3} sim_now={:.3}",
        h.sim_now
    );
    assert_eq!(
        corrections, 0,
        "idle time scaled the motor into an override at {start:?}"
    );
    assert!(
        moved < 0.05,
        "idle wall time moved the server {moved:.3} m instead of the scaled {} m at {start:?}",
        h.speed * 0.002
    );
}

/// A teleport or a speed hack must still be rejected: timing tolerance is `speed + 0.5` m,
/// never a free pass for an impossible jump.
#[test]
fn recent_authorized_noclip_rebases_but_revocation_restores_position_checks() {
    let Some(data) = load() else {
        return;
    };
    let mut h = Harness::new(&data, 12345);
    h.session.set_noclip_permitted(1, true);
    assert!(h.session.fpc_state(1).unwrap().grounded);
    h.session.set_admin_flag(
        1,
        sl_game::session::admin::admin_flag::NOCLIP,
        true,
        &h.players,
        &mut h.server,
        h.now,
    );
    h.tick();
    h.session.set_admin_flag(
        1,
        sl_game::session::admin::admin_flag::NOCLIP,
        false,
        &h.players,
        &mut h.server,
        h.now,
    );
    let target = [h.start[0] + 10.0, h.start[1] + 4.0, h.start[2]];
    h.send(state::WALKING, target);
    assert_eq!(h.tick(), 0);
    assert!(
        horizontal(h.position(), target) < 0.02,
        "recent Noclip did not rebase: {:?}",
        h.position()
    );
    // The native motor enters UpdateGrounded with the retained ground contact. One
    // stick-to-ground step is applied at the rebased airborne pose, then velocity clears.
    let decoded_target = h.waypoints.world(&h.waypoints.relative(target));
    let drop = decoded_target[1] - h.position()[1];
    assert!((drop - 10.0 / 60.0).abs() < 0.002, "first drop: {drop}");
    assert!(!h.session.fpc_state(1).unwrap().grounded);
    let next = h.position();
    h.send(state::WALKING, next);
    h.tick();
    let next_drop = h.waypoints.world(&h.waypoints.relative(next))[1] - h.position()[1];
    assert!((0.0..0.02).contains(&next_drop), "second drop: {next_drop}");
    h.session.set_noclip_permitted(1, false);
    let before = h.position();
    let forged = [before[0] + 10.0, before[1], before[2]];
    h.send(state::WALKING, forged);
    assert_eq!(h.tick(), 1, "revoked privilege must restore validation");
    assert!(horizontal(h.position(), before) < 0.2);
}

#[test]
fn changing_the_fpc_role_disables_noclip_but_keeps_permission() {
    let Some(data) = load() else {
        return;
    };
    let mut h = Harness::new(&data, 12345);
    h.session.set_noclip_permitted(1, true);
    h.session.set_admin_flag(
        1,
        sl_game::session::admin::admin_flag::NOCLIP,
        true,
        &h.players,
        &mut h.server,
        h.now,
    );
    let mut rng = StdRng::seed_from_u64(42);
    h.session.set_role(
        1,
        role::CLASS_D,
        &h.players,
        &mut h.world,
        &mut h.server,
        h.now,
        &mut rng,
    );
    assert!(h.session.noclip_permitted(1));
    assert!(
        !h.session
            .has_admin_flag(1, sl_game::session::admin::admin_flag::NOCLIP)
    );
}

#[test]
fn noclip_clears_the_fall_velocity_before_normal_movement_resumes() {
    let Some(data) = load() else {
        return;
    };
    let mut h = Harness::new(&data, 12345);
    let airborne = [h.start[0], h.start[1] + 10.0, h.start[2]];
    assert!(h.session.teleport(1, airborne, &mut h.server, h.now));
    for _ in 0..20 {
        h.tick();
    }
    h.session.set_admin_flag(
        1,
        sl_game::session::admin::admin_flag::NOCLIP,
        true,
        &h.players,
        &mut h.server,
        h.now,
    );
    h.tick();
    h.session.set_admin_flag(
        1,
        sl_game::session::admin::admin_flag::NOCLIP,
        false,
        &h.players,
        &mut h.server,
        h.now,
    );
    let before = h.position();
    h.tick();
    let drop = before[1] - h.position()[1];
    assert!(
        (0.0..0.02).contains(&drop),
        "stale fall velocity produced a {drop} m drop"
    );
}

#[test]
fn correction_rebases_a_stale_claim_but_rejects_a_new_illegal_claim() {
    let Some(data) = load() else {
        return;
    };
    let mut h = Harness::new(&data, 12345);
    let far = [h.start[0] + 10.0, h.start[1], h.start[2]];
    h.send(state::WALKING, far);
    assert_eq!(h.tick(), 1);
    let corrections: usize = (0..60).map(|_| h.tick()).sum();
    assert_eq!(
        corrections, 0,
        "an already corrected stale claim was retried"
    );
    h.send(state::WALKING, far);
    assert_eq!(h.tick(), 1, "a new illegal claim must still be rejected");
}

#[test]
fn teleports_and_speed_hacks_are_overridden() {
    let Some(data) = load() else {
        return;
    };
    let mut h = Harness::new(&data, 12345);
    let far = [
        h.start[0] + h.heading[0] * 10.0,
        h.start[1],
        h.start[2] + h.heading[2] * 10.0,
    ];
    h.send(state::WALKING, far);
    let corrections = h.tick();
    eprintln!(
        "teleport: corrections={corrections} start={:?} far={far:?}",
        h.start
    );
    assert!(corrections > 0, "a 10 m teleport was accepted");

    let mut h = Harness::new(&data, 12345);
    let mut corrections = 0;
    for i in 1..=3 {
        let d = 6.0 * i as f32;
        h.send(
            state::SPRINTING,
            [
                h.start[0] + h.heading[0] * d,
                h.start[1],
                h.start[2] + h.heading[2] * d,
            ],
        );
        corrections += h.tick();
    }
    eprintln!("speed hack: corrections={corrections} start={:?}", h.start);
    assert!(
        corrections > 0,
        "6 m per tick was accepted as legal movement"
    );
}

/// `ServerOverridePosition` moves the continuous pose but leaves the character controller's
/// grounding alone. This guard keeps a stationary client quiet after a server teleport from a
/// spawn point that rests a few millimetres inside the floor. It did not reproduce the reported
/// correction on its own; the vertical follow tolerance is covered in `motor.rs`.
#[test]
fn a_server_teleport_keeps_the_player_on_the_floor() {
    let Some(data) = load() else {
        return;
    };
    let mut h = Harness::new(&data, 12345);
    let target = h.position();
    assert!(h.session.teleport(1, target, &mut h.server, h.now));
    // The override that announces the teleport itself is expected. What follows must be quiet.
    let _ = h.take_overrides();
    let before = h.position();
    let mut corrections = 0;
    for _ in 0..10 {
        corrections += h.tick();
    }
    let after = h.position();
    eprintln!(
        "teleport: corrections={corrections} before={before:?} after={after:?} drop={:.3}",
        before[1] - after[1]
    );
    assert_eq!(
        corrections, 0,
        "a stationary client was corrected after the server teleport at {before:?}"
    );
    assert!(
        (after[1] - before[1]).abs() < 0.1,
        "the server fell through the floor after teleport: {before:?} -> {after:?}"
    );
}

/// A pause in FPC packets (with the client still walking legally) must recover when packets
/// resume, without an override: the server keeps following the last received point.
#[test]
fn recovery_after_a_packet_gap() {
    let Some(data) = load() else {
        return;
    };
    let mut h = Harness::new(&data, 12345);
    let mut client = h.start;
    let mut corrections = 0;
    for _ in 0..18 {
        client = h.client_step(client, h.heading, h.speed / 60.0);
    }
    h.send(state::SPRINTING, client);
    corrections += h.tick();
    // 0.2 seconds with no packets: the gap stays below `speed + 0.5`.
    for _ in 0..12 {
        corrections += h.tick();
    }
    for _ in 0..18 {
        client = h.client_step(client, h.heading, h.speed / 60.0);
    }
    h.send(state::SPRINTING, client);
    for _ in 0..30 {
        corrections += h.tick();
    }
    let end = h.position();
    let lag = ((end[0] - client[0]).powi(2) + (end[2] - client[2]).powi(2)).sqrt();
    eprintln!("gap: corrections={corrections} lag={lag:.3} client={client:?} end={end:?}");
    assert_eq!(
        corrections, 0,
        "a packet gap caused a false override at {:?}",
        h.start
    );
    assert!(
        lag < 0.5,
        "the server did not catch up after the gap: {lag:.3} m"
    );
}
