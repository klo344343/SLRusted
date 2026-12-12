//! Reproducible session benchmark: the real gameplay loop (Session, Doors, Mirror batching,
//! optional Rapier physics) driven by simulated players, with fixed seeds and tick counts.
//!
//! ```sh
//! cargo run --release -p sl-game --example session_bench -- --players 20 --ticks 1200
//! cargo run --release -p sl-game --example session_bench -- --players 40 --pickups 500 --physics
//! cargo run --release -p sl-game --example session_bench -- --scenario doors
//! cargo run --release -p sl-game --example session_bench -- --scenario elevator --physics
//! ```
//!
//! These are SIMULATED sessions: the players are `Players`/`Session` state driven by synthetic
//! FPC messages, not Unity clients over UDP. Transport, authentication and voice are excluded
//! (see `crates/slrusted/tests` for real-client tests and `litenet` loopback for transport).
//! Needs the extracted data; exits with a message when it is missing. Every scenario has a
//! fixed tick budget, so a run always terminates.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mirror_proto::message_id;
use rand::{SeedableRng, rngs::StdRng};
use sl_game::collision::{Extras, build_collisions_with_executor};
use sl_game::doors::{Doors, Interactor};
use sl_game::elevators::{ElevatorData, Elevators};
use sl_game::fpc::SyncData;
use sl_game::inventory::{Inventories, ItemData, item};
use sl_game::map::{apply_spawn_state, map_objects};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::session::{GameplayPreparation, Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::waypoints::Waypoints;

#[path = "session_stress/mod.rs"]
mod stress;
use sl_mapgen::pickups::{PickupSource, SpawnedPickup};
use sl_mapgen::{MapGenData, MapGenerator};
use sl_metrics::{Histogram, Metrics, Probe};
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, ServerConfig};
use sl_physics::data::ColliderFile;
use sl_physics::dynamics::{PhysicsExecutor, PhysicsMode};
use sl_proto::{Schema, Templates};

const SEED: i32 = 12345;
const ROTATION: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

pub(crate) struct Args {
    players: usize,
    ticks: usize,
    pickups: usize,
    physics: bool,
    crouch: bool,
    scenario: String,
    stress: stress::Settings,
    pub(crate) tickrate: u32,
}

impl Args {
    pub(crate) fn parse() -> Result<Self, String> {
        let mut a = Self {
            players: 10,
            ticks: 1200,
            pickups: 0,
            physics: false,
            crouch: false,
            scenario: "session".into(),
            stress: stress::Settings::default(),
            tickrate: 60,
        };
        let mut it = std::env::args().skip(1);
        while let Some(arg) = it.next() {
            let mut value = || it.next().ok_or_else(|| format!("{arg} needs a value"));
            match arg.as_str() {
                "--players" => a.players = value()?.parse().map_err(|e| format!("{e}"))?,
                "--ticks" => a.ticks = value()?.parse().map_err(|e| format!("{e}"))?,
                "--pickups" => a.pickups = value()?.parse().map_err(|e| format!("{e}"))?,
                "--tickrate" => a.tickrate = value()?.parse().map_err(|e| format!("{e}"))?,
                "--scenario" => a.scenario = value()?,
                "--dummies" => {
                    a.stress.dummies = value()?.parse::<usize>().map_err(|e| e.to_string())?
                }
                "--scp018" => {
                    a.stress.scp018 = value()?.parse::<usize>().map_err(|e| e.to_string())?
                }
                "--he" => a.stress.he = value()?.parse::<usize>().map_err(|e| e.to_string())?,
                "--settle-ticks" => {
                    a.stress.settle = value()?.parse::<usize>().map_err(|e| e.to_string())?
                }
                "--recovery-ticks" => {
                    a.stress.recovery = value()?.parse::<usize>().map_err(|e| e.to_string())?
                }
                "--dense" => a.stress.dense = true,
                "--rapier-counters" => a.stress.rapier_counters = true,
                "--shooters" => {
                    a.stress.shooters = value()?.parse::<usize>().map_err(|e| e.to_string())?
                }
                "--gun" => a.stress.gun = value()?,
                "--scp1853" => {
                    a.stress.scp1853 = value()?.parse::<usize>().map_err(|e| e.to_string())?
                }
                "--physics" => a.physics = true,
                "--crouch" => a.crouch = true,
                other => return Err(format!("unknown argument {other}")),
            }
        }
        if !matches!(
            a.scenario.as_str(),
            "session" | "doors" | "elevator" | "restart" | "stress"
        ) {
            return Err("--scenario must be session|doors|elevator|restart|stress".into());
        }
        if a.ticks == 0 || a.tickrate == 0 {
            return Err("--ticks and --tickrate must be positive".into());
        }
        if a.scenario == "stress" {
            a.stress.validate(&a)?;
        } else if a.stress != stress::Settings::default() {
            return Err("stress options require --scenario stress".into());
        }
        Ok(a)
    }
}

/// The facility, templates and data every scenario shares.
struct Fixture {
    schema: Arc<Schema>,
    templates: Templates,
    facility: sl_mapgen::Facility,
    roles: Vec<HumanRoleData>,
    items_json: String,
    collider_path: std::path::PathBuf,
    elevator_path: std::path::PathBuf,
}

impl Fixture {
    fn load() -> Result<Self, String> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let paths = [
            root.join("schema/schema.json"),
            root.join("world/identities.json"),
            root.join("world/mapgen.json"),
            root.join("world/roles.json"),
            root.join("world/items.json"),
        ];
        if paths.iter().any(|p| !p.exists()) {
            return Err("extracted data missing: generate data/ per the README".into());
        }
        let schema = Arc::new(Schema::load(&paths[0]).map_err(|e| e.to_string())?);
        let templates = Templates::load(&schema, &paths[1]).map_err(|e| e.to_string())?;
        let facility = MapGenerator::new(&MapGenData::load(&paths[2]).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?
            .generate(SEED);
        let roles =
            serde_json::from_str(&std::fs::read_to_string(&paths[3]).map_err(|e| e.to_string())?)
                .map_err(|e| format!("roles.json: {e}"))?;
        let items_json = std::fs::read_to_string(&paths[4]).map_err(|e| e.to_string())?;
        Ok(Self {
            schema,
            templates,
            facility,
            roles,
            items_json,
            collider_path: root.join("world/colliders.json"),
            elevator_path: root.join("world/elevators.json"),
        })
    }
}

/// One built round: the world, the session and the simulated players.
struct Round {
    world: World,
    server: MirrorServer,
    session: Session,
    players: Players,
    doors: Doors,
    ready: Vec<(ConnectionId, String)>,
    adaptive_physics: bool,
    movement_wire: u64,
    record_movement: bool,
    /// Room centers, for pickup placement and movement targets.
    rooms: Vec<[f32; 3]>,
    /// Hitscan log lines seen by the diagnostic shooter workload.
    shots: usize,
}

impl Round {
    fn build(
        f: &Fixture,
        args: &Args,
        physics_executor: Option<&PhysicsExecutor>,
    ) -> Result<Self, String> {
        let mut rng = StdRng::seed_from_u64(7);
        let mut server = MirrorServer::new(ServerConfig {
            send_rate: args.tickrate,
            max_connections: args.players + 1,
            ..Default::default()
        });
        let mut world = World::new();
        let (mut map, missing) = map_objects(&f.facility, &f.templates);
        assert!(missing.is_empty(), "missing templates: {missing:?}");
        let mut clock = 0;
        apply_spawn_state(&f.schema, &mut map, &mut clock).map_err(|e| e.to_string())?;
        let mut doors = Doors::new(f.schema.clone());
        let mut elevators =
            Elevators::new(ElevatorData::load(&f.elevator_path).map_err(|e| e.to_string())?);
        let mut anchors = Vec::new();
        let mut owners: HashMap<(usize, String), u32> = HashMap::new();
        for o in map {
            let (t, p, r) = (o.template.clone(), o.world_position, o.world_rotation);
            let net_id = world.spawn(&mut server, o.object, None, 0.0);
            owners.insert((o.instance, o.path.clone()), net_id);
            doors.add(net_id, &t, p, r);
            doors.set_room(net_id, o.instance);
            doors.set_object_path(net_id, o.path.clone());
            elevators.add_door(net_id, &t, p, r);
            if t.net_id_waypoint {
                anchors.push((net_id, p));
            }
        }
        doors.initialize_airlocks(&mut world, &owners);
        let warnings = elevators.spawn_chambers(
            &f.schema,
            &f.templates,
            &mut world,
            &mut server,
            &mut rng,
            0.0,
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        let mut waypoints = Waypoints::from_net_ids(anchors);
        // ElevatorChamber.Start: each chamber arrives at its random floor and opens its door.
        elevators.update(&mut world, &mut doors, &mut waypoints, 0.0);
        doors.take_changed(&world);
        let waypoints = waypoints;
        let rooms: Vec<[f32; 3]> = f.facility.rooms.iter().map(|r| r.position).collect();

        let mut session = Session::new(
            SessionConfig::default(),
            f.schema.clone(),
            RoleSpawnpoints::new(&f.roles, &f.facility, &mut rng),
            waypoints,
            None,
            args.players + 1,
        );
        session.set_tickrate(args.tickrate);
        session.set_elevators(elevators);
        session.set_inventories(Inventories::new(
            ItemData::parse(&f.items_json).map_err(|e| e.to_string())?,
        ));
        if args.scenario == "stress"
            && args.stress.has_projectiles()
            && session.set_grenade_templates(&f.templates) == 0
        {
            return Err("projectile templates are missing, regenerate items.json".into());
        }
        // Pickup templates for the five representative kinds (as physics_bench).
        let db = sl_world::ItemDatabase::load(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/items.json"),
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/schema/schema.json"),
        )
        .map_err(|e| e.to_string())?;
        for (&item_type, item) in &db.available(0) {
            if let Some(t) = item
                .pickup
                .as_ref()
                .and_then(|p| p.asset_id)
                .and_then(|a| f.templates.prefabs.get(&a))
            {
                session.add_pickup_template(item_type, t.clone(), Some(item.weight.kg()));
            }
        }

        let mut players = Players::new(
            PlayerFactory::new(
                f.schema.clone(),
                &f.templates,
                PlayerConfig {
                    slots: (args.players + 1) as u16,
                    ..Default::default()
                },
                0,
            )
            .map_err(|e| e.to_string())?,
            "session-bench".into(),
        );
        players
            .spawn_host(&mut world, &mut server, 0.0)
            .map_err(|e| e.to_string())?;

        if args.physics {
            let data = ColliderFile::load(&f.collider_path).map_err(|e| e.to_string())?;
            let (physics, missing) = build_collisions_with_executor(
                &data,
                &f.facility,
                &owners,
                Extras {
                    chambers: &session.elevators().chamber_prefabs(),
                    door_panels: Some(&doors.panel_motions()),
                    ..Extras::default()
                },
                physics_executor,
            )
            .map_err(|e| e.to_string())?;
            assert!(missing.is_empty(), "missing colliders: {missing:?}");
            session.set_physics(physics, &world);
            session.sync_doors(doors.open_states(&world));
        }

        // The simulated players: connected, added, ready, then a human role each.
        let mut ready = Vec::new();
        for i in 0..args.players {
            let conn = (i + 1) as ConnectionId;
            server.on_connected(conn, 0.0);
            players
                .on_add_player(&mut world, &mut server, conn, 0.0)
                .map_err(|e| e.to_string())?
                .ok_or("player already added")?;
            session.on_player_added(conn);
            ready.push((conn, format!("ID_Offline_{conn}")));
        }
        session.update(&players, &mut world, &mut server, &ready, 0.0);
        if args.scenario != "stress" || std::env::var_os("SLRUSTED_P1B_MOVING").is_none() {
            session.force_start(&mut world, 0.0);
        }
        session.update(&players, &mut world, &mut server, &ready, 1.0);
        // Everyone alive as a human so movement, stats and inventory run (forceclass path).
        for i in 0..args.players {
            let conn = (i + 1) as ConnectionId;
            let r = if i % 3 == 0 {
                role::FACILITY_GUARD
            } else if i % 3 == 1 {
                role::SCIENTIST
            } else {
                role::CLASS_D
            };
            session.set_role(conn, r, &players, &mut world, &mut server, 1.0, &mut rng);
        }
        session.update(&players, &mut world, &mut server, &ready, 1.02);
        let mut round = Self {
            world,
            server,
            session,
            players,
            doors,
            ready,
            adaptive_physics: args.physics
                && physics_executor.is_some_and(|executor| {
                    matches!(executor.mode(), PhysicsMode::Parallel { .. })
                }),
            rooms,
            movement_wire: 0xcbf29ce484222325,
            record_movement: std::env::var_os("SLRUSTED_P1B_MOVING").is_some(),
            shots: 0,
        };
        if args.scenario != "stress" {
            round.place_pickups(args.pickups, 1.02, false)?;
        }
        round.send_tick(1.02, &Metrics::default());
        Ok(round)
    }

    fn place_pickups(&mut self, count: usize, now: f64, dense: bool) -> Result<(), String> {
        if count == 0 {
            return Ok(());
        }
        let kinds = [
            sl_game::inventory::item::MEDKIT,
            sl_game::inventory::item::SCP500,
            sl_game::inventory::item::RADIO,
            sl_game::inventory::item::KEYCARD_SCIENTIST,
            sl_game::inventory::item::GUN_COM15,
        ];
        for i in 0..count {
            let room = self.rooms[if dense { 0 } else { i % self.rooms.len() }];
            let offset = if dense {
                0.0
            } else {
                ((i / self.rooms.len()) % 5) as f32 * 0.4 - 0.8
            };
            let pickup = SpawnedPickup {
                item_type: kinds[i % kinds.len()],
                position: [room[0] + offset, room[1] + 0.5, room[2] + offset],
                rotation: ROTATION,
                weight: Some(1.0),
                locked: false,
                source: PickupSource::Spawnpoint("session-bench".into()),
                deferred: None,
            };
            self.session
                .place_pickup(&pickup, &mut self.world, &mut self.server, now)
                .map_err(|e| format!("pickup {i}: {e}"))?;
        }
        Ok(())
    }

    /// One gameplay frame at `now` with step `dt`, the way the server's main loop runs it.
    fn step(
        &mut self,
        now: f64,
        dt: f64,
        metrics: &Metrics,
        preparation: &mut Option<&mut dyn GameplayPreparation>,
    ) {
        let start = Instant::now();
        if self.adaptive_physics {
            self.session
                .set_pickup_physics_deadline(start + Duration::from_secs_f64(dt));
        }
        self.players.update(&mut self.world, now).unwrap();
        self.doors.update(&mut self.world, dt as f32);
        self.session
            .update_map_with_simulation(&mut self.world, &mut self.doors, now, dt as f32);
        let changed = self.doors.take_changed(&self.world);
        if !changed.is_empty() {
            self.session.sync_doors(changed);
        }
        let mut shots = 0;
        for l in self.session.update_with_doors_and_los(
            &self.players,
            &mut self.world,
            &mut self.server,
            &self.ready,
            Some(&self.doors),
            preparation
                .as_mut()
                .map(|executor| &mut **executor as &mut dyn GameplayPreparation),
            now,
            now,
            dt,
        ) {
            if l.contains(" shot connection ") {
                shots += 1;
            }
            std::hint::black_box(l);
        }
        self.shots += shots;
        self.session
            .flush_door_ops(&mut self.world, &mut self.doors);
        metrics.record(Probe::GameTick, start.elapsed());
    }

    /// The Mirror send tick: entity states and batching for every ready connection, then the
    /// batched bytes (no socket I/O). Mirrors `NetDriver::poll_send`.
    fn send_tick(&mut self, now: f64, metrics: &Metrics) -> usize {
        let start = Instant::now();
        self.server
            .broadcast(now, |conn| self.world.entity_states(conn, now));
        let mut bytes = 0;
        while let Some(t) = self.server.poll_transmit() {
            bytes += t.data.len();
            if self.record_movement
                && let Ok((_, messages)) = mirror_proto::unbatch(&t.data)
            {
                for bytes in messages {
                    if let Ok((id, _)) = mirror_proto::unpack(bytes)
                        && matches!(id, id if id == message_id(sl_game::fpc::FPC_POSITION)
                            || id == message_id("PlayerRoles.FirstPersonControl.NetworkMessages.FpcPositionOverrideMessage"))
                    {
                        replay_hash(&mut self.movement_wire, bytes);
                    }
                }
            }
        }
        metrics.record(Probe::NetSend, start.elapsed());
        bytes
    }

    /// Feeds each player a small walking FPC delta around its current relative position.
    fn move_players(&mut self, tick: usize, crouch: bool) {
        for (i, conn) in self
            .ready
            .iter()
            .map(|(conn, _)| *conn)
            .chain(self.players.dummies().iter().copied())
            .enumerate()
        {
            let Some(state) = self.session.fpc_state(conn) else {
                continue;
            };
            let mut position = state.position;
            if position.waypoint == 0 {
                continue;
            }
            // A small square walk in waypoint-relative coordinates (±0.5 m).
            let phase = ((tick / 30 + i) % 4) as i16;
            let (dx, dz) = match phase {
                0 => (16, 0),
                1 => (0, 16),
                2 => (-16, 0),
                _ => (0, -16),
            };
            position.x = position.x.saturating_add(dx);
            position.z = position.z.saturating_add(dz);
            let data = SyncData {
                movement_state: if crouch && (tick / 15).is_multiple_of(2) {
                    sl_game::motor::state::CROUCHING
                } else {
                    sl_game::motor::state::WALKING
                },
                position: Some(position),
                rotation: Some(((tick as u16).wrapping_mul(97) % 65535, 32768)),
                custom: false,
            };
            let mut w = mirror_proto::NetworkWriter::new();
            data.write(&mut w);
            assert!(self.session.on_fpc_from_client(conn, w.as_bytes()));
        }
    }

    fn door_points(&self) -> Vec<(u32, u8, [f32; 3])> {
        // Permission 0 doors (no keycard needed), the ones a bench player can always use.
        self.doors.interaction_points(0)
    }
}

fn report(name: &str, h: &Histogram) {
    let s = h.snapshot();
    if s.count > 0 {
        println!("{}", s.format_us(name));
    }
}

fn main() -> Result<(), String> {
    run(Args::parse()?, None, None)
}

pub(crate) fn run(
    args: Args,
    mut preparation: Option<&mut dyn GameplayPreparation>,
    physics_executor: Option<&PhysicsExecutor>,
) -> Result<(), String> {
    let f = Fixture::load()?;
    println!(
        "session_bench: scenario={} players={} ticks={} pickups={} physics={} tickrate={} seed={SEED}",
        args.scenario, args.players, args.ticks, args.pickups, args.physics, args.tickrate
    );
    println!("SIMULATED sessions (no Unity clients, no UDP transport, no authentication)");
    let build_start = Instant::now();
    let mut round = Round::build(&f, &args, physics_executor)?;
    println!(
        "round built in {:.1} ms: {} net objects, {} doors, {} players",
        build_start.elapsed().as_secs_f64() * 1e3,
        round.world.objects().count(),
        round.doors.object_ids().count(),
        args.players
    );
    if args.scenario == "stress" {
        return stress::run(&mut round, &f, &args, &mut preparation);
    }
    let metrics = Metrics::default();
    metrics.set_enabled(true);
    let dt = 1.0 / args.tickrate as f64;
    let mut t = 2.0;
    let frame = Histogram::default();
    let mut bytes_total = 0usize;
    let door_points = round.door_points();
    match args.scenario.as_str() {
        "session" => {
            for tick in 0..args.ticks {
                let start = Instant::now();
                t += dt;
                round.move_players(tick, args.crouch);
                round.step(t, dt, &metrics, &mut preparation);
                frame.record(start.elapsed());
                bytes_total += round.send_tick(t, &metrics);
            }
        }
        "doors" => {
            // Every player toggles a door near its spawn every ~2 s, cycling open/close.
            assert!(!door_points.is_empty(), "no permission-0 doors on this map");
            for tick in 0..args.ticks {
                let start = Instant::now();
                t += dt;
                if tick % (args.tickrate as usize * 2) == 0 {
                    for (i, &(conn, _)) in round.ready.iter().enumerate() {
                        let (net_id, collider, point) =
                            door_points[(i + tick / 60) % door_points.len()];
                        let role_state = round.session.role(conn).unwrap_or_default();
                        let mut payload = mirror_proto::NetworkWriter::new();
                        payload.write_u32(net_id).write_u8(collider);
                        let player = Interactor {
                            position: point, // standing at the panel: always in range
                            alive: role_state.is_alive(),
                            permissions: 0,
                            bypass: false,
                        };
                        let result = round.doors.interact(
                            &mut round.world,
                            &mut round.server,
                            payload.as_bytes(),
                            player,
                            t,
                        );
                        std::hint::black_box(result);
                    }
                }
                round.step(t, dt, &metrics, &mut preparation);
                frame.record(start.elapsed());
                bytes_total += round.send_tick(t, &metrics);
            }
        }
        "elevator" => {
            // Call cabin 0 back and forth; the chamber moves every frame while travelling.
            let conn = round.ready.first().map(|(c, _)| *c).ok_or("no players")?;
            // The in-cabin panel is the chamber's own net id (a floor door's id would be
            // used from outside the cabin, at that floor).
            let chamber_net_id = round
                .session
                .elevators()
                .chamber_net_id(0)
                .ok_or("no elevator chambers (regenerate elevators.json)")?;
            let mut calls = 0;
            let mut last_sequence = sl_game::elevators::Sequence::Ready;
            let mut moving_frames = 0;
            for _tick in 0..args.ticks {
                let start = Instant::now();
                t += dt;
                // Ride with the cabin so the call button stays in range.
                let at = round.session.elevators().chamber(0).unwrap().1;
                let _ =
                    round
                        .session
                        .teleport(conn, [at[0], at[1] + 1.0, at[2]], &mut round.server, t);
                let accepted = round.session.elevator_interact(
                    conn,
                    chamber_net_id,
                    &mut round.world,
                    &round.doors,
                );
                if accepted {
                    calls += 1;
                }
                round.step(t, dt, &metrics, &mut preparation);
                let sequence = round.session.elevators().states()[0].1;
                if sequence == sl_game::elevators::Sequence::MovingAway {
                    moving_frames += 1;
                }
                last_sequence = sequence;
                frame.record(start.elapsed());
                bytes_total += round.send_tick(t, &metrics);
            }
            println!(
                "elevator calls accepted: {calls}, moving frames: {moving_frames}, final sequence: {last_sequence:?}"
            );
            assert!(calls > 0, "the elevator never accepted a call");
            assert!(moving_frames > 0, "the elevator never moved");
        }
        "restart" => {
            // Rebuild the round every `ticks` frames is the caller's job; here we measure one
            // round's steady state plus the cost of clearing and rebuilding the scene.
            for _tick in 0..args.ticks {
                let start = Instant::now();
                t += dt;
                round.step(t, dt, &metrics, &mut preparation);
                frame.record(start.elapsed());
                bytes_total += round.send_tick(t, &metrics);
            }
            let start = Instant::now();
            round.world.clear_scene();
            let rebuilt = Round::build(&f, &args, physics_executor)?;
            let build = start.elapsed();
            println!(
                "scene clear + rebuild: {:.1} ms ({} objects)",
                build.as_secs_f64() * 1e3,
                rebuilt.world.objects().count()
            );
            round = rebuilt;
        }
        _ => unreachable!("validated scenario"),
    }
    report("frame (total)", &frame);
    for (probe, snap) in metrics.histograms() {
        if snap.count > 0 {
            println!("{}", snap.format_us(probe.name()));
        }
    }
    println!(
        "batched bytes total: {bytes_total} ({:.1} KiB/tick over {} ticks)",
        bytes_total as f64 / 1024.0 / args.ticks as f64,
        args.ticks
    );
    println!(
        "final: {} net objects, {} pickups tracked",
        round.world.objects().count(),
        round.session.pickup_views(&round.world).len()
    );
    if let Some(physics) = round.session.physics() {
        println!(
            "physics: {} colliders, {} rigid bodies ({} active)",
            physics.instances().len(),
            physics.dynamics().map_or(0, |d| d.body_count()),
            physics.dynamics().map_or(0, |d| d.active_body_count())
        );
        if let Some(dynamics) = physics.dynamics() {
            println!("Rapier fixed steps: {:?}", dynamics.step_counts());
        }
    }
    let _ = Duration::ZERO;
    Ok(())
}

fn replay_hash(hash: &mut u64, data: &[u8]) {
    // Prefix each field with its byte count to keep exact packet boundaries.
    for &byte in data.len().to_le_bytes().iter().chain(data) {
        *hash = (*hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
    }
}
