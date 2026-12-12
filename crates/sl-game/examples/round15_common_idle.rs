//! Data-free active-vs-idle benchmark for the Round 1.5 dirty-tracking path.
//!
//! ```sh
//! cargo run --release -p sl-game --example idle_state_bench -- --doors 200 --ticks 1200
//! cargo run --release -p sl-game --example idle_state_bench -- --scenario active --doors 200
//! cargo run --release -p sl-game --example idle_state_bench -- --scenario idle --doors 200
//! ```
//!
//! The workload is synthetic: no extracted `data/`, no clients and no transport. It measures the
//! gameplay state update only (doors, generators and Tesla SyncVar publication), so it cannot
//! establish a supported tick rate. Both scenarios use the same object count and tick budget;
//! `active` toggles one door, one generator and one Tesla gate per tick, while `idle` leaves all
//! of them settled. Diagnostic counters are printed to prove which path was exercised.

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::HashMap;
use std::hint::black_box;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use mirror_proto::component::{ComponentState, SyncVars};
use serde_json::json;
use sl_game::doors::{Doors, Interactor};
use sl_game::generators::{Generators, collider};
use sl_game::objectives::HubFootprint;
use sl_game::objects::instantiate;
use sl_game::tesla::TeslaGates;
use sl_net::world::World;
use sl_net::{MirrorServer, ServerConfig};
use sl_proto::templates::{BehaviourTemplate, ColliderData, DoorData};
use sl_proto::{ObjectTemplate, Schema};

const STEP: f32 = 1.0 / 60.0;
const ROTATION: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

struct BenchmarkAllocator;
static COUNT_ALLOCATIONS: AtomicBool = AtomicBool::new(false);
static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);
static ALLOCATED_BYTES: AtomicU64 = AtomicU64::new(0);

// Only this dedicated benchmark installs the allocator; it does not count CLR or OS allocations.
unsafe impl GlobalAlloc for BenchmarkAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() && COUNT_ALLOCATIONS.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
            ALLOCATED_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let result = unsafe { System.realloc(ptr, layout, size) };
        if !result.is_null() && COUNT_ALLOCATIONS.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
            ALLOCATED_BYTES.fetch_add(size as u64, Ordering::Relaxed);
        }
        result
    }
}

#[global_allocator]
static ALLOCATOR: BenchmarkAllocator = BenchmarkAllocator;

struct Args {
    count: usize,
    ticks: usize,
    scenario: String,
}

impl Args {
    fn parse() -> Result<Self, String> {
        let mut a = Self {
            count: 200,
            ticks: 1200,
            scenario: "both".into(),
        };
        let mut it = std::env::args().skip(1);
        while let Some(arg) = it.next() {
            let mut value = || it.next().ok_or_else(|| format!("{arg} needs a value"));
            match arg.as_str() {
                "--doors" => a.count = value()?.parse::<usize>().map_err(|e| e.to_string())?,
                "--ticks" => a.ticks = value()?.parse::<usize>().map_err(|e| e.to_string())?,
                "--scenario" => a.scenario = value()?,
                other => return Err(format!("unknown argument {other}")),
            }
        }
        if a.count == 0 || a.ticks == 0 {
            return Err("--doors and --ticks must be positive".into());
        }
        if !matches!(a.scenario.as_str(), "idle" | "active" | "both") {
            return Err("--scenario must be idle|active|both".into());
        }
        Ok(a)
    }
}

fn schema() -> Arc<Schema> {
    Arc::new(Schema {
        game_version: None,
        messages: Vec::new(),
        behaviours: Vec::new(),
        writers: HashMap::from([(
            "float".to_owned(),
            "Mirror.NetworkWriterExtensions::WriteFloat".to_owned(),
        )]),
        generated_writers: HashMap::new(),
        status_effects: HashMap::new(),
        central_master_key_pem: None,
        enums: Vec::new(),
    })
}

fn door_template() -> ObjectTemplate {
    let behaviour = BehaviourTemplate {
        script: "BenchDoor".to_owned(),
        path: "Door".to_owned(),
        enabled: true,
        state: ComponentState::new(
            SyncVars::new(vec![3], vec![vec![0], vec![0, 0], vec![0]]),
            0,
        ),
        custom_serialize: None,
        unset: Vec::new(),
        sync_vars: vec![
            ("TargetState".to_owned(), "bool".to_owned()),
            ("ActiveLocks".to_owned(), "ushort".to_owned()),
            ("_destroyed".to_owned(), "bool".to_owned()),
        ],
        effects: Vec::new(),
        settings: HashMap::new(),
        door: Some(DoorData {
            max_health: None,
            ignored_damage_sources: 0,
            damageable: false,
            permissions: 0,
            require_all: false,
            cooldown: 0.5,
            local_position: [0.0; 3],
            open_loop_time: 0.0,
            warning_time: 0.0,
            sub_doors: Vec::new(),
            event_opener: false,
            bypass_2176: false,
            ignore_lockdowns: false,
            animation: None,
            scp106_passable: false,
            scp106_restrict_locked: false,
            pry_block_mask: 0,
            pry_anim_duration: 0.0,
        }),
        blast: None,
        elevator: None,
        airlock: None,
        decontamination: Vec::new(),
    };
    ObjectTemplate {
        scene_id: 0,
        asset_id: 0,
        server_only: false,
        object: "BenchDoor".to_owned(),
        local_scale: [1.0; 3],
        local_position: [0.0; 3],
        local_rotation: ROTATION,
        net_id_waypoint: false,
        colliders: Vec::new(),
        behaviours: vec![behaviour],
    }
}

fn generator_template() -> ObjectTemplate {
    let settings = HashMap::from([
        ("_requiredPermission".to_owned(), json!(0)),
        ("_deniedCooldownTime".to_owned(), json!(0)),
        ("_doorToggleCooldownTime".to_owned(), json!(0)),
        ("_unlockCooldownTime".to_owned(), json!(0)),
        ("_leverDelay".to_owned(), json!(0)),
    ]);
    let values = vec![
        vec![0],
        100i16.to_le_bytes().to_vec(),
        60.0f32.to_le_bytes().to_vec(),
        60.0f32.to_le_bytes().to_vec(),
    ];
    let behaviour = BehaviourTemplate {
        script: "MapGeneration.Distributors.Scp079Generator".to_owned(),
        path: "Generator".to_owned(),
        enabled: true,
        state: ComponentState::new(SyncVars::new(vec![4], values), 0),
        custom_serialize: None,
        unset: Vec::new(),
        sync_vars: vec![
            ("_flags".to_owned(), "byte".to_owned()),
            ("_syncTime".to_owned(), "short".to_owned()),
            ("_totalActivationTime".to_owned(), "float".to_owned()),
            ("_totalDeactivationTime".to_owned(), "float".to_owned()),
        ],
        effects: Vec::new(),
        settings,
        door: None,
        blast: None,
        elevator: None,
        airlock: None,
        decontamination: Vec::new(),
    };
    ObjectTemplate {
        scene_id: 0,
        asset_id: 0,
        server_only: false,
        object: "BenchGenerator".to_owned(),
        local_scale: [1.0; 3],
        local_position: [0.0; 3],
        local_rotation: ROTATION,
        net_id_waypoint: false,
        colliders: vec![ColliderData {
            elevator_panel: None,
            collider_id: collider::SWITCH,
            target: None,
            point: [0.0; 3],
            path: String::new(),
        }],
        behaviours: vec![behaviour],
    }
}

fn tesla_template() -> ObjectTemplate {
    let settings = HashMap::from([
        ("sizeOfTrigger".to_owned(), json!(2.0)),
        ("distanceToIdle".to_owned(), json!(4.0)),
        ("windupTime".to_owned(), json!(1.0)),
        ("cooldownTime".to_owned(), json!(2.0)),
        ("InactiveTime".to_owned(), json!(0.0)),
    ]);
    let behaviour = BehaviourTemplate {
        script: "TeslaGate".to_owned(),
        path: "TeslaGate".to_owned(),
        enabled: true,
        state: ComponentState::new(SyncVars::new(vec![1], vec![vec![0; 4]]), 0),
        custom_serialize: None,
        unset: Vec::new(),
        sync_vars: vec![("InactiveTime".to_owned(), "float".to_owned())],
        effects: Vec::new(),
        settings,
        door: None,
        blast: None,
        elevator: None,
        airlock: None,
        decontamination: Vec::new(),
    };
    ObjectTemplate {
        scene_id: 0,
        asset_id: 0,
        server_only: false,
        object: "BenchTesla".to_owned(),
        local_scale: [1.0; 3],
        local_position: [0.0; 3],
        local_rotation: ROTATION,
        net_id_waypoint: false,
        colliders: Vec::new(),
        behaviours: vec![behaviour],
    }
}

struct Fixture {
    schema: Arc<Schema>,
    world: World,
    server: MirrorServer,
    doors: Doors,
    generators: Generators,
    gates: TeslaGates,
    door_ids: Vec<u32>,
    generator_ids: Vec<u32>,
    gate_ids: Vec<u32>,
}

fn fixture(count: usize, schema: Arc<Schema>) -> Result<Fixture, String> {
    let doors_template = door_template();
    let generator_template = generator_template();
    let tesla_template = tesla_template();
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let mut doors = Doors::new(schema.clone());
    let mut generators = Generators::default();
    let mut gates = TeslaGates::default();
    let mut door_ids = Vec::with_capacity(count);
    let mut generator_ids = Vec::with_capacity(count);
    let mut gate_ids = Vec::with_capacity(count);
    for _ in 0..count {
        let id = world.spawn(&mut server, instantiate(&doors_template), None, 0.0);
        doors.add(id, &doors_template, [0.0; 3], ROTATION);
        door_ids.push(id);

        let id = world.spawn(&mut server, instantiate(&generator_template), None, 0.0);
        if !generators.add(id, &generator_template, [0.0; 3], ROTATION, 0.0) {
            return Err("synthetic generator template was rejected".into());
        }
        generator_ids.push(id);

        let id = world.spawn(&mut server, instantiate(&tesla_template), None, 0.0);
        gates
            .add_from_template(id, &tesla_template, [0.0; 3])
            .map_err(|e| format!("synthetic Tesla template was rejected: {e}"))?;
        gate_ids.push(id);
    }
    Ok(Fixture {
        schema,
        world,
        server,
        doors,
        generators,
        gates,
        door_ids,
        generator_ids,
        gate_ids,
    })
}

fn run(count: usize, ticks: usize, active: bool) -> Result<(Duration, String), String> {
    let schema = schema();
    let mut f = fixture(count, schema)?;
    let interactor = Interactor {
        position: [0.0; 3],
        alive: true,
        permissions: 0,
        bypass: false,
    };
    let actor = HubFootprint::new("bench", 0);
    ALLOCATIONS.store(0, Ordering::Relaxed);
    ALLOCATED_BYTES.store(0, Ordering::Relaxed);
    COUNT_ALLOCATIONS.store(true, Ordering::Relaxed);
    let start = Instant::now();
    for tick in 0..ticks {
        let now = tick as f64 * f64::from(STEP);
        if active {
            let i = tick % count;
            f.doors.set_open(&mut f.world, f.door_ids[i], tick % 2 == 0);
            f.generators.interact(
                f.generator_ids[i],
                collider::SWITCH,
                interactor,
                false,
                1,
                actor.clone(),
                now,
                &mut f.world,
                &mut f.server,
            );
            f.gates
                .overload_2176(f.gate_ids[i], 5.0, &f.schema, &mut f.world);
        }
        f.doors.update(&mut f.world, STEP);
        f.generators.update(&mut f.world, now);
        for &id in &f.gate_ids {
            f.gates.sync_inactive_time(id, &f.schema, &mut f.world);
        }
    }
    let elapsed = start.elapsed();
    COUNT_ALLOCATIONS.store(false, Ordering::Relaxed);
    let allocations = ALLOCATIONS.load(Ordering::Relaxed);
    let allocated_bytes = ALLOCATED_BYTES.load(Ordering::Relaxed);
    let mut fingerprint = 0xcbf29ce484222325u64;
    for (id, object) in f.world.objects() {
        for byte in id.to_le_bytes() {
            fingerprint = (fingerprint ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
        for component in &object.components {
            let vars = &component.state().sync_vars;
            for index in 0..vars.len() {
                for &byte in vars.get(index) {
                    fingerprint = (fingerprint ^ u64::from(byte)).wrapping_mul(0x100000001b3);
                }
            }
        }
    }
    let detail = format!(
        "syncvar_fingerprint={fingerprint:016x} allocations={allocations} allocated_bytes={allocated_bytes}"
    );
    black_box(&f.world);
    Ok((elapsed, detail))
}

fn report(name: &str, count: usize, ticks: usize, elapsed: Duration, detail: &str) {
    let per_tick = elapsed.as_nanos() as f64 / ticks as f64;
    println!(
        "{name}: objects={count} ticks={ticks} total={elapsed:?} per_tick={per_tick:.0} ns | {detail}"
    );
}

fn main() {
    let args = match Args::parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let run_scenario = |name: &str, active: bool| match run(args.count, args.ticks, active) {
        Ok((elapsed, detail)) => report(name, args.count, args.ticks, elapsed, &detail),
        Err(e) => {
            eprintln!("{name}: {e}");
            std::process::exit(1);
        }
    };
    if matches!(args.scenario.as_str(), "idle" | "both") {
        run_scenario("idle", false);
    }
    if matches!(args.scenario.as_str(), "active" | "both") {
        run_scenario("active", true);
    }
}
