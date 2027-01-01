//! SCP: Secret Laboratory dedicated server written in Rust.
//!
//! Runs the facility as far as it is ported: the Central Server's token key, preauthentication,
//! the Mirror server with the Facility scene objects and the host player, players joining with
//! the map seed, and authentication. The server is not registered on the server list; players
//! join by address.

use std::cell::RefCell;
use std::collections::HashMap;
use std::error::Error;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use mirror_proto::{function_hash, message_id, pack};
use rand::Rng;
use sl_admin::{AdminData, AdminPaths};
use sl_auth::auth::random_string;
use sl_auth::central::{
    CentralConfig, DIRECTORY_REFRESH_INTERVAL, DIRECTORY_RETRY_DELAY, REFRESH_INTERVAL, TokenKey,
    TokenKeyStore,
};
use sl_auth::preauth::{
    BanDetails, Decision, Preauth, PreauthConfig, Preauthenticated, ServerView,
};
use sl_config::Config;
use sl_console::{Console, ConsoleColor, Logger, OutputCode, ServerArgs};
use sl_game::admin::{self, Ctx, Handlers, NextRoundAction, Requests, Sender, ServerRoles};
use sl_game::auth::{AuthSettings, Authentication, ConnectionInfo, FIXED_DELTA_TIME};
use sl_game::collision::build_collisions_with_executor;
use sl_game::damage::Ragdolls;
use sl_game::distribution::{Distribution, door_names};
use sl_game::doors::{Doors, Interactor};
use sl_game::elevators::{ElevatorData, Elevators};
use sl_game::idle::{IdleMode, Settings as IdleSettings, Transition as IdleTransition};
use sl_game::inventory::{Inventories, ItemData};
use sl_game::lockers::LockerInteraction;
use sl_game::map::{apply_spawn_state, pb2_map_objects};
use sl_game::objects::{SceneConfig, spawn_scene_objects};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::scp173::Scp173Params;
use sl_game::session::{NickCommand, Session};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::waypoints::Waypoints;
use sl_mapgen::{MapGenData, MapGenerator};
use sl_metrics::{Metrics, Probe};
#[cfg(not(feature = "network-thread-experiment"))]
use sl_net::driver::NetDriver;
use sl_net::driver::{NetHandler, RequestAnswer};
use sl_net::server::RELIABLE;
#[cfg(feature = "network-thread-experiment")]
use sl_net::thread_transport::ThreadNetDriver as NetDriver;
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, ServerConfig, ServerEvent};
use sl_physics::data::ColliderFile;
use sl_physics::dynamics::PhysicsExecutor;
use sl_proto::{Schema, Templates};

mod central_listing;
mod monitor_telemetry;
mod slforge;
mod startup_profile_arg;
mod tick_runtime;
mod tps;
#[cfg(windows)]
mod windows_shutdown_signal;

const SEED_MESSAGE: &str = "MapGeneration.SeedSynchronizer+SeedMessage";
const SERVER_SCENE_MESSAGE: &str =
    "NetworkSceneManagement.ServerSceneProgressSynchronizer+ServerSceneMessage";
/// `SeedSynchronizer.GenerationDisabledSeed`: clients skip facility generation entirely
/// (`GenerateLevel(false)`), so a custom world is built only from scene objects and toys.
const GENERATION_DISABLED_SEED: i32 = -1;
const ROUND_RESTART_MESSAGE: &str = "RoundRestarting.RoundRestartMessage";
/// Stock PB2 `ServerShutdown.Shutdown` sends the empty notice to ready clients
/// on the reliable-unordered channel, not a regular round restart.
const SERVER_SHUTDOWN_MESSAGE: &str = "ServerShutdown+ServerShutdownMessage";
const SERVER_SHUTDOWN_CHANNEL: u8 = 4;
/// `RoundRestartType.RegularRestart`: only the type byte follows.
const REGULAR_RESTART: u8 = 0;
/// `RoundRestartType.ServerRebootRestart`: a delay byte follows.
const SERVER_REBOOT_RESTART: u8 = 1;
/// `RoundRestartType.RedirectRestart`: a u16 port and a delay byte follow.
const REDIRECT_RESTART: u8 = 2;
/// `full_restart_rejoin_time`: seconds clients wait before rejoining a restarted server
/// (`RoundRestart` sends `_bootupTime ?? 25f` with the reboot restart message).
const FULL_RESTART_REJOIN_TIME: f32 = 25.0;
/// `Shutdown.InternalShutdown`: the game waits at least six times for 100 ms.
/// Keep a bounded delivery window for the shutdown notification as well.
const QUIT_DELAY: Duration = Duration::from_millis(600);

/// `LiteNetLib4MirrorTransport.ServerStop`: deliver what is queued (the `RoundRestart` message),
/// then send every client a Disconnect packet, so a stopping server does not leave players
/// waiting for the transport timeout.
fn disconnect_players(driver: &mut NetDriver) {
    if let Err(error) = driver.flush() {
        log(format!("network shutdown: queued-message flush failed ({:?})", error.kind()));
    }
    driver.mirror.disconnect_all();
    if let Err(error) = driver.flush() {
        log(format!("network shutdown: final disconnect flush failed ({:?})", error.kind()));
    }
}

/// Give the client time to process its shutdown or reconnect notice before transport closure.
/// A disconnect that overtakes a reconnect message would end reconnecting, so only those
/// still here after [`QUIT_DELAY`] are disconnected.
fn let_players_leave(driver: &mut NetDriver) {
    struct Leaving;
    impl NetHandler for Leaving {
        fn connection_request(&mut self, _: SocketAddr, _: &[u8], _: usize) -> RequestAnswer {
            RequestAnswer::Ignore
        }
    }
    let deadline = Instant::now() + QUIT_DELAY;
    while driver.mirror.connections().next().is_some() && Instant::now() < deadline {
        if let Err(error) = driver.flush() {
            log(format!("network shutdown: reconnect wait flush failed ({:?})", error.kind()));
            break;
        }
        if let Err(error) = driver.poll_receive(&mut Leaving) {
            log(format!("network shutdown: reconnect wait receive failed ({:?})", error.kind()));
            break;
        }
        #[cfg(not(feature = "network-thread-experiment"))]
        while driver.poll_owner_event().is_some() {}
        #[cfg(feature = "network-thread-experiment")]
        while driver.mirror.poll_owner_event().is_some() {}
        std::thread::sleep(POLL_INTERVAL);
    }
    disconnect_players(driver);
}

/// `ServerShutdown.Shutdown`: notify only ready clients and send no payload.
fn queue_server_shutdown_notice(server: &mut MirrorServer, now: f64) {
    let mut connections = Vec::new();
    server.ready_connections(&mut connections);
    let msg = pack(message_id(SERVER_SHUTDOWN_MESSAGE), &[]);
    for conn in connections {
        server.send_packed(conn, &msg, SERVER_SHUTDOWN_CHANNEL, now);
    }
}

fn finish_server_shutdown(driver: &mut NetDriver) {
    #[cfg(not(feature = "network-thread-experiment"))]
    let_players_leave(driver);
    #[cfg(feature = "network-thread-experiment")]
    match driver.shutdown(Duration::from_secs(2)) {
        Ok(report) => log(format!(
            "network shutdown: {} reliable bytes outstanding, {} discarded bytes, {} rejected reliable commands, deadline expired: {}",
            report.outstanding_reliable_bytes,
            report.discarded_reliable_bytes,
            report.rejected_reliable_commands,
            report.deadline_expired
        )),
        Err(error) => log(format!("network shutdown failed: {error}")),
    }
}

/// `RoundRestartMessage.WriteSelf`: reconnect delay as one ceiling byte in [0, 255].
fn restart_delay_byte(delay: f32) -> u8 {
    delay.clamp(0.0, 255.0).ceil() as u8
}

enum OwnerQueueAdmission<'a> {
    Deferred,
    Eligible(Option<sl_dependencies::OwnerScope<'a>>),
    ScopeRejected(sl_dependencies::AccessViolation),
}

/// Keep the pending-work poll behind the world gate and any owner scope alive
/// until the caller has finished the automatic drain.
fn owner_queue_admission<'a>(
    restart_at: Option<f64>,
    physics_settled: bool,
    runtime: Option<&'a tick_runtime::TickRuntime>,
    owner: &'a sl_dependencies::OwnerToken,
    has_pending_work: impl FnOnce() -> bool,
) -> OwnerQueueAdmission<'a> {
    if restart_at.is_some() || !physics_settled || !has_pending_work() {
        return OwnerQueueAdmission::Deferred;
    }
    match runtime
        .map(|runtime| runtime.plugin_command_scope(owner))
        .transpose()
    {
        Ok(scope) => OwnerQueueAdmission::Eligible(scope),
        Err(err) => OwnerQueueAdmission::ScopeRejected(err),
    }
}

/// Admit an administrative round transition once. An in-process restart can wait in the
/// existing single request flag, letting the owner poll the outstanding collision build
/// with its original deadline. Whole-process restart and shutdown do not need that world.
fn take_admin_round_restart_request(
    pending: &mut bool,
    restart_scheduled: bool,
    physics_settled: bool,
    next_round: NextRoundAction,
) -> bool {
    if restart_scheduled {
        *pending = false;
        return false;
    }
    if !physics_settled && next_round == NextRoundAction::DoNothing {
        return false;
    }
    std::mem::take(pending)
}

/// Admit one complete owner tick only after the collision result has been installed.
/// Anchor simulation time on first readiness, even between scheduled ticks: loading
/// time must not be replayed as gameplay. Wall, network and idle cadence keep running.
fn take_gameplay_delta(
    last_simulation_time: &mut f64,
    simulation_now: f64,
    due: bool,
    physics_was_settled: bool,
    physics_settled: bool,
) -> Option<f64> {
    if !physics_settled {
        return None;
    }
    if !physics_was_settled {
        *last_simulation_time = simulation_now;
    }
    if !due {
        return None;
    }
    let dt = (simulation_now - *last_simulation_time).max(0.0);
    *last_simulation_time = simulation_now;
    Some(dt)
}

/// `ServerLogs.AppendLog` writes queued entries every 100 ms.
const SERVER_LOGS_FLUSH_INTERVAL: Duration = Duration::from_millis(100);
/// Keep transport and preauthentication responsive while idle without spinning at the game rate.
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(20);
const POLL_INTERVAL: Duration = Duration::from_millis(1);
/// Config file stamps (mtime + size) are sampled at 10 Hz. The debounce still governs reload
/// latency, and the reload verifies the bytes around the read.
const CONFIG_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// `ServerStatic.ProcessServerArgs` arguments followed by a separate value.
const OFFICIAL_ARGS_WITH_VALUE: [&str; 4] =
    ["-appdatapath", "-configpath", "-txbuffer", "-rxbuffer"];
const USAGE: &str =
    "usage: slrusted [--config FILE] [--bind IP] [--port N] [--data DIR] [--seed N] [--slots N] \
[--tickrate N] [--title TEXT] [--offline]

Settings come from the config file (slrusted.toml by default, created with every setting
documented when missing); the flags override it.";

fn round_seed(config: &Config) -> i32 {
    if config.generation_disabled() {
        return GENERATION_DISABLED_SEED;
    }
    config
        .seed()
        .unwrap_or_else(|| rand::thread_rng().gen_range(1..i32::MAX))
}

/// `ServerConfigSynchronizer` scene values from the config: the player list title, friendly
/// fire and the inventory limits (`RefreshCategoryLimits`/`RefreshAmmoLimits`).
fn scene_config(config: &Config) -> SceneConfig {
    use sl_game::inventory::item;
    let inv = &config.inventory;
    // ItemCategory 0..9 in enum order; categories without a standard limit get sbyte.MaxValue.
    let category_limits = vec![
        i8::MAX, // None
        inv.limit_category_keycard,
        inv.limit_category_medical,
        -1, // Radio
        inv.limit_category_firearm,
        inv.limit_category_grenade,
        inv.limit_category_scpitem,
        -1,      // SpecialWeapon (MicroHID)
        i8::MAX, // Ammo
        -1,      // Armor
    ];
    let ammo_limits = vec![
        (item::AMMO_9, inv.limit_ammo9x19),
        (item::AMMO_556, inv.limit_ammo556x45),
        (item::AMMO_762, inv.limit_ammo762x39),
        (item::AMMO_44CAL, inv.limit_ammo44cal),
        (item::AMMO_12GAUGE, inv.limit_ammo12gauge),
    ];
    SceneConfig {
        player_list_title: config.lobby.player_list_title.clone(),
        friendly_fire: config.gameplay.friendly_fire,
        category_limits,
        ammo_limits,
    }
}

/// The configured inventory limits for `Inventories` (only the keys with a standard limit;
/// `InventoryLimits.GetCategoryLimit` reads the rest from the synchronizer's list).
fn config_limits(config: &Config) -> sl_game::inventory::ConfigLimits {
    use sl_game::inventory::{category, item};
    let inv = &config.inventory;
    let mut limits = sl_game::inventory::ConfigLimits::default();
    limits
        .categories
        .insert(category::KEYCARD, inv.limit_category_keycard);
    limits
        .categories
        .insert(category::MEDICAL, inv.limit_category_medical);
    limits
        .categories
        .insert(category::SCP_ITEM, inv.limit_category_scpitem);
    limits
        .categories
        .insert(category::FIREARM, inv.limit_category_firearm);
    limits
        .categories
        .insert(category::GRENADE, inv.limit_category_grenade);
    limits.ammo.insert(item::AMMO_9, inv.limit_ammo9x19);
    limits.ammo.insert(item::AMMO_556, inv.limit_ammo556x45);
    limits.ammo.insert(item::AMMO_762, inv.limit_ammo762x39);
    limits.ammo.insert(item::AMMO_44CAL, inv.limit_ammo44cal);
    limits
        .ammo
        .insert(item::AMMO_12GAUGE, inv.limit_ammo12gauge);
    limits
}

/// PB1 uses one byte: 0..=254 is in progress, 255 is complete. Rust's background collision
/// build only reports its completion, so do not make up intermediate percentages.
#[derive(Default)]
struct SceneLoadProgress {
    last_broadcast: Option<(u8, f64)>,
}

impl SceneLoadProgress {
    fn value(loaded: bool) -> u8 {
        if loaded { u8::MAX } else { 0 }
    }

    fn packet(loaded: bool) -> Vec<u8> {
        pack(message_id(SERVER_SCENE_MESSAGE), &[Self::value(loaded)])
    }

    fn send_current(server: &mut MirrorServer, conn: ConnectionId, loaded: bool, now: f64) {
        server.send_packed(conn, &Self::packet(loaded), RELIABLE, now);
    }

    fn update(&mut self, server: &mut MirrorServer, loaded: bool, now: f64) {
        let value = Self::value(loaded);
        if self
            .last_broadcast
            .is_some_and(|(previous, sent)| previous == value || now - sent < f64::from(0.1_f32))
        {
            return;
        }
        self.broadcast(server, loaded, now);
    }

    fn broadcast(&mut self, server: &mut MirrorServer, loaded: bool, now: f64) {
        let packet = Self::packet(loaded);
        let connections: Vec<_> = server.connections().collect();
        for conn in connections {
            // Like Mirror SendToAll without sendToReadyOnly: clients still loading need it.
            server.send_packed(conn, &packet, RELIABLE, now);
        }
        self.last_broadcast = Some((Self::value(loaded), now));
    }
}

fn send_seed(server: &mut MirrorServer, conn: ConnectionId, seed: i32, now: f64) {
    server.send_packed(
        conn,
        &pack(message_id(SEED_MESSAGE), &seed.to_le_bytes()),
        RELIABLE,
        now,
    );
}

/// The collision world with the `WallableSmallNodeRoomConnector` wall bitmasks detected against it
/// and the extracted collider file (the admin toys' bodies read their meshes and layers from it).
/// The trailing generation identifies the round the world was built for: a superseded
/// build (a faster restart started a newer one) must never be applied.
type CollisionWorld = (
    // A parsed file without a usable world is a fatal build failure.
    Option<sl_physics::PhysicsWorld>,
    Vec<(u32, u8)>,
    Arc<ColliderFile>,
    Option<sl_game::chopper::ChopperFile>,
    u64,
);

/// Monotonic collision-build generation. Every `load_collisions` claims the next value.
/// The worker checks it before expensive work and publication; it cannot interrupt a
/// running build. The owner defers another in-process restart until physics is settled.
static COLLISION_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn current_collision_generation() -> u64 {
    COLLISION_GENERATION.load(std::sync::atomic::Ordering::Relaxed)
}

/// Builds the collision world in the background (it takes a moment); it arrives on the channel
/// together with the `WallableSmallNodeRoomConnector` wall bitmasks detected against it.
#[allow(clippy::too_many_arguments)]
fn load_collisions(
    path: PathBuf,
    facility: sl_mapgen::Facility,
    owners: HashMap<(usize, String), u32>,
    duplicate_owners: sl_game::collision::DuplicateOwners,
    source_owners: sl_game::collision::SourceOwners,
    structures: Vec<sl_mapgen::SpawnedStructure>,
    chambers: Vec<(u32, String)>,
    door_panels: sl_game::collision::DoorPanelMap,
    locker_panels: Vec<sl_game::lockers::LockerPanel>,
    physics_executor: Option<PhysicsExecutor>,
) -> Option<mpsc::Receiver<CollisionWorld>> {
    if !path.exists() {
        log("no world/colliders.json: walls do not block sight (re-run tools/asset-extract)");
        return None;
    }
    let chopper_path = path.parent().map(|p| p.join("chopper.json"));
    let generation = COLLISION_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    let (tx, rx) = mpsc::channel();
    if let Err(e) = std::thread::Builder::new()
        .name("Collision world".into())
        .spawn(move || {
        // A superseded worker can skip work it has not started yet.
        if current_collision_generation() != generation {
            return;
        }
        let started = Instant::now();
        let chopper = chopper_path.as_ref().and_then(|p| {
            match sl_game::chopper::ChopperFile::load(p) {
                Ok(file) => Some(file),
                Err(e) => {
                    log(format!("chopper animation not loaded: {e}"));
                    None
                }
            }
        });
        let extras = sl_game::collision::Extras {
            structures: &structures,
            chambers: &chambers,
            door_panels: Some(&door_panels),
            duplicate_owners: Some(&duplicate_owners),
            source_owners: Some(&source_owners),
            locker_panels: Some(&locker_panels),
            chopper: chopper.as_ref(),
        };
        match ColliderFile::load(&path) {
            Err(e) => log(format!("collision world not loaded: {e}")),
            Ok(data) => {
            if !data.has_pit_killer_metadata() {
                log("WARNING: world/colliders.json lacks PitKiller metadata; lethal pit zones are unavailable. Regenerate it with tools/asset-extract/extract.py ... colliders");
            }
            // If superseded during parsing, do not start building the world.
            if current_collision_generation() != generation {
                return;
            }
            // A build panic must degrade exactly like a build Err (parsed file still
            // delivered for pocket/admin-toy resolution), not kill the thread into a
            // silent Disconnected with the file lost.
            let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                build_collisions_with_executor(
                    &data, &facility, &owners, extras, physics_executor.as_ref(),
                )
                .map(|(mut physics, missing)| {
                    let walls = sl_game::collision::detect_connector_walls(
                        &data,
                        &facility,
                        &owners,
                        &mut physics,
                    );
                    (physics, missing, walls)
                })
            }));
            match built {
            Ok(Ok((physics, missing, walls))) => {
                if current_collision_generation() != generation {
                    return;
                }
                for m in &missing {
                    log(format!("WARNING: no colliders for {m}"));
                }
                // Rooms/connectors/elevators are mandatory geometry: a build that
                // silently lacks them is not a usable world (renamed/mismatched
                // extract). Deliver the parsed file with no world (fatal on receipt)
                // instead of settling gameplay on partial geometry.
                if missing
                    .iter()
                    .any(|m| m.starts_with("room:") || m.starts_with("connector:") || m.starts_with("elevator:"))
                {
                    log("collision physics build is missing mandatory room/connector/elevator colliders");
                    if current_collision_generation() == generation {
                        let _ = tx.send((None, Vec::new(), Arc::new(data), chopper, generation));
                    }
                    return;
                }
                log(format!(
                    "collision world: {} colliders, {} triangles ({} ms)",
                    physics.instances().len(),
                    physics.triangle_count(),
                    started.elapsed().as_millis()
                ));
                if let Some(dynamics) = physics.dynamics() {
                    log(format!(
                        "Rapier: {} map colliders, {} shared mesh variants, {} pickup/projectile prototypes, {} skipped shapes",
                        dynamics.collider_count(),
                        dynamics.shared_mesh_count(),
                        dynamics.pickup_prefab_count(),
                        dynamics.skipped_shape_count(),
                    ));
                } else {
                    log("no rigid-body data: regenerate world/colliders.json to enable Rapier");
                }
                if current_collision_generation() == generation {
                    let _ = tx.send((Some(physics), walls, Arc::new(data), chopper, generation));
                }
            }
            Ok(Err(e)) => {
                log(format!("collision physics build failed: {e}"));
                if current_collision_generation() == generation {
                    let _ = tx.send((None, Vec::new(), Arc::new(data), chopper, generation));
                }
            }
            Err(_) => {
                log("collision physics build panicked");
                if current_collision_generation() == generation {
                    let _ = tx.send((None, Vec::new(), Arc::new(data), chopper, generation));
                }
            }
            }
            }
            }
        })
    {
        log(format!(
            "could not start the collision world thread: {e}; walls and physics are unavailable this round"
        ));
        return None;
    }
    Some(rx)
}

/// The loaded TOML base plus what the command line and the game overlay need.
type LoadedConfig = (
    Config,
    PathBuf,
    std::collections::HashSet<String>,
    Vec<(String, String)>,
);

/// The configuration file, then command line overrides. Returns the TOML base (with the
/// --flag overrides applied), the path, the fields it contains (they win over
/// `config_gameplay.txt`) and the overrides themselves (re-applied after the game overlay,
/// so the command line always wins).
fn load_config() -> Result<LoadedConfig, Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Everything after a literal "--" is passthrough for the wrapper's child
    // (LocalAdmin forwards it verbatim); it is never ours to parse.
    let passthrough_at = args.iter().position(|a| a == "--").unwrap_or(args.len());
    if args[..passthrough_at]
        .iter()
        .any(|a| a == "--help" || a == "-h")
    {
        println!("{USAGE}");
        std::process::exit(0);
    }
    let mut requested_path = None;
    let mut overrides = Vec::new();
    // Single-dash arguments are the official server's (LocalAdmin passes them, some with a
    // value after them); ServerArgs reads those.
    let mut ours = Vec::new();
    let mut official = args.into_iter();
    while let Some(arg) = official.next() {
        if arg == "--" {
            break;
        }
        if let Some(path) = startup_profile_arg::take_startup_profile(&arg, &mut official)? {
            requested_path = Some(path);
            continue;
        }
        if arg.starts_with("--") || !arg.starts_with('-') {
            ours.push(arg);
        } else if OFFICIAL_ARGS_WITH_VALUE.contains(&arg.as_str()) {
            official.next();
        }
    }
    const KNOWN_VALUE_FLAGS: &[&str] = &[
        "--bind",
        "--port",
        "--slots",
        "--tickrate",
        "--data",
        "--seed",
        "--title",
    ];
    let mut it = ours.into_iter();
    while let Some(arg) = it.next() {
        if arg == "--offline" {
            overrides.push((arg, String::new()));
            continue;
        }
        if !KNOWN_VALUE_FLAGS.contains(&arg.as_str()) {
            // Unknown flag or stray value token: warn and skip instead of failing
            // startup (wrapper passthrough shapes must not crash-loop the server).
            eprintln!("warning: ignoring unrecognized argument '{arg}'");
            continue;
        }
        let value = it
            .next()
            .ok_or_else(|| format!("{arg} needs a value\n{USAGE}"))?;
        overrides.push((arg, value));
    }
    let create_if_missing = requested_path.is_none();
    let path = requested_path.unwrap_or_else(|| PathBuf::from("slrusted.toml"));
    let (text, created) = Config::read_startup_toml(&path, create_if_missing)?;
    let mut config = Config::parse(&text, &path.display().to_string())?;
    let sections = Config::keys(&text);
    if created {
        log(format!(
            "created {} with the default settings",
            path.display()
        ));
    } else {
        log(format!("loaded {}", path.display()));
    }
    let bad = |flag: &str, e: &dyn std::fmt::Display| format!("{flag}: {e}\n{USAGE}");
    for (flag, value) in &overrides {
        apply_override(&mut config, flag, value, &bad)?;
    }
    Ok((config, path, sections, overrides))
}

/// One command line override (`--bind`, `--port`, ...). Applied to the TOML base and again
/// after the game overlay, so the command line always wins over both files.
fn apply_override(
    config: &mut Config,
    flag: &str,
    value: &str,
    bad: &dyn Fn(&str, &dyn std::fmt::Display) -> String,
) -> Result<(), Box<dyn Error>> {
    match flag {
        "--bind" => config.network.bind = value.parse().map_err(|e| bad(flag, &e))?,
        "--port" => config.network.port = value.parse().map_err(|e| bad(flag, &e))?,
        "--slots" => config.network.slots = value.parse().map_err(|e| bad(flag, &e))?,
        "--tickrate" => config.network.tickrate = value.parse().map_err(|e| bad(flag, &e))?,
        "--offline" => config.network.online = false,
        "--data" => config.world.data = PathBuf::from(value),
        "--seed" => config.world.seed = value.parse().map_err(|e| bad(flag, &e))?,
        "--title" => config.lobby.player_list_title = value.to_owned(),
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

/// Resolve `FileManager`'s app folder, preserving explicit TOML and command-line paths.
fn configure_app_folder(
    config: &mut Config,
    toml_path: &std::path::Path,
    app_data_path: Option<&str>,
) -> Result<sl_config::AppFolderSource, Box<dyn Error>> {
    let text = std::fs::read_to_string(toml_path).unwrap_or_default();
    let (path, source) = sl_config::resolve_app_folder(
        &config.admin.app_folder,
        Config::sets_app_folder(&text),
        app_data_path.map(std::path::Path::new),
        &sl_config::default_app_folder(),
        std::path::Path::new("."),
    )?;
    config.admin.app_folder = path;
    Ok(source)
}

/// Logs what the game config sets that this server does not apply, and what it does not
/// know. Never silent: a typo in a key or an unsupported setting is visible in the console.
fn report_config_diagnostics(
    settings: &sl_config::gameplay::GameplaySettings,
    path: Option<&std::path::Path>,
) {
    let file = path.map_or_else(
        || "config_gameplay.txt".to_owned(),
        |p| p.display().to_string(),
    );
    for key in &settings.unknown {
        log_color(
            format!("{file}: unknown key '{key}' (ignored)"),
            ConsoleColor::Yellow,
        );
    }
    for key in &settings.invalid {
        log_color(
            format!("{file}: invalid value for '{key}', using the default"),
            ConsoleColor::Yellow,
        );
    }
    if !settings.unsupported_used.is_empty() {
        log_color(
            format!(
                "{file}: not ported yet, ignored: {}",
                settings.unsupported_used.join(", ")
            ),
            ConsoleColor::Yellow,
        );
    }
    if settings.crypto_debug_requested {
        log_color(
            "enable_crypto_debug is refused: this server never enables cryptography debug.",
            ConsoleColor::Yellow,
        );
    }
}

/// Values safe to show in `config value` and startup/reload diagnostics. Passwords and
/// arbitrary raw config values never enter this table.
fn effective_gameplay_values(
    settings: &sl_config::gameplay::GameplaySettings,
    sections: &std::collections::HashSet<String>,
    sources: &sl_config::reload::Sources,
    overrides: &[(String, String)],
) -> std::collections::HashMap<String, String> {
    let c = &settings.config;
    let yaml = load_gameplay_yaml(sources.gameplay.as_deref());
    let entries = [
        ("server_name", settings.server_name.clone(), None, None),
        (
            "player_list_title",
            c.lobby.player_list_title.clone(),
            Some("lobby.player_list_title"),
            Some("--title"),
        ),
        (
            "max_players",
            c.network.slots.to_string(),
            Some("network.slots"),
            Some("--slots"),
        ),
        (
            "server_tickrate",
            c.network.tickrate.to_string(),
            Some("network.tickrate"),
            Some("--tickrate"),
        ),
        (
            "friendly_fire",
            c.gameplay.friendly_fire.to_string(),
            Some("gameplay.friendly_fire"),
            None,
        ),
        (
            "lobby_waiting_time",
            c.lobby.waiting_time.to_string(),
            Some("lobby.waiting_time"),
            None,
        ),
        (
            "auto_round_restart_time",
            c.gameplay.auto_round_restart_time.to_string(),
            Some("gameplay.auto_round_restart_time"),
            None,
        ),
        (
            "map_seed",
            c.world.seed.to_string(),
            Some("world.seed"),
            Some("--seed"),
        ),
    ];
    entries
        .into_iter()
        .map(|(key, value, section, flag)| {
            let raw = yaml.as_ref().and_then(|y| y.try_get_string(key));
            let command = flag.filter(|f| overrides.iter().any(|(name, _)| name == f));
            let toml = section.filter(|s| sections.contains(*s));
            let invalid = settings.invalid.iter().any(|k| k == key);
            let game_value = raw.is_some_and(|v| !v.eq_ignore_ascii_case("default"));
            let source = if let Some(flag) = command {
                format!("command line {flag}")
            } else if let Some(section) = toml {
                format!("{} [{section}]", sources.toml.display())
            } else if key == "player_list_title" && !game_value {
                "server_name fallback".to_owned()
            } else if game_value && !invalid {
                sources
                    .gameplay
                    .as_ref()
                    .map_or_else(|| "game config".to_owned(), |p| p.display().to_string())
            } else {
                "game default".to_owned()
            };
            let ignored = if game_value && (command.is_some() || toml.is_some()) {
                "; game config value ignored because the selected source has higher priority"
            } else if invalid {
                "; invalid game config value ignored"
            } else {
                ""
            };
            (
                key.to_owned(),
                format!("{value} (source: {source}{ignored})"),
            )
        })
        .collect()
}

fn report_effective_gameplay(values: &std::collections::HashMap<String, String>) {
    let mut entries: Vec<_> = values.iter().collect();
    entries.sort_unstable_by_key(|(key, _)| *key);
    for (key, value) in entries {
        log(format!("config {key}: {value}"));
    }
}

/// `CustomLiteNetLib4MirrorTransport` settings from the game config on top of the TOML
/// authentication section.
fn preauth_config(
    config: &Config,
    overrides: &sl_config::gameplay::PreauthOverrides,
) -> PreauthConfig {
    use sl_auth::preauth::ChallengeType;
    let trusted_proxies: std::collections::HashSet<std::net::IpAddr> = overrides
        .trusted_proxies
        .iter()
        .filter_map(|s| match s.parse() {
            Ok(addr) => Some(addr),
            Err(_) => {
                log_color(
                    format!("Couldn't parse trusted proxy IP address: {s}"),
                    ConsoleColor::Red,
                );
                None
            }
        })
        .collect();
    PreauthConfig {
        online_mode: config.network.online,
        use_global_bans: config.authentication.use_global_bans,
        use_challenge: overrides.use_challenge,
        challenge_mode: match overrides.challenge_mode {
            1 => ChallengeType::Md5,
            2 => ChallengeType::Sha1,
            _ => ChallengeType::Reply,
        },
        challenge_base_length: overrides.challenge_base_length,
        challenge_secret_length: overrides.challenge_secret_length,
        challenge_window: Duration::from_secs(u64::from(overrides.challenge_window_secs)),
        challenge_clean_period: Duration::from_secs(u64::from(
            overrides.challenge_clean_period_secs,
        )),
        ip_rate_limiting: overrides.ip_rate_limiting,
        user_rate_limiting: overrides.user_rate_limiting,
        ip_rate_limit_window: Duration::from_secs(u64::from(overrides.ip_rate_limit_window_secs)),
        user_rate_limit_window: Duration::from_secs(u64::from(
            overrides.user_rate_limit_window_secs,
        )),
        rejection_threshold: overrides.rejection_threshold,
        issued_threshold: overrides.issued_threshold,
        delay_time: overrides.delay_time,
        geoblock_ignore_whitelisted: overrides.geoblock_ignore_whitelisted,
        use_reserved_slots: overrides.use_reserved_slots,
        reserved_slots: overrides.reserved_slots,
        trusted_proxies: (!trusted_proxies.is_empty()).then_some(trusted_proxies),
        ..Default::default()
    }
}

/// `CustomNetworkManager._CreateLobby`: starts the query server when enabled. A bad password
/// or bind address is logged by `QueryServer::start` and leaves it disabled.
fn start_query_server(
    game_port: u16,
    settings: &sl_console::QuerySettings,
) -> Option<sl_console::QueryServer> {
    let logger = LOGGER.get().cloned().unwrap_or_else(Logger::stdout);
    sl_console::QueryServer::start(game_port, settings, logger)
}

/// Forward the same formatted entries that `ServerLogs` wrote to disk.
fn forward_query_logs(query: Option<&sl_console::QueryServer>, lines: &[String]) {
    if let Some(query) = query {
        for line in lines {
            query.live_log(line);
        }
    }
}

/// Forwards flushed `ServerLogs` lines to query clients and `subscribe log` feeds.
fn deliver_log_lines(
    lines: &[String],
    requests: &sl_game::admin::Requests,
    auth: &mut sl_game::auth::Authentication,
    now: f64,
    mirror: &mut sl_net::MirrorServer,
    query: Option<&sl_console::QueryServer>,
) {
    forward_query_logs(query, lines);
    if lines.is_empty() {
        return;
    }
    if requests.log_feed_console {
        for line in lines {
            log(line);
        }
    }
    for line in lines {
        admin::send_feed_line(true, line, requests, auth, mirror, now);
    }
}

/// The raw `config_gameplay.txt` for `config value` (`None` without the file).
fn load_gameplay_yaml(path: Option<&std::path::Path>) -> Option<Arc<sl_admin::YamlConfig>> {
    let path = path?;
    sl_admin::YamlConfig::load(path).ok().map(Arc::new)
}

/// `TranslationReader.Refresh`: the server build always reads `Translations/en`. A missing
/// directory is logged once and leaves the defaults in place.
fn load_translations() -> Option<Arc<sl_game::translations::Translations>> {
    let root = PathBuf::from("Translations");
    match sl_game::translations::Translations::load(&root, sl_game::translations::DEFAULT_LANGUAGE)
    {
        Ok(t) if t.loaded() => {
            log(format!(
                "translations loaded from {}",
                t.dir()
                    .map_or_else(|| "?".to_owned(), |p| p.display().to_string())
            ));
            Some(Arc::new(t))
        }
        Ok(_) => {
            log("no Translations/en directory: server texts use their built-in defaults");
            None
        }
        Err(e) => {
            log(format!("translations not loaded: {e}"));
            None
        }
    }
}

/// `QueryUser.HandleMessage` → `ServerConsole.EnterCommand(command, QueryCommandSender)`:
/// the same dispatcher the console uses, with the query client's own permissions.
fn run_query_command(ctx: &mut Ctx, command: sl_console::QueryCommand) {
    let sender = Sender::Query(admin::QuerySender {
        client: command.client,
        sender_id: command.sender_id.clone(),
        permissions: command.permissions,
        kick_power: command.kick_power,
        flags: command.flags,
    });
    let line = command.command.trim();
    if line.is_empty() {
        return;
    }
    // ServerConsole.EnterCommand: '!' goes to the Central Server (not supported here).
    if line.starts_with('!') && line.len() > 1 {
        ctx.print(
            &sender,
            "Central server commands are not supported by this server.",
        );
        return;
    }
    let admin_chat = line.starts_with('@');
    if (line.starts_with('/') || admin_chat) && line.len() > 1 {
        if admin_chat {
            admin::chat::process_admin_chat(ctx, &sender, &line[1..]);
            return;
        }
        let query = line[1..].trim_start_matches('$');
        if query.is_empty() {
            ctx.print(&sender, "Command cant be empty!");
            return;
        }
        admin::process_query(ctx, &sender, query);
        return;
    }
    // GameCore.Console.TypeCommand: a console command, answered with Print.
    ctx.handler = admin::HandlerKind::GameConsole;
    let args = sl_game::admin::text::split_query(line);
    let Some(first) = args.first() else {
        return;
    };
    let Some(command_def) = ctx.handlers.game_console.get(first) else {
        ctx.print(&sender, &format!("Command {first} does not exist!"));
        return;
    };
    let args: Vec<&str> = args[1..].iter().map(String::as_str).collect();
    let (success, response) = (command_def.run)(&args, &sender, ctx);
    let response = sl_game::admin::text::close_all_rich_text_tags(&response);
    if !response.trim().is_empty() {
        ctx.print(&sender, &response);
        let _ = success;
    }
}

/// `ConfigFile.ReloadGameConfigs` + `OnConfigReloaded`: applies a validated candidate.
/// Live settings take effect at once; restart-required ones are logged and deferred. The
/// map is never regenerated and network sessions are never broken by a reload.
#[allow(clippy::too_many_arguments)]
fn apply_config_reload(
    mut candidate: sl_config::reload::Candidate,
    config: &mut Config,
    game_settings: &mut sl_config::reload::Candidate,
    sharing: &mut sl_config::sharing::Sharing,
    session: &mut Session,
    doors: &mut Doors,
    world: &mut World,
    server: &mut MirrorServer,
    idle: &mut IdleMode,
    admin_data: &mut AdminData,
    roles: &mut ServerRoles,
    players: &mut Players,
    server_info: &mut admin::ServerInfo,
    auth: &mut Authentication,
    preauth: &mut Preauth,
    requests: &mut Requests,
    query_server: &mut Option<sl_console::QueryServer>,
    console: &Console,
    config_sources: &sl_config::reload::Sources,
    cli_overrides: &[(String, String)],
    join_order: &[ConnectionId],
    schema: &Arc<Schema>,
    templates: &Templates,
    round_reloading: bool,
) {
    let change = sl_config::reload::classify(config, &candidate.settings.config);
    for name in &change.restart_required {
        log_color(
            format!("config reload: {name} changed; it applies after a server restart"),
            ConsoleColor::Yellow,
        );
    }
    let mut next = candidate.settings.config.clone();
    // Keep the actual live resources consistent with the reported restart requirement.
    next.network.bind = config.network.bind;
    next.network.port = config.network.port;
    next.network.online = config.network.online;
    if next.network.online && !next.authentication.use_global_bans {
        log("config reload: Online Mode requires use_global_bans = true");
        next.authentication.use_global_bans = true;
    }
    next.central_server = config.central_server.clone();
    next.world.data = config.world.data.clone();
    next.world.generation = config.world.generation;
    next.slforge = config.slforge.clone();
    next.admin.app_folder = config.admin.app_folder.clone();
    candidate.settings.config = next.clone();

    // The session's live gameplay settings (lobby timer, stamina, waves, DMS, FF...).
    session.reload_gameplay_config(session_config(&next));
    session.configure_waves(next.respawning.enabled(), next.respawning.primary_sizes());
    session.set_tickrate(next.network.tickrate);
    session
        .round
        .set_reserved_max_players(next.network.slots as usize);
    if let Some(inventories) = session.inventories_mut() {
        inventories.set_config_limits(config_limits(&next));
    }
    // ServerConfigSynchronizer: the title, friendly fire and the limits clients read.
    let scene = scene_config(&next);
    if let Some(template) = templates
        .scene
        .iter()
        .find(|t| t.behaviour_index("ServerConfigSynchronizer").is_some())
    {
        let ids: Vec<u32> = world
            .objects()
            .filter(|(_, o)| o.scene_id == template.scene_id)
            .map(|(id, _)| id)
            .collect();
        for net_id in ids {
            let _ = sl_game::objects::refresh_config_synchronizer(template, net_id, &scene, world);
        }
    }
    // Warhead config and the gate locks of a running countdown.
    let w = &next.warhead;
    session.reload_warhead_config(
        sl_game::warhead::Config {
            start_duration: w.warhead_tminus_start_duration,
            cooldown: f64::from(w.warhead_cooldown),
            open_doors: w.open_doors_on_countdown,
            lock_gates: w.lock_gates_on_countdown,
            isolate_checkpoints: w.isolate_zones_on_countdown,
            auto_start: w.auto_warhead_start_minutes * 60.0,
            auto_lock: w.auto_warhead_lock,
        },
        world,
        doors,
    );
    // Idle mode and the transport's live rates.
    idle.set_settings(IdleSettings {
        enabled: next.idle.idle_mode_enabled,
        idle_time_ms: next.idle.idle_mode_time,
        preauth_time_ms: next.idle.idle_mode_preauth_time,
        tickrate: next.idle.idle_mode_tickrate,
    });
    idle.set_normal_tickrate(next.network.tickrate);
    let reserved_wanted = candidate.settings.preauth().reserved_slots;
    preauth.config.reserved_slots = reserved_wanted;
    server.set_live_config(
        next.network.tickrate,
        ServerConfig::connections_for(
            next.network.slots as usize,
            reserved_slots(admin_data, reserved_wanted),
        ),
    );
    // Authentication settings (not the online mode or the key: those need a restart).
    auth.settings.timeout = next.authentication.timeout;
    auth.settings.use_global_bans = next.authentication.use_global_bans;
    auth.settings.global_mutes_voicechat = next.authentication.global_mutes_voicechat;
    auth.settings.global_mutes_intercom = next.authentication.global_mutes_intercom;
    auth.settings.hide_patreon_badges_by_default =
        next.authentication.hide_patreon_badges_by_default;
    auth.settings.hide_staff_badges_by_default = next.authentication.hide_staff_badges_by_default;
    auth.settings.hide_management_badges_by_default =
        next.authentication.hide_management_badges_by_default;
    auth.settings.enforce_same_ip = next.authentication.enforce_same_ip;
    auth.settings.skip_enforcement_for_local = next.authentication.skip_enforcement_for_local;
    auth.settings.allow_same_account = next.authentication.same_account_joining;
    let pa = preauth_config(&next, candidate.settings.preauth());
    preauth.config.use_challenge = pa.use_challenge;
    preauth.config.challenge_mode = pa.challenge_mode;
    preauth.config.challenge_base_length = pa.challenge_base_length;
    preauth.config.challenge_secret_length = pa.challenge_secret_length;
    preauth.config.challenge_window = pa.challenge_window;
    preauth.config.challenge_clean_period = pa.challenge_clean_period;
    preauth.config.ip_rate_limiting = pa.ip_rate_limiting;
    preauth.config.user_rate_limiting = pa.user_rate_limiting;
    preauth.config.ip_rate_limit_window = pa.ip_rate_limit_window;
    preauth.config.user_rate_limit_window = pa.user_rate_limit_window;
    preauth.config.rejection_threshold = pa.rejection_threshold;
    preauth.config.issued_threshold = pa.issued_threshold;
    preauth.config.delay_time = pa.delay_time;
    preauth.config.geoblock_ignore_whitelisted = pa.geoblock_ignore_whitelisted;
    preauth.config.use_reserved_slots = pa.use_reserved_slots;
    preauth.config.trusted_proxies = pa.trusted_proxies;
    preauth.config.use_global_bans = next.authentication.use_global_bans;
    // Admin settings and the sharing layout; the lists are re-read from their (new) paths.
    roles.rate_limit = (
        next.admin.ratelimit_commands_threshold,
        f64::from(next.admin.ratelimit_commands_window),
    );
    roles.rate_limit_kick = next.admin.ratelimit_kick;
    if candidate.sharing != *sharing {
        *sharing = candidate.sharing.clone();
        if let Some(paths) = &admin_data.paths {
            session.set_scp_tickets_file(Some(sharing.scp_tickets_file(&paths.config)));
            let moved = sharing.admin_paths(paths);
            admin_data.paths = Some(moved.clone());
            for e in admin_data.reload_paths(moved, next.admin.enable_whitelist, Utc::now()) {
                log_color(e, ConsoleColor::Red);
            }
        }
        if let Err(e) = admin_data
            .permissions
            .reload_with_sharing(sharing.group_sharing())
        {
            log_color(format!("permissions reload: {e}"), ConsoleColor::Red);
        }
    } else {
        for e in admin_data.reload(next.admin.enable_whitelist, Utc::now()) {
            log_color(e, ConsoleColor::Red);
        }
    }
    for w in admin_data.permissions.warnings() {
        log_color(w, ConsoleColor::Yellow);
    }
    players.override_password_enabled = admin_data.permissions.override_enabled();
    // The Remote Admin view of the server.
    server_info.tickrate = next.network.tickrate;
    server_info.max_players = u32::from(next.network.slots);
    server_info.server_name = candidate.settings.server_name.clone();
    server_info.whitelist = next.admin.enable_whitelist;
    server_info.contact_email = next.admin.contact_email.clone();
    server_info.config_seed = next.world.seed;
    server_info.gameplay_config = load_gameplay_yaml(config_sources.gameplay.as_deref());
    server_info.effective_gameplay = effective_gameplay_values(
        &candidate.settings,
        &candidate.toml_keys,
        config_sources,
        cli_overrides,
    );
    report_effective_gameplay(&server_info.effective_gameplay);
    server_info.query_enabled = candidate.settings.query.enabled;
    server_info.query_port_shift = candidate.settings.query.port_shift;
    server_info.bans = admin::BanSettings {
        ip_banning: next.admin.ip_banning,
        gban_ban_ip: next.admin.gban_ban_ip,
        broadcast_kicks: next.admin.broadcast_kicks,
        broadcast_kick_text: next.admin.broadcast_kick_text.clone(),
        broadcast_kick_duration: next.admin.broadcast_kick_duration,
        broadcast_bans: next.admin.broadcast_bans,
        broadcast_ban_text: next.admin.broadcast_ban_text.clone(),
        broadcast_ban_duration: next.admin.broadcast_ban_duration,
        ..Default::default()
    };
    // QueryServer.ReloadConfig: the running server keeps its listeners and password (a
    // change of those needs a restart); permissions, limits and timeouts apply live.
    // Enabling the query server from a reload starts it (the game reads enable_query at
    // startup only; starting it here is SLRusted's hot-reload extension).
    if candidate.settings.query != game_settings.settings.query {
        let old = &game_settings.settings.query;
        let new = &candidate.settings.query;
        if query_server.is_none() && new.enabled {
            *query_server = start_query_server(config.network.port, new);
            if let Some(query) = query_server {
                console.logger().add_output(query.console_output());
                requests.query_feeds = query.feed_subscriptions();
            }
        } else if old.enabled != new.enabled
            || old.administrator_password != new.administrator_password
            || old.bind_ip1 != new.bind_ip1
            || old.bind_ip2 != new.bind_ip2
            || old.port_shift != new.port_shift
            || old.rx_buffer_size != new.rx_buffer_size
            || old.hardened_delegation != new.hardened_delegation
        {
            log_color(
                "config reload: query startup settings changed; they apply after a server restart",
                ConsoleColor::Yellow,
            );
        }
        if let Some(query) = query_server {
            query.reload_config(new);
        }
    }
    // Permissions of connected players follow the reloaded groups.
    if !round_reloading {
        let mut ctx = Ctx {
            handlers: &Handlers::new(),
            handler: admin::HandlerKind::RemoteAdmin,
            invoked_as: String::new(),
            info: server_info,
            session,
            players,
            world,
            server,
            doors,
            auth,
            roles,
            data: admin_data,
            join_order,
            schema,
            now: 0.0,
            utc: Utc::now(),
            requests: &mut Requests::default(),
            query: query_server.as_ref(),
        };
        for &conn in join_order {
            admin::roles::refresh_permissions(&mut ctx, conn, false);
        }
        for (text, color) in ctx.requests.logs.drain(..) {
            log_color(text, color);
        }
    }
    let _ = console;
    *config = next;
    *game_settings = candidate;
    log("Configuration reloaded.");
}

/// The session's gameplay settings from the merged config (the same mapping `build_round`
/// uses at startup).
/// `ff_detector_*` (the `FriendlyFireConfig` statics) mapped onto the session's detector.
fn friendly_fire_config(src: &sl_config::FriendlyFire) -> sl_game::friendly_fire::Config {
    use sl_game::friendly_fire::{Action, Config as DetectorConfig, Detection};
    let detection = |enabled: bool,
                     action: &str,
                     kills: u32,
                     damage: u32,
                     ban_time: i64,
                     ban_reason: &str,
                     kill_reason: &str,
                     admin_message: &Option<String>,
                     broadcast: &Option<String>,
                     webhook: bool| Detection {
        enabled,
        action: Action::parse(action),
        kills,
        damage: damage as f32,
        ban_time,
        ban_reason: ban_reason.to_owned(),
        kill_reason: kill_reason.to_owned(),
        admin_message: admin_message.clone(),
        broadcast: broadcast.clone(),
        webhook,
    };
    let f = src;
    DetectorConfig {
        detectors: [
            detection(
                f.round_enabled,
                &f.round_action,
                f.round_kills,
                f.round_damage,
                f.round_ban_time,
                &f.round_ban_reason,
                &f.round_kill_reason,
                &f.round_admin_message,
                &f.round_broadcast_message,
                f.round_webhook,
            ),
            detection(
                f.life_enabled,
                &f.life_action,
                f.life_kills,
                f.life_damage,
                f.life_ban_time,
                &f.life_ban_reason,
                &f.life_kill_reason,
                &f.life_admin_message,
                &f.life_broadcast_message,
                f.life_webhook,
            ),
            detection(
                f.window_enabled,
                &f.window_action,
                f.window_kills,
                f.window_damage,
                f.window_ban_time,
                &f.window_ban_reason,
                &f.window_kill_reason,
                &f.window_admin_message,
                &f.window_broadcast_message,
                f.window_webhook,
            ),
            detection(
                f.spawn_enabled,
                &f.spawn_action,
                f.spawn_kills,
                f.spawn_damage,
                f.spawn_ban_time,
                &f.spawn_ban_reason,
                &f.spawn_kill_reason,
                &f.spawn_admin_message,
                &f.spawn_broadcast_message,
                f.spawn_webhook,
            ),
        ],
        explosion: detection(
            f.explosion_after_disconnecting_enabled,
            &f.explosion_after_disconnecting_action,
            0,
            0,
            f.explosion_after_disconnecting_ban_time,
            &f.explosion_after_disconnecting_ban_reason,
            &f.explosion_after_disconnecting_ban_reason,
            &f.explosion_after_disconnecting_admin_message,
            &f.explosion_after_disconnecting_broadcast_message,
            f.explosion_after_disconnecting_webhook,
        ),
        window: f64::from(f.window),
        spawn_window: f64::from(f.spawn_window),
        broadcast_time: f.broadcast_time,
        admin_chat_time: f.admin_chat_time,
        ignore_class_d: f.ignore_class_d,
        paused: false,
    }
}

fn session_config(config: &Config) -> sl_game::session::SessionConfig {
    sl_game::session::SessionConfig {
        online_mode: config.network.online,
        dms_enabled: config.warhead.dms_enabled,
        dms_activation_time: config.warhead.dms_activation_time,
        team_queue: config.roles.team_queue.clone(),
        allow_scp_overflow: config.roles.allow_scp_overflow,
        lobby_waiting_time: config.lobby.waiting_time,
        late_join_time: config.roles.late_join_time,
        friendly_fire: config.gameplay.friendly_fire,
        friendly_fire_multiplier: config.gameplay.friendly_fire_multiplier,
        player_list_title: config.lobby.player_list_title.clone(),
        ff_detector: friendly_fire_config(&config.ff_detector),
        spawn_protect: sl_game::spawn_protect::SpawnProtection {
            enabled: config.gameplay.spawn_protect_enabled,
            can_shoot: config.gameplay.spawn_protect_can_shoot,
            prevent_all: config.gameplay.spawn_protect_prevent_all,
            duration: config.gameplay.spawn_protect_time,
            teams: config.gameplay.spawn_protect_team.clone(),
        },
        end_round_on_one_player: config.gameplay.end_round_on_one_player,
        auto_round_restart_time: config.gameplay.auto_round_restart_time,
        keep_items_after_escaping: config.gameplay.keep_items_after_escaping,
        cuffed_escape_changes_team: config.gameplay.cuffed_escape_changes_team,
        allow_disarmed_interaction: config.gameplay.allow_disarmed_interaction,
        stamina: sl_game::motor::StaminaSettings {
            use_rate: config.gameplay.stamina_balance_use,
            spawn_immunity: config.gameplay.stamina_balance_immunity,
            regen_cooldown: config.gameplay.stamina_balance_regen_cd,
            regen_speed: config.gameplay.stamina_balance_regen_speed,
        },
        active_holiday: config.gameplay.active_holiday,
        afk_time: f64::from(config.gameplay.afk_time),
        afk_constantly_check: config.gameplay.afk_constantly_check,
        afk_kick_message: config.gameplay.afk_kick_message.clone(),
        intercom_cooldown: config.gameplay.intercom_cooldown,
        intercom_max_speech_time: config.gameplay.intercom_max_speech_time,
        disconnect_drop: config.gameplay.disconnect_drop,
        scp914_mode: config.gameplay.scp914_mode,
        scp953_grapple_extra_decision_time: config.gameplay.scp953_grapple_extra_decision_time,
    }
}

/// The server console's output (`ServerConsole.AddLog`): LocalAdmin or stdout.
static LOGGER: OnceLock<Logger> = OnceLock::new();
/// `ServerConsole.ConsoleOutputs` lines, sent to the subscribed live feeds each frame.
static CONSOLE_FEED: OnceLock<Mutex<Vec<String>>> = OnceLock::new();

fn log(text: impl AsRef<str>) {
    log_color(text, ConsoleColor::Gray);
}

fn log_color(text: impl AsRef<str>, color: ConsoleColor) {
    monitor_telemetry::note_log(text.as_ref());
    match LOGGER.get() {
        Some(logger) => logger.log(text.as_ref(), color),
        None => println!("{}", text.as_ref()),
    }
}

fn send_code(code: OutputCode) {
    if let Some(logger) = LOGGER.get() {
        logger.send_code(code);
    }
}

fn log_idle_transition(transition: IdleTransition) {
    match transition {
        IdleTransition::Entered => {
            send_code(OutputCode::IdleEnter);
            log("Server has entered the idle mode.")
        }
        IdleTransition::Exited => {
            send_code(OutputCode::IdleExit);
            log("Server has exited the idle mode.")
        }
    }
}

/// What preauthentication needs to know about the server.
struct View<'a> {
    peers: usize,
    slots: usize,
    reserved_slots: usize,
    /// `BanHandler.QueryBan` drops expired bans as it reads, hence the cell.
    data: RefCell<&'a mut AdminData>,
    online: bool,
}

/// `CustomNetworkManager.reservedSlots`.
fn reserved_slots(admin_data: &AdminData, wanted: Option<u32>) -> usize {
    wanted.map_or_else(
        || admin_data.reserved_slots.users().count(),
        |slots| slots as usize,
    )
}

/// `BanDetails` as preauthentication reports it to the client.
fn ban_for_client(ban: sl_admin::BanDetails) -> BanDetails {
    BanDetails {
        expires: ban.expires,
        reason: ban.reason,
    }
}

impl ServerView for View<'_> {
    fn query_ban(
        &self,
        user_id: Option<&str>,
        ip: &str,
    ) -> std::io::Result<(Option<BanDetails>, Option<BanDetails>)> {
        self
            .data
            .borrow_mut()
            .bans
            .query_ban(user_id, Some(ip), Utc::now())
            .map(|(user, ip)| (user.map(ban_for_client), ip.map(ban_for_client)))
            .inspect_err(|_| log("reading the ban lists failed"))
    }
    fn is_whitelisted(&self, user_id: &str) -> bool {
        self.data.borrow().whitelist.is_whitelisted(user_id)
    }
    fn is_on_whitelist(&self, user_id: &str) -> bool {
        self.data.borrow().whitelist.is_on_whitelist(user_id)
    }
    fn has_reserved_slot(&self, user_id: &str) -> bool {
        self.data
            .borrow()
            .reserved_slots
            .has_reserved_slot(user_id, self.online)
    }
    fn ban_team_slots(&self) -> bool {
        self.data.borrow().permissions.ban_team_slots()
    }
    fn ban_team_bypass_geo(&self) -> bool {
        self.data.borrow().permissions.ban_team_bypass_geo()
    }
    fn connected_peers(&self) -> usize {
        self.peers
    }
    fn slots(&self) -> usize {
        self.slots
    }
    fn reserved_slots(&self) -> usize {
        self.reserved_slots
    }
}

/// The driver's view of the game during one poll.
struct Frame<'a> {
    preauth: &'a mut Preauth,
    view: View<'a>,
    preauthenticated: &'a mut HashMap<SocketAddr, (Preauthenticated, Instant)>,
    world: &'a mut World,
    idle: &'a mut IdleMode,
}

impl NetHandler for Frame<'_> {
    fn connection_request(
        &mut self,
        addr: SocketAddr,
        data: &[u8],
        pending: usize,
    ) -> RequestAnswer {
        if let Some(transition) = self.idle.preauth_attempt(Instant::now()) {
            log_idle_transition(transition);
        }
        match self
            .preauth
            .process(addr, data, pending, Utc::now().timestamp(), &self.view)
        {
            Decision::Accept(p) => {
                // Entries whose connection never completed would otherwise accumulate
                // forever (one per source address). Token expiration alone is not a
                // bound (online tokens are unexpired by construction), so sweep by
                // insertion age too, and cap the map: beyond the cap new accepts are
                // simply not recorded (fail-closed for that connection's auth).
                if self.preauthenticated.len() >= 1024 {
                    let now = Utc::now().timestamp();
                    let aged_out = Instant::now() - Duration::from_secs(120);
                    self.preauthenticated.retain(|_, (p, inserted_at)| {
                        p.expiration > now && *inserted_at >= aged_out
                    });
                }
                if self.preauthenticated.len() < 8192 {
                    self.preauthenticated.insert(addr, (p, Instant::now()));
                }
                // Several may ask at once, before any of them is a connection.
                self.view.peers += 1;
                RequestAnswer::Accept
            }
            Decision::Reject { data, force } => {
                log(format!(
                    "rejected connection (reason {})",
                    data.first().copied().unwrap_or(0)
                ));
                RequestAnswer::Reject { data, force }
            }
            Decision::Ignore => RequestAnswer::Ignore,
        }
    }

    fn entity_states(&mut self, conn: ConnectionId, now: f64) -> Vec<mirror_proto::Message> {
        self.world.entity_states(conn, now)
    }
}

/// The send tick's view: only the entity states (no connection requests arrive here).
struct SendFrame<'a> {
    world: &'a mut World,
    runtime: Option<&'a mut tick_runtime::TickRuntime>,
}

impl NetHandler for SendFrame<'_> {
    fn connection_request(
        &mut self,
        _addr: SocketAddr,
        _data: &[u8],
        _pending: usize,
    ) -> RequestAnswer {
        RequestAnswer::Ignore
    }

    fn entity_states(&mut self, conn: ConnectionId, now: f64) -> Vec<mirror_proto::Message> {
        self.world.entity_states(conn, now)
    }

    fn entity_states_packed(&mut self, conn: ConnectionId, now: f64, emit: &mut dyn FnMut(&[u8])) {
        let executor = self
            .runtime
            .as_deref_mut()
            .map(|runtime| runtime as &mut dyn sl_net::world::EntityStateExecutor);
        self.world
            .entity_states_packed_with(conn, now, executor, emit);
    }
}

fn refresh_central_key(
    store: &TokenKeyStore,
    central: &CentralConfig,
) -> Result<TokenKey, sl_auth::central::CentralError> {
    let (key, saved) = store.refresh(central)?;
    log(format!(
        "Central Server {}: token key SHA-256 {}",
        central.server, key.sha256
    ));
    if let Err(error) = saved {
        log(format!(
            "could not cache the Central Server token key: {error}"
        ));
    }
    Ok(key)
}

fn refresh_central_directory(store: &TokenKeyStore, central: &mut CentralConfig) -> Duration {
    match store.refresh_directory(central) {
        Ok(saved) => {
            if let Err(error) = saved {
                log(format!(
                    "could not cache the Central Server directory: {error}"
                ));
            }
            DIRECTORY_REFRESH_INTERVAL
        }
        Err(error) => {
            log(format!(
                "could not refresh the Central Server directory: {error}"
            ));
            DIRECTORY_RETRY_DELAY
        }
    }
}

/// Refreshes discovery and token keys off the game loop on separate PB2 schedules.
fn spawn_key_refresh(
    store: TokenKeyStore,
    mut central: CentralConfig,
    key_delay: Duration,
    directory_delay: Duration,
    shutdown: Arc<std::sync::atomic::AtomicBool>,
    refresh: mpsc::Receiver<()>,
) -> std::io::Result<mpsc::Receiver<TokenKey>> {
    use std::sync::atomic::Ordering;
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("Central Server key refresh".into())
        .spawn(move || {
            let mut key_at = Instant::now() + key_delay;
            let mut directory_at = Instant::now() + directory_delay;
            let mut key_requested = false;
            while !shutdown.load(Ordering::Relaxed) {
                if Instant::now() >= directory_at {
                    let delay = refresh_central_directory(&store, &mut central);
                    directory_at = Instant::now() + delay;
                }
                let periodic = Instant::now() >= key_at;
                if (periodic || key_requested) && !shutdown.load(Ordering::Relaxed) {
                    match refresh_central_key(&store, &central) {
                        Ok(key) => {
                            if tx.send(key).is_err() {
                                return;
                            }
                        }
                        Err(error) => {
                            log(format!("getting the Central Server key failed: {error}"))
                        }
                    }
                    if periodic {
                        key_at = Instant::now() + REFRESH_INTERVAL;
                    }
                    key_requested = false;
                }
                let remaining = key_at
                    .min(directory_at)
                    .saturating_duration_since(Instant::now());
                match refresh.recv_timeout(Duration::from_millis(200).min(remaining)) {
                    Ok(()) => key_requested = true,
                    Err(mpsc::RecvTimeoutError::Timeout) => (),
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
        })?;
    Ok(rx)
}

#[cfg(feature = "profiling")]
#[global_allocator]
static PROFILE_ALLOCATOR: sl_profiling::CountingAllocator = sl_profiling::CountingAllocator;

const VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("SLRUSTED_GIT_COMMIT"),
    ")"
);

type CentralIpReply = Result<std::net::IpAddr, sl_auth::central::CentralError>;

fn poll_central_ip_lookup(
    pending: &mut Option<mpsc::Receiver<CentralIpReply>>,
) -> Option<CentralIpReply> {
    let result = match pending.as_ref()?.try_recv() {
        Ok(result) => result,
        Err(mpsc::TryRecvError::Empty) => return None,
        Err(mpsc::TryRecvError::Disconnected) => Err(sl_auth::central::CentralError::Http(
            "lookup worker stopped".to_owned(),
        )),
    };
    *pending = None;
    Some(result)
}

fn main() {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--version")
    {
        println!("slrusted {VERSION}");
        return;
    }
    #[cfg(feature = "profiling")]
    sl_profiling::mark_counting_allocator_installed();
    if let Err(e) = run() {
        eprintln!("slrusted: {e}");
        std::process::exit(1);
    }
}

/// Data that does not change between rounds. Parsing it on every fast restart blocks the
/// network thread long enough for clients to time out, so it is loaded once and cloned.
struct RoundAssets {
    data: PathBuf,
    items: ItemData,
    recipes: serde_json::Value,
    database: sl_world::ItemDatabase,
    poses: Option<sl_game::hitboxes::locomotion::LocomotionPoses>,
}

impl RoundAssets {
    fn load(data: &Path) -> Result<Self, Box<dyn Error>> {
        let items_json = std::fs::read_to_string(data.join("world/items.json"))?;
        let items = ItemData::parse(&items_json)?;
        let recipes = serde_json::from_str(&items_json)?;
        let database = sl_world::ItemDatabase::load(
            data.join("world/items.json"),
            data.join("schema/schema.json"),
        )?;
        let poses_path = data.join("world/hitbox_poses.json");
        let poses = match std::fs::read(&poses_path) {
            Ok(bytes) => match sl_game::hitboxes::locomotion::LocomotionPoses::parse(&bytes) {
                Ok(poses) => Some(poses),
                Err(error) => {
                    log(format!("WARNING: {}: {error}", poses_path.display()));
                    None
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                log(format!("WARNING: {}: {error}", poses_path.display()));
                None
            }
        };
        Ok(Self {
            data: data.to_owned(),
            items,
            recipes,
            database,
            poses,
        })
    }

    /// A config reload can point at a different data directory; rebuild the cache then.
    fn ensure(&mut self, data: &Path) -> Result<(), Box<dyn Error>> {
        if self.data != data {
            *self = Self::load(data)?;
        }
        Ok(())
    }
}

/// A pocket teleport whose trigger radius comes from the collider file. Collected
/// during `build_round` without parsing the file on the owner thread; registered when
/// the background collision world (which parsed the file exactly once) arrives.
struct PendingPocketTeleport {
    net_id: u32,
    template: sl_proto::ObjectTemplate,
    position: [f32; 3],
    rotation: [f32; 4],
    room_prefab: String,
    identity_path: String,
}

struct RoundScene {
    players: Players,
    session: Session,
    doors: Doors,
    distribution: Distribution,
    collisions: Option<mpsc::Receiver<CollisionWorld>>,
    pending_pocket_teleports: Vec<PendingPocketTeleport>,
}

#[allow(clippy::too_many_arguments)]
fn build_round(
    config: &Config,
    schema: &Arc<Schema>,
    templates: &Templates,
    mapgen: &MapGenData,
    assets: &RoundAssets,
    world: &mut World,
    server: &mut MirrorServer,
    seed: i32,
    now: f64,
    physics_executor: Option<&PhysicsExecutor>,
) -> Result<RoundScene, Box<dyn Error>> {
    let scene_config = scene_config(config);
    let scene = spawn_scene_objects(schema, &templates.scene, &scene_config, world, server, now)?;
    log(format!("spawned {} scene objects", scene.len()));

    // The facility: the client generates the same rooms from the seed; the server spawns their
    // networked objects and the room connectors.
    let holiday = match config.gameplay.active_holiday {
        1 => sl_mapgen::Holiday::Christmas,
        2 => sl_mapgen::Holiday::Halloween,
        3 => sl_mapgen::Holiday::AprilFools,
        _ => sl_mapgen::Holiday::None,
    };
    let generation_disabled = config.generation_disabled();
    let facility = if generation_disabled {
        // `GenerateLevel(false)`: no rooms or connectors exist, and none are registered
        // below. Scene objects above stay unconditional, as in the stock client.
        log("map generation disabled: no vanilla facility is built (seed -1 on the wire)");
        sl_mapgen::Facility {
            seed: GENERATION_DISABLED_SEED,
            ..Default::default()
        }
    } else {
        MapGenerator::new(mapgen)?
            .with_holiday(holiday)
            .generate(seed)
    };
    for warning in &facility.warnings {
        log(format!("map generation: {warning}"));
    }
    let (mut map, missing) = pb2_map_objects(&facility, templates);
    for m in &missing {
        log(format!("WARNING: no template for map object {m}"));
    }
    let mut door_id_clock = 0;
    apply_spawn_state(schema, &mut map, &mut door_id_clock)?;
    let map_count = map.len();
    let mut anchors = Vec::new();
    let mut warhead_objects = Vec::new();
    let mut facility_objects = Vec::new();
    let mut doors = Doors::new(schema.clone());
    // (prefab instance, identity path) -> net id, for the door panels of the collision world.
    let mut owners: HashMap<(usize, String), u32> = HashMap::new();
    // (prefab instance, identity path) -> every spawn of that identity; a prefab can hold two
    // same-named siblings (the surface gates' two `BlastDoor`s), which `owners` collapses.
    let mut duplicate_owners: sl_game::collision::DuplicateOwners = HashMap::new();
    let mut source_owners = sl_game::collision::SourceOwners::new();
    // net id -> identity path, for the pocket teleport trigger lookup.
    let mut facility_object_paths: HashMap<u32, String> = HashMap::new();
    let mut elevators = match ElevatorData::load(&config.world.data.join("world/elevators.json")) {
        Ok(data) => Elevators::new(data),
        Err(e) => {
            log(format!("no elevators ({e}): re-run tools/asset-extract"));
            Elevators::default()
        }
    };
    for o in map {
        let owner_key = (o.instance, o.path.clone());
        let has_waypoint = o.template.net_id_waypoint;
        let position = o.world_position;
        let net_id = world.spawn(server, o.object, None, now);
        if let Some(source) = o.source_key {
            source_owners.insert((o.instance, source), net_id);
        }
        facility_objects.push((
            net_id,
            o.template.clone(),
            o.world_position,
            o.world_rotation,
            Some(o.instance),
        ));
        duplicate_owners
            .entry(owner_key.clone())
            .or_default()
            .push((net_id, position));
        owners.insert(owner_key, net_id);
        facility_object_paths.insert(net_id, o.path.clone());
        doors.add(net_id, &o.template, o.world_position, o.world_rotation);
        doors.set_room(net_id, o.instance);
        if let Some(room) = facility.rooms.get(o.instance)
            && let Some(name) = schema.enum_name("MapGeneration.RoomName", i64::from(room.name))
        {
            doors.set_room_name(net_id, name);
        }
        doors.set_object_path(net_id, o.path.clone());
        elevators.add_door_with_world_scale(
            net_id,
            &o.template,
            o.world_position,
            o.world_rotation,
            o.world_scale,
        );
        if [
            sl_game::warhead::INTERNAL_PANEL,
            sl_game::warhead::ACTIVATION_PANEL,
            "BlastDoor",
        ]
        .iter()
        .any(|s| o.template.behaviour_index(s).is_some())
        {
            warhead_objects.push((
                net_id,
                o.template.clone(),
                o.world_position,
                o.world_rotation,
            ));
        }
        if has_waypoint {
            anchors.push((net_id, position));
        }
    }
    doors.initialize_airlocks(world, &owners);
    let release_file = config.world.data.join("world/emergency.json");
    if release_file.try_exists()? {
        let positions = facility_objects
            .iter()
            .map(|(id, _, pos, _, _)| (*id, *pos))
            .collect();
        let count =
            doors.bind_releases(&std::fs::read(release_file)?, &source_owners, &positions)?;
        log(format!("bound {count} emergency door releases"));
    }
    let waypoints = Waypoints::from_net_ids(anchors);
    // ElevatorManager.SpawnAllChambers, once the map is generated.
    for w in elevators.spawn_chambers(
        schema,
        templates,
        world,
        server,
        &mut rand::thread_rng(),
        now,
    ) {
        log(format!("WARNING: {w}"));
    }
    log(format!("{} elevator chambers", elevators.chamber_count()));
    log(format!(
        "generated {} rooms, spawned {map_count} map objects",
        facility.rooms.len()
    ));

    let player_config = PlayerConfig {
        slots: config.network.slots,
        ..Default::default()
    };
    let factory = PlayerFactory::new(
        schema.clone(),
        templates,
        player_config,
        config.gameplay.active_holiday,
    )?;
    let server_random = random_string(32);
    log("generated random salt");
    let mut players = Players::new(factory, server_random);
    players.spawn_host(world, server, now)?;

    let roles: Vec<HumanRoleData> = serde_json::from_str(&std::fs::read_to_string(
        config.world.data.join("world/roles.json"),
    )?)?;
    if !sl_game::spawnpoints::has_flamingo_relocation_metadata(&roles) {
        log(
            "WARNING: world/roles.json lacks SCP-1507 relocation metadata; special footsteps and SCP-939 ripples are unavailable for affected roles. Regenerate it with tools/asset-extract/extract.py ... roles",
        );
    }
    let mut spawnpoints = RoleSpawnpoints::new(&roles, &facility, &mut rand::thread_rng());
    if generation_disabled {
        // Without rooms every role handler is empty and assignment would silently keep the
        // previous position; a custom world must declare its spawnpoints instead.
        let custom = sl_game::spawnpoints::CustomSpawnpoints::load(
            &config.world.data.join("world/custom-spawnpoints.json"),
        )?;
        spawnpoints = spawnpoints.with_custom_spawnpoints(custom);
    }
    let round_start = templates
        .scene
        .iter()
        .zip(&scene)
        .find(|(t, _)| t.behaviour_index("GameCore.RoundStart").is_some())
        .map(|(t, id)| (*id, t.clone()));
    log(format!(
        "{} relative positioning waypoints",
        waypoints.len()
    ));
    let mut session = Session::new(
        session_config(config),
        schema.clone(),
        spawnpoints,
        waypoints,
        round_start,
        config.network.slots as usize,
    );
    session.set_tickrate(config.network.tickrate);
    // `ServerConfigSynchronizer.Singleton`: `setconfig` refreshes its SyncVars live.
    if let Some(template) = templates
        .scene
        .iter()
        .find(|t| t.behaviour_index("ServerConfigSynchronizer").is_some())
        && let Some((id, _)) = world
            .objects()
            .find(|(_, o)| o.scene_id == template.scene_id)
    {
        session.set_config_synchronizer(template.clone(), id);
    }
    // CassieTtsAnnouncer's clip database: the queue needs the durations to time announcements.
    match sl_game::cassie::Database::load(&config.world.data.join("world/cassie.json")) {
        Ok(db) => {
            log(format!("{} CASSIE lines", db.api_names().count()));
            session.set_cassie_database(db);
        }
        Err(e) => log(format!(
            "no CASSIE database ({e}): re-run tools/asset-extract cassie; \
             announcements will not play"
        )),
    }
    // At ParentRoomRegistration, the facility's original SCP-079 interactables already own IDs.
    let scp079_map_count = facility.rooms.iter().try_fold(0u16, |total, room| {
        total.checked_add(mapgen.room(&room.room).scp079_interactables?)
    });
    if scp079_map_count.is_none() {
        log("WARNING: missing SCP-079 interactable counts (re-run tools/asset-extract colliders)");
    }
    let (toys, missing_toys) = session.set_admin_toy_templates(templates, scp079_map_count);
    if missing_toys.is_empty() {
        log(format!("{toys} admin toy prefabs"));
    } else {
        log(format!(
            "WARNING: no usable admin toy prefab for {} (re-run tools/asset-extract identities)",
            missing_toys.join(", ")
        ));
    }
    session.configure_waves(
        config.respawning.enabled(),
        config.respawning.primary_sizes(),
    );
    if let Some((template, &id)) = templates
        .scene
        .iter()
        .zip(&scene)
        .find(|(t, _)| t.behaviour_index(sl_game::round_end::COMPONENT).is_some())
    {
        session.set_round_summary(id, template.clone(), now);
    }
    session.set_elevators(elevators);
    session.set_rooms(
        sl_game::zones::Rooms::new(&facility).with_nested_room_tp_anchors(&facility, mapgen),
    );
    match sl_game::chaoscar::arrival::Data::load(&config.world.data.join("world/chaoscar-arrival.json")) {
        Ok(data) => session.set_chaos_car_arrival(data),
        Err(error) => log(format!("CI arrival motion unavailable ({error}): re-run tools/asset-extract/chaoscar_arrival.py")),
    }
    // The connector transforms the SCP-106 pocket exit finder (and SCP-330's black candy) use.
    session.set_connectors(&facility);
    // The holiday NetworkBehaviours (SCP-956 pinata, SCP-559 cake): only when the server owner
    // opted into a holiday (the stock build compiles ActiveHoliday = None).
    if !generation_disabled && config.gameplay.active_holiday != sl_game::seasonal::holiday::NONE {
        let seasonal_path = config.world.data.join("world/seasonal.json");
        match sl_game::seasonal::SeasonalData::load(&seasonal_path) {
            Ok(data) => session.set_seasonal_data(data),
            Err(error) => log(format!(
                "WARNING: {}: {error} (re-run tools/asset-extract seasonal)",
                seasonal_path.display()
            )),
        }
        session.place_cake_spawnpoints();
        session.build_pinata_doors(&doors, world);
        let spawned = session.spawn_holiday_objects(seed, templates, world, server, now);
        log(format!("holiday objects spawned: {spawned:?}"));
    }
    if let Some(poses) = assets.poses.clone() {
        let roles = session.set_locomotion_poses(poses);
        log(format!(
            "hitbox locomotion captures for {roles} human roles"
        ));
    }
    for (template, &id) in templates.scene.iter().zip(&scene) {
        session.register_facility_object(
            id,
            template,
            template.local_position,
            template.local_rotation,
            None,
            world,
        );
        if template
            .behaviour_index(sl_game::warhead::COMPONENT)
            .is_some()
        {
            let w = &config.warhead;
            if !session.set_warhead(
                id,
                template,
                sl_game::warhead::Config {
                    start_duration: w.warhead_tminus_start_duration,
                    cooldown: f64::from(w.warhead_cooldown),
                    open_doors: w.open_doors_on_countdown,
                    lock_gates: w.lock_gates_on_countdown,
                    isolate_checkpoints: w.isolate_zones_on_countdown,
                    auto_start: w.auto_warhead_start_minutes * 60.0,
                    auto_lock: w.auto_warhead_lock,
                },
                world,
            ) {
                log("no Alpha Warhead scenarios: re-run tools/asset-extract identities");
            }
        }
        session.add_warhead_object(
            id,
            template,
            template.local_position,
            template.local_rotation,
            now,
        );
        if template
            .behaviour_index("PlayerRoles.PlayableScps.Trackers.LastHumanTracker")
            .is_some()
            && !session.set_last_human_tracker(id, template, world)
        {
            log(
                "LastHumanTracker scene object has no usable SyncVars: re-run tools/asset-extract identities",
            );
        }
    }
    session.set_pocket_exit_count(config.gameplay.pd_exit_count);
    let mut pending_pocket_teleports = Vec::new();
    for (id, template, position, rotation, room) in &facility_objects {
        session.register_facility_object(*id, template, *position, *rotation, *room, world);
        // PocketDimensionTeleport.OnTriggerEnter: the pocket room's trigger colliders, keyed by
        // the identity path the collider file records. The radius is resolved from the
        // collider file when the background build arrives (it parses the file exactly
        // once) instead of parsing it again synchronously on the owner thread here.
        if template
            .behaviour_index("PocketDimensionTeleport")
            .is_some()
            && let Some(path) = facility_object_paths.get(id)
            && let Some(room_index) = room
            && let Some(room) = facility.rooms.get(*room_index)
        {
            pending_pocket_teleports.push(PendingPocketTeleport {
                net_id: *id,
                template: template.clone(),
                position: *position,
                rotation: *rotation,
                room_prefab: room.room.clone(),
                identity_path: path.clone(),
            });
        }
    }
    for (id, template, position, rotation, _) in &facility_objects {
        if template
            .behaviour_index("Scp914.Scp914Controller")
            .is_some()
            && let Err(e) = session.add_scp914(*id, template, *position, *rotation)
        {
            log(format!("SCP-914 unavailable: {e}"));
        }
    }
    if config.warhead.dms_enabled && session.warhead().is_some_and(|w| !w.deadman_available()) {
        log("Deadman Switch scenario missing: re-run tools/asset-extract identities");
    }
    for (id, template, position, rotation) in warhead_objects {
        session.add_warhead_object(id, &template, position, rotation, now);
    }
    match templates.scene.iter().zip(&scene).find(|(t, _)| {
        t.behaviour_index(sl_game::decontamination::COMPONENT)
            .is_some()
    }) {
        Some((template, &id)) if session.set_decontamination(id, template) => {
            // DecontaminationController.Start: disable_decontamination. A disabled-generation
            // world has no LCZ rooms to decontaminate, so it is disabled there too.
            if config.gameplay.disable_decontamination || generation_disabled {
                session.set_decontamination_status(
                    sl_game::decontamination::Status::Disabled,
                    world,
                    &mut doors,
                );
                log("LCZ decontamination is disabled");
            }
        }
        _ => log("no LCZ decontamination phases: re-run tools/asset-extract identities"),
    }
    if let Some((template, &net_id)) = templates
        .scene
        .iter()
        .zip(&scene)
        .find(|(t, _)| t.behaviour_index("Broadcast").is_some())
    {
        session.set_decontamination_broadcast(sl_game::decontamination::AutoBroadcast {
            enabled: config.gameplay.auto_decon_broadcast_enabled,
            text: config.gameplay.auto_decon_broadcast_message.clone(),
            duration: config.gameplay.auto_decon_broadcast_time,
            net_id,
            component_index: template
                .behaviour_index("Broadcast")
                .expect("selected Broadcast template") as u8,
        });
    }

    let item_data = assets.items.clone();
    log(format!(
        "{} keycards, {} firearms",
        item_data.keycard_permissions.len(),
        item_data.firearms.len()
    ));
    let mut inventories = Inventories::new(item_data);
    inventories.set_item_list_catalog(
        assets
            .database
            .available(config.gameplay.active_holiday)
            .into_keys()
            .collect(),
    );
    inventories.set_config_limits(config_limits(config));
    session.set_scp914_recipes(sl_game::scp914::Recipes::from_items_value(&assets.recipes)?);
    let available = assets.database.available(0);
    for (&item_type, item) in &available {
        if let Some(t) = item
            .pickup
            .as_ref()
            .and_then(|p| p.asset_id)
            .and_then(|a| templates.prefabs.get(&a))
        {
            session.add_pickup_template(item_type, t.clone(), Some(item.weight.kg()));
        }
    }
    session.set_inventories(inventories);
    if let Err(error) =
        session.spawn_scp244b(&facility, &mut rand::thread_rng(), world, server, now)
    {
        log(format!("SCP-244b spawn: {error}"));
    }
    log(format!(
        "{} throwable grenades",
        session.set_grenade_templates(templates)
    ));
    // The distributors: structures (lockers, pedestals, wall medkits, generators, workstations),
    // locker contents and floor items. They run on UnityEngine.Random in the game, not the seed.
    let mut rng = sl_mapgen::DotNetRandom::new(rand::random());
    let structures = sl_mapgen::distribute_structures(mapgen, &facility, &mut rng)?;
    let structure_colliders = structures.clone();
    // The locker flaps: `locker_anim.json` holds the extracted chamber clips, and the panel set
    // turns them into this round's collision groups and world-space motions. Both the collision
    // world and the lockers need it before the distributor spawns any structure.
    let locker_animations = match sl_game::lockers::LockerAnimations::load(
        &config.world.data.join("world/locker_anim.json"),
    ) {
        Ok(animations) => animations,
        Err(e) => {
            log(format!(
                "no world/locker_anim.json ({e}): locker flaps stay at their closed pose \
                 (re-run tools/asset-extract lockers)"
            ));
            sl_game::lockers::LockerAnimations::default()
        }
    };
    let locker_panels = sl_game::lockers::LockerPanelSet::build(
        mapgen,
        &facility,
        &structure_colliders,
        &locker_animations,
    );
    let locker_panel_list = locker_panels.panels().to_vec();
    session.set_locker_panels(locker_panels);
    let contents = sl_mapgen::fill_lockers(
        &sl_mapgen::locker_instances(mapgen, &facility, &structures),
        &available,
        &mut rng,
    );
    let floor = sl_mapgen::distribute_items(mapgen, &facility, &available, &mut rng);
    let names = door_names(mapgen, &facility, &owners);
    doors.set_names(names.clone());
    let mut distribution = Distribution::new(structures, contents, names);
    let in_rooms = distribution.add_room_lockers(
        mapgen,
        &facility,
        templates,
        &owners,
        &mut session,
        world,
        server,
        now,
    );
    let placed = distribution.spawn(
        mapgen,
        schema,
        templates,
        floor,
        &mut session,
        world,
        server,
        now,
    );
    for w in std::mem::take(&mut distribution.warnings) {
        log(format!("WARNING: {w}"));
    }
    log(format!(
        "spawned {} structures, {} lockers ({} in rooms), {} pickups; {} wait for their doors",
        placed.structures,
        placed.lockers + in_rooms.lockers,
        in_rooms.lockers,
        placed.pickups + in_rooms.pickups,
        placed.waiting
    ));
    match Scp173Params::from_roles(&roles) {
        Some(p) => session.set_scp173(p),
        None => log("roles.json has no SCP-173 subroutines: re-run tools/asset-extract"),
    }
    match sl_game::scp049::Scp049Params::from_roles(&roles) {
        Some(p) => session.set_scp049(p),
        None => log("roles.json has no SCP-049 subroutines: re-run tools/asset-extract"),
    }
    match sl_game::scp0492::Scp0492Params::from_roles(&roles) {
        Some(p) => session.set_scp0492(p),
        None => log("roles.json has no SCP-049-2 subroutines: re-run tools/asset-extract"),
    }
    match sl_game::scp096::Scp096Params::from_roles(&roles) {
        Some(p) => session.set_scp096(p),
        None => log(
            "roles.json lacks SCP-096 head point or rage jump speed: re-run tools/asset-extract (roles)",
        ),
    }
    match sl_game::scp106::Scp106Params::from_roles(&roles) {
        Some(p) => session.set_scp106(p),
        None => log("roles.json has no SCP-106 stalk speed: re-run tools/asset-extract (roles)"),
    }
    match sl_game::scp939::Scp939Params::from_roles(&roles) {
        Some(p) => session.set_scp939(p),
        None => log("roles.json has no SCP-939 cloud instance: re-run tools/asset-extract (roles)"),
    }
    // SCP-953 (15.0): disguise registry + role params. Missing disguises.json
    // leaves the role unspawnable rather than guessing registry indices.
    let scp953_disguises: Vec<sl_game::scp953::DisguiseData> = {
        let path = config.world.data.join("world/disguises.json");
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| serde_json::from_value(v.get("disguises")?.clone()).ok())
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        }
    };
    match sl_game::scp953::Scp953Params::from_roles(&roles, scp953_disguises) {
        Some(p) => {
            session.set_scp953(p);
            match session.load_scp953_voice(&config.world.data.join("world")) {
                Ok(true) => log("SCP-953 voice events: loaded PB2 client registry metadata"),
                Ok(false) => {}
                Err(e) => log(format!("SCP-953 voice events unavailable: {e}. Re-run tools/asset-extract (scp953-voice)")),
            }
            match session.load_scp953_data(&config.world.data.join("world")) {
                Ok(model) => log(format!("SCP-953 terminal pose: loaded {model}")),
                Err(e) => log(format!(
                    "SCP-953 terminal physics unavailable: {e}. Regenerate the version-matched grapple data in tools/asset-extract"
                )),
            }
        }
        None => log("roles.json/disguises.json have no SCP-953 data: re-run tools/asset-extract"),
    }
    match sl_game::chaoscar::ChaosCarParams::from_roles(&roles) {
        Some(p) => session.set_chaoscar(p),
        None => log("roles.json has no DrivableChaosCar data: re-run tools/asset-extract (roles)"),
    }
    if let Some(t) = templates
        .prefabs
        .values()
        .find(|t| t.object == "Amnestic Cloud Hazard")
    {
        session.set_scp939_cloud_template(t.clone());
    }

    // SCP-079: the camera registry of this seed and the role's subroutine settings.
    let scp079_cameras = sl_game::scp079::Cameras::build(mapgen, &facility);
    log(format!(
        "{} SCP-079 map cameras, {} speakers",
        scp079_cameras.cameras().len(),
        scp079_cameras.map_count() as usize - scp079_cameras.cameras().len()
    ));
    match sl_game::scp079::Params::from_roles(&roles) {
        Some(p) => session.set_scp079(p, scp079_cameras),
        None => log("roles.json has no SCP-079 subroutines: re-run tools/asset-extract roles"),
    }
    // The recontainer of the HCZ_079 room: its gates and activator glass by hierarchy path.
    let mut recontainer_set = false;
    for (room_index, room) in facility.rooms.iter().enumerate() {
        let Some(data) = &mapgen.room(&room.room).scp079_recontainer else {
            continue;
        };
        let resolve = |path: &str| -> Option<u32> {
            owners
                .iter()
                .filter(|((instance, p), _)| {
                    *instance == room_index && (p == path || p.starts_with(&format!("{path}/")))
                })
                .max_by_key(|((_, p), _)| p.len())
                .map(|(_, id)| *id)
        };
        let gates: Vec<u32> = data
            .containment_gates
            .iter()
            .filter_map(|path| resolve(path))
            .collect();
        let glass = data.activator_glass.as_deref().and_then(resolve);
        if gates.is_empty() {
            log("WARNING: SCP-079 recontainer gates not found among the spawned objects");
            continue;
        }
        let recontainer = sl_game::scp079::recontainer::Recontainer::new(data, gates, glass);
        session.set_scp079_recontainer(recontainer, world, &mut doors);
        recontainer_set = true;
        break;
    }
    if !recontainer_set && !generation_disabled {
        log("WARNING: no SCP-079 recontainer (re-run tools/asset-extract colliders)");
    }

    match sl_game::scp3114::Scp3114Params::from_roles(&roles) {
        Some(p) => session.set_scp3114(p),
        None => log("roles.json has no SCP-3114 subroutines: re-run tools/asset-extract"),
    }
    match sl_game::scp1507::Scp1507Params::from_roles(&roles) {
        Some(p) => session.set_scp1507(p),
        None => log("roles.json has no SCP-1507 subroutines: re-run tools/asset-extract roles"),
    }
    session.set_ragdolls(Ragdolls::new(&roles, templates));
    if let Some(t) = templates
        .prefabs
        .values()
        .find(|t| t.object == "TantrumObj")
    {
        session.set_tantrum_template(t.clone());
    }
    if let Some(t) = templates
        .prefabs
        .values()
        .find(|t| t.object == "PrismaticCloud")
    {
        session.set_prismatic_cloud_template(t.clone());
    }
    // Explosion door damage measures the distance to the door object; doors never move.
    session.set_door_targets(doors.damageable_components());
    session.register_fog_doors(&doors);
    // Door panels are grouped by net id; the inner leaves of the custom elevator chambers use
    // their chamber's net id as the group, so they ride the chamber body and animate with it.
    let mut collision_panels = doors.panel_motions();
    collision_panels.extend(session.elevators().chamber_panel_motions());
    let collisions = load_collisions(
        config.world.data.join("world/colliders.json"),
        facility,
        owners,
        duplicate_owners,
        source_owners,
        structure_colliders,
        session.elevators().chamber_prefabs(),
        collision_panels,
        locker_panel_list,
        physics_executor.cloned(),
    );
    Ok(RoundScene {
        players,
        session,
        doors,
        distribution,
        collisions,
        pending_pocket_teleports,
    })
}

/// A successfully built world can still be unusable: a valid-but-empty file, or one
/// whose dynamics section is absent, must not settle gameplay as "ready". Returns the
/// fatal reason, if any.
fn collider_world_fatal_reason(
    physics: &sl_physics::PhysicsWorld,
    generation_disabled: bool,
) -> Option<&'static str> {
    if generation_disabled {
        // A custom world supplies its own geometry through toys and physics-only colliders;
        // an empty vanilla collision world is the expected starting state, not a data error.
        // A failed build (no world at all) is still fatal at the call site.
        return None;
    }
    if physics.instances().is_empty() || physics.triangle_count() == 0 {
        return Some("built world has no collision geometry");
    }
    if physics.dynamics().is_none() {
        return Some("built world has no rigid-body dynamics");
    }
    None
}

/// The pocket room's `PocketDimensionTeleport` trigger radius for one room prefab and
/// identity path, from the already-parsed collider file. The teleports are spheres;
/// without a matching trigger collider the teleport is absent.
fn pocket_teleport_radius(
    file: &ColliderFile,
    room_prefab: &str,
    identity_path: &str,
) -> Option<f32> {
    let colliders = file.prefabs.get(&format!("room:{room_prefab}"))?;
    // Reverse iteration: with duplicate identities the last collider wins, matching the
    // previous HashMap-building collection of these radii.
    colliders.iter().rev().find_map(|collider| {
        if !collider.trigger {
            return None;
        }
        let identity = collider.identity.as_ref()?;
        if !identity.contains("Teleport") || identity != identity_path {
            return None;
        }
        match collider.shape {
            sl_physics::data::ShapeData::Sphere { radius, .. } => Some(radius),
            _ => None,
        }
    })
}

const VC_PRIVACY: &str = "VoiceChat.VoiceChatPrivacySettings+VcPrivacyMessage";

// These have typed receive handlers below but are outside the ordinary gameplay export.
fn register_client_reports(server: &mut MirrorServer) {
    for name in [
        VC_PRIVACY,
        sl_game::sss::STATUS_REPORT,
        sl_game::voice::MESSAGE,
        sl_game::voice::GROUP_MUTE,
        sl_game::session::landline::SELF_REPORT,
    ] {
        server.register(message_id(name));
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    #[cfg(unix)]
    let shutdown_signal = {
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        for signal in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
            signal_hook::flag::register(signal, Arc::clone(&flag))?;
        }
        flag
    };
    // ServerStatic.ProcessServerArgs: what LocalAdmin passes (-console, -port, -appdatapath...).
    let server_args = ServerArgs::parse(std::env::args())?;
    let mut console = Console::from_args(&server_args)?;
    let _ = LOGGER.set(console.logger());
    let _ = CONSOLE_FEED.set(Mutex::new(Vec::new()));
    #[cfg(windows)]
    if let Err(error) = windows_shutdown_signal::install() {
        // A non-console launcher may not support console events. The ordinary
        // quit command still works, so do not abort an otherwise valid startup.
        log(format!("Windows console shutdown handler unavailable: {error}"));
    }
    if let Some(logger) = LOGGER.get() {
        logger.add_output(Box::new(|text, _| {
            if let Some(feed) = CONSOLE_FEED.get() {
                feed.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(text.to_owned());
            }
        }));
    }
    let (mut toml_base, toml_path, toml_keys, cli_overrides) = load_config()?;
    let app_folder_source = configure_app_folder(
        &mut toml_base,
        &toml_path,
        server_args.app_data_path.as_deref(),
    )?;
    let mut config = toml_base.clone();
    if let Some(port) = server_args.port {
        config.network.port = port;
    }
    if let Some(path) = &server_args.app_data_path {
        config.admin.app_folder = PathBuf::from(path);
    }
    log(format!("slrusted {VERSION}"));
    log(format!(
        "app folder: {} (source: {app_folder_source:?})",
        config.admin.app_folder.display()
    ));

    sl_config::ensure_hoster_policy(&config.admin.app_folder, std::path::Path::new("."))?;

    // GameCore.ConfigFile: config/<port>/config_gameplay.txt under the TOML settings, and
    // config_sharing.txt for the administrative files. -configpath overrides the per-port
    // directory (FileManager.SetConfigFolder).
    let config_folder = server_args
        .config_path
        .as_ref()
        .map(PathBuf::from)
        .filter(|p| p.is_dir());
    if let Some(path) = &server_args.config_path
        && !PathBuf::from(path).is_dir()
    {
        log(format!(
            "-configpath {path} is not an existing directory; using the per-port config folder"
        ));
    }
    let validate_configs = !server_args.disable_config_validation;
    let templates_dir = PathBuf::from("ConfigTemplates");
    let gameplay_path = match sl_config::gameplay::config_gameplay_path(
        &config.admin.app_folder,
        config.network.port,
        config_folder.as_deref(),
        templates_dir.is_dir().then_some(templates_dir.as_path()),
    ) {
        Ok((path, created)) => {
            if created {
                log(format!("created {}", path.display()));
            }
            Some(path)
        }
        Err(e) => {
            log(format!("Error during copying config file: {e}"));
            None
        }
    };
    let sharing_path = sl_config::sharing::config_sharing_path(
        &config.admin.app_folder,
        config.network.port,
        config_folder.as_deref(),
    )
    .ok();
    let config_sources = sl_config::reload::Sources {
        toml: toml_path,
        gameplay: gameplay_path,
        sharing: sharing_path,
    };
    // Precedence: command line > keys the TOML actually sets > config_gameplay.txt >
    // the game's getter defaults. The TOML base carries the --flag overrides already.
    let mut game_settings = sl_config::reload::load_candidate_with(
        &config_sources,
        &toml_base,
        &toml_keys,
        &config.admin.app_folder,
        config.network.port,
        config_folder.as_deref(),
        validate_configs,
    )?;
    report_config_diagnostics(&game_settings.settings, config_sources.gameplay.as_deref());
    let mut config = game_settings.settings.config.clone();
    // The command line wins over both files: re-apply the --flag overrides after the game
    // overlay (an empty TOML has no sections, so the overlay would otherwise reset them).
    let bad = |flag: &str, e: &dyn std::fmt::Display| format!("{flag}: {e}\n{USAGE}");
    for (flag, value) in &cli_overrides {
        apply_override(&mut config, flag, value, &bad)?;
    }
    // The official -port/-appdatapath win over both files.
    if let Some(port) = server_args.port {
        config.network.port = port;
    }
    if let Some(path) = &server_args.app_data_path {
        config.admin.app_folder = PathBuf::from(path);
    }
    game_settings.settings.config = config.clone();
    let effective_gameplay = effective_gameplay_values(
        &game_settings.settings,
        &game_settings.toml_keys,
        &config_sources,
        &cli_overrides,
    );
    report_effective_gameplay(&effective_gameplay);
    if !game_settings.toml_keys.is_empty() {
        let mut keys: Vec<_> = game_settings.toml_keys.iter().collect();
        keys.sort_unstable();
        log(format!(
            "Explicit TOML settings {keys:?} take priority over corresponding game config settings"
        ));
    }
    let sharing = game_settings.sharing.clone();
    let mut sharing = sharing;
    log(format!(
        "loaded {} (game config {})",
        config_sources.toml.display(),
        config_sources
            .gameplay
            .as_ref()
            .map_or_else(|| "not used".to_owned(), |p| p.display().to_string())
    ));

    let schema = Arc::new(Schema::load(&config.world.data.join("schema/schema.json"))?);
    let templates = Templates::load(&schema, &config.world.data.join("world/identities.json"))?;
    log(format!(
        "loaded the schema of SCP:SL {} and {} networked object templates",
        schema.game_version.as_deref().unwrap_or("?"),
        templates.scene.len() + templates.prefabs.len()
    ));

    // Online startup requires a usable key before opening the game socket.
    let shutdown = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut token_key = None;
    let mut key_updates = None;
    let (refresh_key, refresh_request) = mpsc::sync_channel(1);
    if config.network.online {
        if !config.authentication.use_global_bans {
            return Err("Online Mode requires authentication.use_global_bans = true".into());
        }
        let master = config.central_server.master_key_file.as_ref().ok_or(
            "Online Mode requires a Northwood-approved Central Server master public key in central_server.master_key_file",
        )?;
        let master = config_sources
            .toml
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(master);
        let store = TokenKeyStore::open(&master, &config.admin.app_folder)?;
        let mut central = CentralConfig::default();
        let (key, key_delay, directory_delay) = match store.load() {
            Ok(key) => {
                log(format!(
                    "cached Central Server token key SHA-256 {}",
                    key.sha256
                ));
                (key, Duration::ZERO, Duration::ZERO)
            }
            Err(error) if config.central_server.refresh_keys => {
                log(format!(
                    "Online Mode could not use the Central Server key cache: {error}"
                ));
                let directory_delay = refresh_central_directory(&store, &mut central);
                let key = refresh_central_key(&store, &central).map_err(|error| {
                    format!("Online Mode could not obtain a verified token key: {error}")
                })?;
                (key, REFRESH_INTERVAL, directory_delay)
            }
            Err(error) => {
                return Err(format!("Online Mode could not use the Central Server key cache: {error}; key refresh is disabled").into());
            }
        };
        token_key = Some(key.key);
        if config.central_server.refresh_keys {
            key_updates = Some(
                spawn_key_refresh(
                    store,
                    central,
                    key_delay,
                    directory_delay,
                    shutdown.clone(),
                    refresh_request,
                )
                .map_err(|error| {
                    format!("Online Mode could not start Central Server key refresh: {error}")
                })?,
            );
        }
    } else {
        log("offline mode: players are not authenticated");
    }

    let mut seed = round_seed(&config);
    log(format!("map seed {seed}"));

    let bind = config.bind_address();
    let server_config = ServerConfig {
        send_rate: config.network.tickrate,
        max_connections: ServerConfig::connections_for(config.network.slots as usize, 0),
        ..Default::default()
    };
    #[cfg(not(feature = "network-thread-experiment"))]
    let mut driver = NetDriver::bind_game_owner(bind, server_config)?;
    #[cfg(feature = "network-thread-experiment")]
    let mut driver = NetDriver::bind(bind, litenet::Config::default(), server_config)?;
    let mut slforge = match sl_config::slforge::Installation::prepare(
        &config.admin.app_folder,
        config.network.port,
        &config.slforge,
        &game_settings.toml_keys,
    ) {
        Ok(installation) => {
            if let Some(error) = &installation.embedded_root_refusal {
                log(format!(
                    "SLForge embedded scope refused: {error}; ordinary plugins unchanged"
                ));
            }
            slforge::Runtime::start(
                &installation.settings,
                installation.scopes,
                &mut driver.mirror,
            )
        }
        Err(error) => {
            log(format!("SLForge initialization failed: {error}"));
            None
        }
    };
    register_client_reports(&mut driver.mirror);
    for id in schema.game_message_ids() {
        driver.mirror.register(id);
    }

    // Local performance measurement and metrics export (off by default).
    let metrics = Arc::new(Metrics::default());
    metrics
        .network_transport_thread
        .set(u64::from(cfg!(feature = "network-thread-experiment")));
    metrics.set_enabled(config.metrics.enabled);
    driver.set_transport_metrics(metrics.clone())?;
    driver.mirror.set_metrics(metrics.clone());
    // Stoppable endpoint: dropping it when `run` returns (any exit path) signals the
    // accept loop and joins the thread instead of abandoning a detached listener.
    let mut _metrics_endpoint = None;
    if !config.metrics.prometheus_bind.is_empty() {
        let addr: SocketAddr = config.metrics.prometheus_bind.parse()?;
        match sl_metrics::http::spawn_endpoint(addr, metrics.clone()) {
            Ok(endpoint) => {
                log(format!(
                    "metrics endpoint on http://{}/metrics",
                    endpoint.addr()
                ));
                _metrics_endpoint = Some(endpoint);
            }
            Err(e) => log(format!("metrics endpoint not started: {e}")),
        }
    }
    let mut last_metrics_report = Instant::now();
    let mut replication_tick = sl_net::server::SendTickStats::default().tick;

    let mapgen = MapGenData::load(config.world.data.join("world/mapgen.json"))?;
    let mut world = World::new();
    let runtime_owner = sl_dependencies::OwnerToken::new();
    #[allow(unused_mut)]
    let mut capacity = sl_scheduler::CpuCapacity::detect_with_limitations();
    #[cfg(feature = "network-thread-experiment")]
    {
        capacity.capacity = capacity
            .capacity
            .after_reserving(0, 1)
            .ok_or("network thread requires one reserved CPU slot")?;
        log("experimental network thread reserves one CPU slot");
    }
    let (physics_executor, rapier_reserved_cores) =
        tick_runtime::start_rapier(config.runtime, capacity.capacity)?;
    let adaptive_physics = physics_executor.as_ref().is_some_and(|executor| {
        matches!(
            executor.mode(),
            sl_physics::dynamics::PhysicsMode::Parallel { .. }
        )
    });
    if let Some(executor) = &physics_executor {
        log(format!(
            "Rapier requested {} workers, executor {:?}, {rapier_reserved_cores} permanently reserved CPU slots, phase sharing {}",
            config.runtime.rapier_workers,
            executor.mode(),
            config.runtime.phase_aware_cpu,
        ));
    }
    let mut tick_runtime = match tick_runtime::TickRuntime::start(
        config.runtime,
        config.network.tickrate,
        rapier_reserved_cores,
        capacity,
        slforge::command_graph_accesses,
    ) {
        Ok(runtime) => runtime,
        Err(err) => {
            log(format!(
                "worker runtime unavailable, using sequential preparation: {err}"
            ));
            None
        }
    };
    if let Some(runtime) = &mut tick_runtime {
        runtime.set_compute_phase(
            physics_executor
                .as_ref()
                .and_then(PhysicsExecutor::compute_phase)
                .cloned(),
        );
        log(runtime.report());
    }
    let rapier_executor_workers = physics_executor
        .as_ref()
        .map_or(1, |executor| executor.mode().workers());
    let mut monitor_telemetry = monitor_telemetry::MonitorTelemetry::start(
        &config,
        rapier_reserved_cores,
        rapier_executor_workers,
        physics_executor
            .as_ref()
            .and_then(PhysicsExecutor::compute_phase)
            .cloned(),
    );
    let mut assets = RoundAssets::load(&config.world.data)?;
    let now = driver.now();
    let RoundScene {
        mut players,
        mut session,
        mut doors,
        mut distribution,
        mut collisions,
        mut pending_pocket_teleports,
    } = build_round(
        &config,
        &schema,
        &templates,
        &mapgen,
        &assets,
        &mut world,
        &mut driver.mirror,
        seed,
        now,
        physics_executor.as_ref(),
    )?;
    // Gameplay (movement/hitreg/explosions) must not run against a not-yet-arrived
    // collision world: without physics the motor accepts client positions as-is and
    // shots pass through walls. The round waits (network/preauth still run) until the
    // build lands. A build that definitively fails (no file, spawn failure, load or
    // build error, stale result, or timeout) is fatal: there is no safe degraded
    // gameplay without collision geometry, and retrying a deterministic file error
    // inside the process would only loop.
    if collisions.is_none() {
        return Err(
            "collision world unavailable: no surviving build channel (check world/colliders.json; regenerate with tools/asset-extract)"
                .into(),
        );
    }
    let mut physics_settled = false;
    let mut scene_load_progress = SceneLoadProgress::default();
    let mut collision_build_started = Instant::now();
    let monotonic_now = Instant::now();
    let mut idle = IdleMode::new(
        IdleSettings {
            enabled: config.idle.idle_mode_enabled,
            idle_time_ms: config.idle.idle_mode_time,
            preauth_time_ms: config.idle.idle_mode_preauth_time,
            tickrate: config.idle.idle_mode_tickrate,
        },
        monotonic_now,
    );
    idle.facility_loaded(monotonic_now);
    idle.set_normal_tickrate(config.network.tickrate);
    let mut join_order: Vec<ConnectionId> = Vec::new();

    // Remote Admin: groups, bans, lists and logs under the app folder, with config sharing.
    let mut admin_paths = AdminPaths::new(&config.admin.app_folder, config.network.port);
    if let Some(path) = &config_folder {
        // `FileManager.SetConfigFolder` strips trailing separators before storing the folder.
        admin_paths.set_config_folder(path);
    }
    let admin_paths = sharing.admin_paths(&admin_paths);
    log(format!(
        "Config files loaded from {}",
        admin_paths.config.display()
    ));
    let mut admin_data = AdminData::load_with_sharing(
        admin_paths,
        sharing.group_sharing(),
        config.admin.enable_whitelist,
        validate_configs,
        Utc::now(),
    )?;
    session.set_persistent_overwatch(admin_data.permissions.persistent_overwatch());
    if let Some(paths) = &admin_data.paths {
        session.set_scp_tickets_file(Some(sharing.scp_tickets_file(&paths.config)));
    }
    for w in admin_data.permissions.warnings() {
        log_color(w, ConsoleColor::Yellow);
    }
    let named_colors = match admin::roles::load_named_colors(
        &config.world.data.join("world/server_roles.json"),
    ) {
        Ok(colors) => colors,
        Err(e) => {
            log(format!(
                "no world/server_roles.json ({e}): badges use the default colour (re-run tools/asset-extract server_roles)"
            ));
            Vec::new()
        }
    };
    let mut roles = ServerRoles::new(named_colors);
    roles.metrics = Some(metrics.clone());
    players.override_password_enabled = admin_data.permissions.override_enabled();
    if let Some(refusal) = admin_data.permissions.override_refusal() {
        log(refusal);
    }
    roles.rate_limit = (
        config.admin.ratelimit_commands_threshold,
        f64::from(config.admin.ratelimit_commands_window),
    );
    roles.rate_limit_kick = config.admin.ratelimit_kick;
    let handlers = Handlers::new();
    let mut server_info = admin::ServerInfo {
        started: Instant::now(),
        tickrate: config.network.tickrate,
        tps: 0.0,
        port: config.network.port,
        seed,
        online: config.network.online,
        central_http_key_refresh: config.network.online && config.central_server.refresh_keys,
        central_http_listing: config.network.online && config.central_server.listing,
        max_players: u32::from(config.network.slots),
        server_name: game_settings.settings.server_name.clone(),
        whitelist: config.admin.enable_whitelist,
        args: std::env::args().skip(1).collect(),
        ip: config.network.bind.to_string(),
        config_seed: config.world.seed,
        contact_email: config.admin.contact_email.clone(),
        crypto_debug: config.authentication.enable_crypto_debug,
        bans: admin::BanSettings {
            ip_banning: config.admin.ip_banning,
            gban_ban_ip: config.admin.gban_ban_ip,
            broadcast_kicks: config.admin.broadcast_kicks,
            broadcast_kick_text: config.admin.broadcast_kick_text.clone(),
            broadcast_kick_duration: config.admin.broadcast_kick_duration,
            broadcast_bans: config.admin.broadcast_bans,
            broadcast_ban_text: config.admin.broadcast_ban_text.clone(),
            broadcast_ban_duration: config.admin.broadcast_ban_duration,
            ..Default::default()
        },
        gameplay_config: load_gameplay_yaml(config_sources.gameplay.as_deref()),
        effective_gameplay,
        query_enabled: game_settings.settings.query.enabled,
        query_port_shift: game_settings.settings.query.port_shift,
        translations: load_translations(),
        ..Default::default()
    };
    let mut requests = Requests::default();
    let mut central_ip_lookup = None;
    let mut restart_by_admin = false;
    let mut deferred_commands: Vec<String> = Vec::new();
    let mut deferred_query_commands: Vec<sl_console::QueryCommand> = Vec::new();
    let mut last_logs_flush = Instant::now();
    let log_start = sl_admin::logs::LogStartInfo::default();
    if let Err(e) = admin_data
        .logs
        .start_logging(chrono::Local::now().fixed_offset(), &log_start)
    {
        log(format!("server logs: {e}"));
    }
    send_code(OutputCode::RoundRestart);

    let auth_settings = AuthSettings {
        online_mode: config.network.online,
        timeout: config.authentication.timeout,
        use_global_bans: config.authentication.use_global_bans,
        global_mutes_voicechat: config.authentication.global_mutes_voicechat,
        global_mutes_intercom: config.authentication.global_mutes_intercom,
        hide_patreon_badges_by_default: config.authentication.hide_patreon_badges_by_default,
        hide_staff_badges_by_default: config.authentication.hide_staff_badges_by_default,
        hide_management_badges_by_default: config.authentication.hide_management_badges_by_default,
        enforce_same_ip: config.authentication.enforce_same_ip,
        skip_enforcement_for_local: config.authentication.skip_enforcement_for_local,
        allow_same_account: config.authentication.same_account_joining,
        ..Default::default()
    };
    let mut auth = Authentication::new(auth_settings, token_key.clone());
    // The ordinary schema excludes service messages. Keep their IDs owned by Authentication.
    for id in auth.message_ids() {
        driver.mirror.register(id);
    }
    let mut listing = central_listing::Registration::start(&config)?;
    let mut listing_failed = false;
    // One-shot log when the key-refresh channel disconnects (thread died or failed to
    // start): distinct from a merely empty channel, and logged once, not per frame.
    let mut key_refresh_gone = false;
    auth.report_to_central = listing.is_some();
    auth.metrics = Some(metrics.clone());
    let mut preauth = Preauth::new(
        preauth_config(&config, game_settings.settings.preauth()),
        token_key,
    );
    preauth.metrics = Some(metrics.clone());
    driver.mirror.set_live_config(
        config.network.tickrate,
        ServerConfig::connections_for(
            config.network.slots as usize,
            reserved_slots(&admin_data, preauth.config.reserved_slots),
        ),
    );
    // CharacterClassManager.Start on the host stops delaying connections.
    preauth.delay_connections = false;

    // QueryServer: the encrypted remote console. Disabled by default (enable_query); the
    // binary binds only what the config names, never all interfaces on its own.
    let mut query_server = start_query_server(config.network.port, &game_settings.settings.query);
    if let Some(query) = &query_server {
        console.logger().add_output(query.console_output());
        requests.query_feeds = query.feed_subscriptions();
    }
    // Config hot reload: watch the TOML and the game files, debounce, validate, apply.
    let watched_paths = config_sources.paths();
    let mut config_watcher = sl_config::reload::Watcher::new(sl_config::reload::DEBOUNCE);
    let mut config_poll =
        sl_config::reload::PollGate::after_initial_poll(CONFIG_POLL_INTERVAL, Instant::now());
    let mut config_stamps = sl_config::reload::stamps(&watched_paths);
    let mut pending_reload: Option<sl_config::reload::Candidate> = None;

    // Names for the log: what clients send that is not handled yet.
    let message_names: HashMap<u16, String> = schema
        .messages
        .iter()
        .map(|m| (m.id, m.name.clone()))
        .collect();
    let command_names: HashMap<u16, String> = schema
        .behaviours
        .iter()
        .flat_map(|b| b.remote_calls.iter().map(|r| (r.hash, r.signature.clone())))
        .collect();
    let mut seen: std::collections::HashSet<(ConnectionId, u16)> = std::collections::HashSet::new();
    let aspect_ratio_hash =
        function_hash("System.Void AspectRatioSync::CmdSetAspectRatio(System.Single)");
    let tag_preferences_hash = function_hash(admin::roles::CMD_SET_LOCAL_TAG_PREFERENCES);
    let password_hash = function_hash(sl_game::auth::CMD_HANDLE_PASSWORD_AUTHENTICATION);
    let set_nick_hash = function_hash(sl_game::nickname::CMD_SET_NICK);
    let mut preauthenticated: HashMap<SocketAddr, (Preauthenticated, Instant)> = HashMap::new();
    let mut addresses: HashMap<ConnectionId, SocketAddr> = HashMap::new();
    let mut connection_info = HashMap::<ConnectionId, ConnectionInfo>::new();
    let mut restart_at = None;
    let mut fixed_time = now;
    let mut last_tick = Instant::now();
    let mut measured_tps = tps::TickRate::default();
    let mut last_gameplay_simulation_time = 0.0;
    log(format!(
        "listening on UDP {} ({} slots, tickrate {})",
        bind, config.network.slots, config.network.tickrate
    ));
    log("waiting for players... (type help for the console commands, /help for Remote Admin)");

    // The Remote Admin's view of the server for one query.
    macro_rules! admin_ctx {
        ($now:expr) => {
            Ctx {
                handlers: &handlers,
                handler: admin::HandlerKind::RemoteAdmin,
                invoked_as: String::new(),
                info: &server_info,
                session: &mut session,
                players: &mut players,
                world: &mut world,
                server: &mut driver.mirror,
                doors: &mut doors,
                auth: &mut auth,
                roles: &mut roles,
                data: &mut admin_data,
                join_order: &join_order,
                schema: &schema,
                now: $now,
                utc: Utc::now(),
                requests: &mut requests,
                query: query_server.as_ref(),
            }
        };
    }

    #[cfg(feature = "profiling")]
    let _profile_report = sl_profiling::ReportGuard::new(
        std::env::var_os("SLRUSTED_PROFILE_OUT").map(PathBuf::from),
        "slrusted",
    );
    #[cfg(feature = "profiling")]
    let frame_scope = std::env::var("SLRUSTED_PROFILE_FRAME_DEADLINE_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .map_or(sl_profiling::scopes::FRAME, |milliseconds| {
            // Convert the operator-provided millisecond deadline to nanoseconds.
            sl_profiling::scopes::FRAME.with_deadline(milliseconds.saturating_mul(1_000_000))
        });

    // Start of the previous *executed gameplay block*: the FrameInterval probe is a
    // gameplay start-to-start jitter measure, recorded where gameplay blocks actually
    // run (the 1 ms poll cadence between them is not tick jitter).
    let mut previous_gameplay_start: Option<Instant> = None;
    loop {
        let frame_start = Instant::now();
        server_info.tps = measured_tps.rate(frame_start);
        #[cfg(feature = "profiling")]
        let _profile_frame = sl_profiling::begin(frame_scope);
        if let Some(rx) = &key_updates {
            loop {
                match rx.try_recv() {
                    Ok(key) => {
                        preauth.central_key = Some(key.key.clone());
                        auth.token_key = Some(key.key);
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        if !key_refresh_gone {
                            key_refresh_gone = true;
                            log(
                                "Central Server key refresh thread ended; the token key will not be refreshed",
                            );
                        }
                        break;
                    }
                }
            }
        }
        if let Some(listing) = listing.as_mut() {
            if let Some(reply) = listing.poll() {
                let effects = match reply {
                    Ok(reply) => reply.effects,
                    Err(error) => sl_auth::authenticator::ResponseEffects {
                        error: Some(error.to_string()),
                        ..Default::default()
                    },
                };
                let failed = effects.error.is_some();
                if failed && !listing_failed {
                    log("Central Server listing update rejected or unavailable");
                }
                listing_failed = failed;
                if let Some(challenge) = effects.verification {
                    preauth.verification = Some(challenge);
                }
                if auth.settings.verified != effects.verified {
                    if effects.verified {
                        log("Central Server reports this server as verified");
                    } else {
                        log("Central Server verification status is no longer active");
                    }
                    auth.settings.verified = effects.verified;
                    preauth.config.verified = effects.verified;
                    admin_data.permissions.set_verified(effects.verified);
                    players.override_password_enabled = admin_data.permissions.override_enabled();
                    let now = driver.now();
                    let mut ctx = admin_ctx!(now);
                    for &conn in &join_order {
                        admin::roles::refresh_permissions(&mut ctx, conn, false);
                    }
                }
                if !effects.messages.is_empty() {
                    log(format!(
                        "Central Server returned {} notification(s)",
                        effects.messages.len()
                    ));
                }
                let now = driver.now();
                for conn in players.connections() {
                    if let Some(rejected) = effects
                        .auth_rejected
                        .iter()
                        .find(|rejected| auth.user_id(conn) == Some(rejected.id.as_str()))
                    {
                        let reason = rejected.reason.as_deref().unwrap_or("<ERROR>");
                        auth.console(&mut driver.mirror, conn, reason, "red", now);
                        auth.kick(&players, &world, &mut driver.mirror, conn, reason, now);
                    }
                }
                for action in effects.actions {
                    match action.as_str() {
                        "Restart" => {
                            requests.next_round = Some(NextRoundAction::Restart);
                            requests.restart_round = true;
                        }
                        "RoundRestart" => requests.restart_round = true,
                        "RefreshKey" => {
                            let _ = refresh_key.try_send(());
                        }
                        _ => (),
                    }
                }
            }
            listing.tick(frame_start, config.network.slots, || {
                use sl_auth::{
                    authenticator::{ListingInfo, PlayersList},
                    preauth::Geoblocking,
                };
                const GEO_NONE: u8 = 0;
                const GEO_WHITELIST: u8 = 1;
                const GEO_BLACKLIST: u8 = 2;
                let players_list = PlayersList {
                    objects: players
                        .connections()
                        .into_iter()
                        .filter(|&conn| conn > 0)
                        .filter_map(|conn| auth.user_id(conn).map(str::to_owned))
                        .collect(),
                };
                let info = ListingInfo {
                    game_version: central_listing::listing_version(schema.game_version.as_deref())
                        .to_owned(),
                    title: server_info.server_name.clone(),
                    pastebin: game_settings.settings.listing_pastebin.clone(),
                    private_beta: false,
                    staff_ra: admin_data.permissions.staff_access(),
                    friendly_fire: config.gameplay.friendly_fire,
                    geoblocking: match &preauth.config.geoblocking {
                        Geoblocking::None => GEO_NONE,
                        Geoblocking::Whitelist(_) => GEO_WHITELIST,
                        Geoblocking::Blacklist(_) => GEO_BLACKLIST,
                    },
                    modded: true,
                    transparently_modded: game_settings.settings.listing_transparently_modded,
                    whitelist: admin_data.whitelist.enabled,
                    access_restriction: game_settings.settings.listing_access_restriction,
                    contact_address: central_listing::contact_address(&config).to_owned(),
                    enforce_same_ip: config.authentication.enforce_same_ip,
                };
                (players_list, info)
            });
        }

        server_info.idle = idle.active();
        server_info.seed = seed;
        // ServerConsole: commands typed while the Facility reloads wait for the new lobby.
        // Capped like the query deferred queue: the owner drains the bounded command
        // channel every iteration even during the reload window, so without a cap a
        // flooding LocalAdmin/stdin grows this vec for the whole window.
        {
            let polled = console.poll_commands();
            let room = 1024usize.saturating_sub(deferred_commands.len());
            if polled.len() > room {
                log(format!(
                    "Dropped {} console command(s) beyond the deferred cap",
                    polled.len() - room
                ));
            }
            deferred_commands.extend(polled.into_iter().take(room));
        }
        // Automatic owner work remains before manual commands, both gated on a
        // fully installed world with no restart pending.
        match owner_queue_admission(
            restart_at,
            physics_settled,
            tick_runtime.as_ref(),
            &runtime_owner,
            || slforge.as_ref().is_some_and(|sf| sf.has_pending_work()),
        ) {
            OwnerQueueAdmission::Eligible(_owner_scope) => {
                if let Some(sf) = slforge.as_mut() {
                    let now = driver.now();
                    sf.drain_owner_work_in_command_phase(
                        &mut session,
                        &mut world,
                        &mut doors,
                        &mut driver.mirror,
                        &players,
                        now,
                    );
                }
            }
            OwnerQueueAdmission::ScopeRejected(err) => {
                log(format!("SLForge owner queue deferred: {err}"))
            }
            OwnerQueueAdmission::Deferred => {}
        }
        // Privileged console and SLForge commands must not mutate a world that
        // is not installed yet.
        if restart_at.is_none() && physics_settled {
            for line in std::mem::take(&mut deferred_commands) {
                let trimmed = line.trim();
                let is_slforge = trimmed
                    .split_whitespace()
                    .next()
                    .is_some_and(|first| first.eq_ignore_ascii_case("slforge"));
                let handled = if is_slforge {
                    if let Some(sf) = slforge.as_mut() {
                        let _owner_scope = match tick_runtime
                            .as_ref()
                            .map(|runtime| runtime.plugin_command_scope(&runtime_owner))
                            .transpose()
                        {
                            Ok(scope) => scope,
                            Err(err) => {
                                log(format!("SLForge command refused by the owner scope: {err}"));
                                continue;
                            }
                        };
                        #[cfg(feature = "profiling")]
                        let _plugin_span =
                            sl_profiling::begin(sl_profiling::scopes::PLUGIN_DISPATCH);
                        let now = driver.now();
                        sf.command_with_game_api(
                            trimmed,
                            &mut session,
                            &mut world,
                            &mut doors,
                            &mut driver.mirror,
                            &players,
                            now,
                        )
                    } else {
                        false
                    }
                } else {
                    false
                };
                if handled {
                    continue;
                }
                // SLRusted diagnostics: the metric registry's local report.
                if trimmed == "metrics" || trimmed == "metrics prometheus" {
                    if trimmed == "metrics prometheus" {
                        for l in sl_metrics::prometheus(&metrics).lines() {
                            log(l);
                        }
                    } else {
                        for l in metrics_report(&metrics) {
                            log(l);
                        }
                        if let Some(runtime) = &tick_runtime {
                            log(runtime.report());
                        }
                    }
                    continue;
                }
                if let Some(command) = central_listing::parse_operator_command(trimmed) {
                    use sl_auth::authenticator::OperatorCommand;
                    match (command, &listing) {
                        (Err(error), _) => log(error),
                        (Ok(_), None) => log("Central Server commands require Online Mode and explicit listing configuration."),
                        (Ok(command), Some(listing)) => {
                            let result = match command {
                                OperatorCommand::Verify(mode) => listing.request_verification(mode),
                                other => listing.request_operator_command(other),
                            };
                            match result {
                                Ok(()) => log(format!("Central Server command {} queued.", command.name())),
                                Err(error) => log(error),
                            }
                        }
                    }
                    continue;
                }
                let now = driver.now();
                admin::console_command(&mut admin_ctx!(now), trimmed);
            }
        }
        if console.local_admin_lost().is_some() {
            // ServerStatic.OnConsoleExited.
            log("LocalAdmin closed the console connection; shutting down.");
            session.note_shutdown();
            shutdown.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Ok(lines) = admin_data.logs.flush() {
                forward_query_logs(query_server.as_ref(), &lines);
            }
            if let Some(query) = query_server.take() {
                query.stop();
            }
            if let Some(sf) = slforge.as_mut() {
                let now = driver.now();
                sf.shutdown_with_game_api(
                    &mut session,
                    &mut world,
                    &mut doors,
                    &mut driver.mirror,
                    &players,
                    now,
                );
            }
            return Ok(());
        }

        // QueryServer: commands run on the game loop as their own sender; the replies go
        // back through the query server. While the Facility reloads they wait, like console
        // commands.
        let query_now = driver.now();
        if let Some(query) = &query_server {
            for event in query.poll() {
                match event {
                    sl_console::QueryEvent::Command(command) => {
                        if restart_at.is_some() || !physics_settled {
                            // The worker's pending-event accounting already released
                            // these, so this deferred vec needs its own cap: a flooding
                            // authenticated client must not grow it without bound while
                            // the facility reloads.
                            if deferred_query_commands.len() < 1024 {
                                deferred_query_commands.push(command);
                            } else {
                                log(format!(
                                    "Dropped query command beyond the deferred cap: {}",
                                    command.command
                                ));
                            }
                            continue;
                        }
                        // Revalidate against current rights: the client may have
                        // disconnected or had its mask revoked since acceptance.
                        match query.validate_command(&command) {
                            Some(current) => run_query_command(&mut admin_ctx!(query_now), current),
                            None => log(format!(
                                "Dropped query command from disconnected client: {}",
                                command.command
                            )),
                        }
                    }
                    sl_console::QueryEvent::ServerLog(text) => {
                        admin_data.logs.add(
                            sl_admin::logs::Module::Networking,
                            &text,
                            sl_admin::logs::LogType::Query,
                            Utc::now(),
                        );
                    }
                }
            }
        }
        if restart_at.is_none() && physics_settled {
            for command in std::mem::take(&mut deferred_query_commands) {
                // Deferred commands waited out a facility reload: revalidate rights and
                // liveness now, never execute with the acceptance-time snapshot.
                let current = query_server
                    .as_ref()
                    .and_then(|query| query.validate_command(&command));
                match current {
                    Some(current) => run_query_command(&mut admin_ctx!(query_now), current),
                    None => log(format!(
                        "Dropped deferred query command from disconnected client: {}",
                        command.command
                    )),
                }
            }
        }

        // Config hot reload: notice file changes, debounce, then load and validate a full
        // candidate before anything is applied. A bad update keeps the running settings.
        // Only the stamp poll is throttled; `due` still checks every tick once a change is
        // pending, and `pending_reload` is applied every tick. If a file changed while it was
        // being read, the stamps are refreshed and the debounce starts over.
        let config_now = Instant::now();
        if config_poll.due(config_now) {
            let current = sl_config::reload::stamps(&watched_paths);
            if current != config_stamps {
                config_stamps = current;
                config_watcher.note(config_now);
            }
        }
        if pending_reload.is_none() && config_watcher.due(config_now, &watched_paths) {
            match sl_config::reload::load_candidate_if_stable(
                &config_sources,
                &config.admin.app_folder,
                config.network.port,
                config_folder.as_deref(),
                validate_configs,
                &config_stamps,
            ) {
                Ok(sl_config::reload::StableLoad::Loaded(candidate)) => {
                    let mut candidate = *candidate;
                    report_config_diagnostics(
                        &candidate.settings,
                        config_sources.gameplay.as_deref(),
                    );
                    let bad =
                        |flag: &str, e: &dyn std::fmt::Display| format!("{flag}: {e}\n{USAGE}");
                    for (flag, value) in &cli_overrides {
                        apply_override(&mut candidate.settings.config, flag, value, &bad)?;
                    }
                    configure_app_folder(
                        &mut candidate.settings.config,
                        &config_sources.toml,
                        server_args.app_data_path.as_deref(),
                    )?;
                    // The official -port/-appdatapath stay in force across reloads.
                    if let Some(port) = server_args.port {
                        candidate.settings.config.network.port = port;
                    }
                    if let Some(path) = &server_args.app_data_path {
                        candidate.settings.config.admin.app_folder = PathBuf::from(path);
                    }
                    pending_reload = Some(candidate);
                }
                Ok(sl_config::reload::StableLoad::Changed(new_stamps)) => {
                    config_stamps = new_stamps;
                    config_watcher.note(config_now);
                }
                Err(e) => log_color(
                    format!("config reload failed, keeping the current settings: {e}"),
                    ConsoleColor::Red,
                ),
            }
        }
        if let Some(candidate) = pending_reload.take() {
            apply_config_reload(
                candidate,
                &mut config,
                &mut game_settings,
                &mut sharing,
                &mut session,
                &mut doors,
                &mut world,
                &mut driver.mirror,
                &mut idle,
                &mut admin_data,
                &mut roles,
                &mut players,
                &mut server_info,
                &mut auth,
                &mut preauth,
                &mut requests,
                &mut query_server,
                &console,
                &config_sources,
                &cli_overrides,
                &join_order,
                &schema,
                &templates,
                restart_at.is_some(),
            );
        }

        let phase_start = Instant::now();
        #[cfg(feature = "profiling")]
        let _profile_net_poll = sl_profiling::begin(sl_profiling::scopes::NET_POLL);
        {
            let view = View {
                peers: addresses.len(),
                slots: config.network.slots as usize,
                reserved_slots: reserved_slots(&admin_data, preauth.config.reserved_slots),
                data: RefCell::new(&mut admin_data),
                online: config.network.online,
            };
            idle.simulation_time(Instant::now());
            let mut frame = Frame {
                preauth: &mut preauth,
                view,
                preauthenticated: &mut preauthenticated,
                world: &mut world,
                idle: &mut idle,
            };
            // Accumulate using the state that governed the elapsed interval. A transition
            // handled later in this iteration affects only the next interval.
            driver.poll_receive(&mut frame)?;
        }
        metrics.record(Probe::NetPoll, phase_start.elapsed());
        #[cfg(feature = "profiling")]
        drop(_profile_net_poll);
        let now = driver.now();

        let phase_start = Instant::now();
        #[cfg(feature = "profiling")]
        let _profile_events = sl_profiling::begin(sl_profiling::scopes::EVENTS);
        loop {
            #[cfg(not(feature = "network-thread-experiment"))]
            let owner_event = driver.poll_owner_event();
            #[cfg(feature = "network-thread-experiment")]
            let owner_event = driver.mirror.poll_owner_event();
            let Some(owner_event) = owner_event else {
                break;
            };
            let (event, _receive_credit) = owner_event.into_parts();
            if restart_at.is_some()
                && !matches!(
                    event,
                    ServerEvent::Connected(_) | ServerEvent::Disconnected(_)
                )
            {
                continue;
            }
            match event {
                ServerEvent::Connected(conn) => {
                    let addr = driver.peer_addr(conn);
                    if let Some(addr) = addr {
                        addresses.insert(conn, addr);
                    }
                    log(format!(
                        "connection {conn} from {}",
                        addr.map_or("?".into(), |a| a.to_string())
                    ));
                    let pre = addr.and_then(|a| preauthenticated.remove(&a).map(|(p, _)| p));
                    connection_info.insert(
                        conn,
                        ConnectionInfo {
                            address: addr.map_or_else(String::new, |a| a.ip().to_string()),
                            preauth_user_id: pre.map(|p| p.user_id).filter(|u| !u.is_empty()),
                            fast_reload: false,
                        },
                    );
                    // Mirror sends Scene before CustomNetworkManager.ServerOnClientConnected,
                    // then SeedSynchronizer.OnNewPlayerConnected sends the layout seed.
                    if restart_at.is_none() {
                        SceneLoadProgress::send_current(
                            &mut driver.mirror,
                            conn,
                            physics_settled,
                            now,
                        );
                        send_seed(&mut driver.mirror, conn, seed, now);
                    }
                }
                ServerEvent::Ready(conn) => {
                    session.prepare_locker_late_join(&mut world);
                    world.on_ready(&mut driver.mirror, conn, now);
                }
                ServerEvent::AddPlayer(conn) => {
                    session.prepare_locker_late_join(&mut world);
                    if config.network.online && players.get(conn).is_none() {
                        session.defer_locker_late_join(conn, &mut world);
                    }
                    match players.on_add_player(&mut world, &mut driver.mirror, conn, now)? {
                        Some(handle) => {
                            if let Some(transition) = idle.player_added(Instant::now()) {
                                log_idle_transition(transition);
                            }
                            let info = connection_info.get(&conn).cloned().unwrap_or_default();
                            auth.on_player_added(conn, info);
                            session.on_player_added(conn);
                            session.sync_audio_logs_on_player_added(
                                &world,
                                &mut driver.mirror,
                                now,
                            );
                            session.set_scp079_ids(conn, handle.player_id, handle.net_id);
                            roles.on_player_added(conn);
                            join_order.push(conn);
                            if let Some(sf) = slforge.as_mut() {
                                sf.note_player_added(conn);
                            }
                            driver.mirror.plugin_events().dispatch(
                                &mut sl_plugin_api::PlayerAdded {
                                    connection_id: conn,
                                    net_id: handle.net_id,
                                    player_id: handle.player_id,
                                    player_incarnation: session.plugin_player_incarnation(conn),
                                },
                            );
                            if !config.network.online {
                                // The stock client derives ReadyClient from the replicated offline
                                // identity, not from the server's own ready bookkeeping.
                                auth.sync_offline_identity(
                                    &players,
                                    &mut world,
                                    handle.net_id,
                                    Utc::now(),
                                )?;
                                if let Some(l) = session.on_ready_client(
                                    conn,
                                    &players,
                                    &mut world,
                                    &mut driver.mirror,
                                    now,
                                ) {
                                    log(l);
                                }
                                driver.mirror.plugin_events().dispatch(
                                    &mut sl_plugin_api::PlayerJoined {
                                        connection_id: conn,
                                        net_id: handle.net_id,
                                        player_id: handle.player_id,
                                        player_incarnation: session.plugin_player_incarnation(conn),
                                    },
                                );
                            }
                            log(format!(
                                "player {} joined on connection {conn} (net id {})",
                                handle.player_id, handle.net_id
                            ));
                        }
                        None => {
                            world.set_next_spawn_list_overrides(Vec::new());
                            log(format!("connection {conn} asked for a second player"));
                        }
                    }
                }
                ServerEvent::Message { conn, id, payload }
                    if id
                        == message_id(
                            sl_game::session::spectating::SPECTATED_NET_ID_SYNC_MESSAGE,
                        ) =>
                {
                    if !session.on_spectated_net_id(
                        conn,
                        &payload,
                        &players,
                        &mut driver.mirror,
                        now,
                    ) {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, .. }
                    if id == message_id(sl_game::session::admin::NOCLIP_TOGGLE_MESSAGE) =>
                {
                    if let Some(text) =
                        session.on_noclip_toggle(conn, &players, &mut driver.mirror, now)
                    {
                        auth.console(&mut driver.mirror, conn, text, "yellow", now);
                    }
                }
                ServerEvent::Message { conn, id, payload }
                    if id == message_id(sl_game::disarming::REQUEST) =>
                {
                    if !session.on_disarm(conn, &payload, &players, &mut driver.mirror, now) {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, payload }
                    if id == message_id(sl_game::voice::MESSAGE) =>
                {
                    if !session.on_voice(conn, &payload, &players, &mut driver.mirror, now, |c| {
                        !config.network.online || auth.user_id(c).is_some()
                    }) {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, payload }
                    if id == message_id(sl_game::voice::GROUP_MUTE) =>
                {
                    if !session.on_voice_preferences(conn, &payload) {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, payload }
                    if id == message_id(sl_game::session::landline::SELF_REPORT) =>
                {
                    if !session.on_landline_self_report(
                        conn,
                        &payload,
                        &players,
                        &mut driver.mirror,
                        now,
                    ) {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, payload }
                    if id == message_id(sl_game::voice::OVERWATCH_SETTINGS) =>
                {
                    if !session.on_overwatch_settings(conn, &payload) {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, payload } if id == message_id("TeslaHitMsg") => {
                    // The native serializer writes `NetworkWriterExtensions.WriteNetworkBehaviour`:
                    // a u32 net id followed by a u8 component index. A null gate writes only 0.
                    if !session.on_tesla_hit_message(
                        conn,
                        &payload,
                        &players,
                        &mut world,
                        &mut driver.mirror,
                        now,
                    ) {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, payload }
                    if id == message_id(sl_game::pickups::SEARCH_REQUEST)
                        || id == message_id(sl_game::pickups::SEARCH_INVALIDATION) =>
                {
                    if !session.on_search(conn, id, &payload, &mut world, &mut driver.mirror, now) {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, payload }
                    if id == message_id(sl_game::grenades::REQUEST) =>
                {
                    if !session.on_throwable(
                        conn,
                        &payload,
                        &players,
                        &mut world,
                        &mut driver.mirror,
                        now,
                    ) {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, payload }
                    if id == message_id(sl_game::scp330::SELECT) =>
                {
                    if !session.on_candy_selection(
                        conn,
                        &payload,
                        &players,
                        &mut world,
                        &mut driver.mirror,
                        now,
                    ) {
                        log(format!(
                            "connection {conn}: invalid SelectScp330Message (id {id}, {} bytes), disconnecting during selection decoding",
                            payload.len()
                        ));
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, payload }
                    if id == message_id(sl_game::medicines::STATUS) =>
                {
                    if !session.on_usable_with_simulation(
                        conn,
                        &payload,
                        &mut driver.mirror,
                        now,
                        idle.simulation_time(Instant::now()),
                    ) {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, payload }
                    if id == message_id(sl_game::item_states::RADIO_COMMAND)
                        || id == message_id(sl_game::item_states::LIGHT_MESSAGE) =>
                {
                    if !session.on_item_state_message(conn, id, &payload) {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, payload }
                    if id == message_id(sl_game::session::dialogs::MESSAGE) =>
                {
                    if !session.on_dialog_state(conn, players.get(conn).is_some(), &payload) {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, payload } if id == session.preferences_id() => {
                    if !session.on_preferences(conn, &payload) {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, payload }
                    if id == session.canvas_constructed_id() =>
                {
                    if !session.on_canvas_constructed(conn, &payload) {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, payload } if id == session.autosync_id() => {
                    let now = driver.now();
                    if !session.on_autosync(conn, &payload, now) {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, payload }
                    if id == session.attachment_preference_id() =>
                {
                    if !session.on_attachment_preference(conn, &payload) {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, payload }
                    if id
                        == message_id(
                            "InventorySystem.Items.Firearms.Attachments.AttachmentsChangeRequest",
                        ) =>
                {
                    if !session.on_attachment_change(conn, &payload) {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, payload } if id == session.subroutine_id() => {
                    match session.on_subroutine_with_doors(
                        conn,
                        &payload,
                        &players,
                        &mut world,
                        &mut driver.mirror,
                        now,
                        Some(&mut doors),
                    ) {
                        Ok(logs) => logs.into_iter().for_each(log),
                        Err(_) => driver.mirror.disconnect(conn),
                    }
                }
                ServerEvent::Message { conn, id, payload } if id == message_id(VC_PRIVACY) => {
                    if !session.on_vc_privacy(conn, &payload, &players) {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, payload }
                    if id == message_id(sl_game::session::scp1344::STATUS_MESSAGE) =>
                {
                    if !session.on_scp1344_status(conn, &payload, &players, &mut driver.mirror, now)
                    {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, payload }
                    if id == message_id(sl_game::sss::CLIENT_RESPONSE) =>
                {
                    let permissions: HashMap<ConnectionId, u64> = join_order
                        .iter()
                        .map(|c| (*c, roles.get(*c).map_or(0, |p| p.effective_permissions())))
                        .collect();
                    let logged_names: HashMap<ConnectionId, String> = join_order
                        .iter()
                        .map(|c| {
                            (
                                *c,
                                format!(
                                    "{} ({})",
                                    session.nickname(*c).unwrap_or_default(),
                                    auth.user_id(*c).unwrap_or_default()
                                ),
                            )
                        })
                        .collect();
                    if !session.sss_on_response(
                        conn,
                        &payload,
                        &permissions,
                        &logged_names,
                        &players,
                        &mut world,
                        &mut driver.mirror,
                        now,
                    ) {
                        log(format!(
                            "connection {conn}: malformed SSSClientResponse ({} bytes), disconnecting",
                            payload.len()
                        ));
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, payload }
                    if id == message_id(sl_game::sss::STATUS_REPORT) =>
                {
                    if !session.sss_on_status(conn, &payload) {
                        log(format!(
                            "connection {conn}: malformed SSSUserStatusReport ({} bytes), disconnecting",
                            payload.len()
                        ));
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, payload }
                    if id == session.fpc_from_client_id() =>
                {
                    if !session.on_fpc_from_client_at(conn, &payload, Some(now)) {
                        // A message that does not deserialize disconnects the client in Mirror.
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Message { conn, id, .. }
                    if id == message_id(sl_game::scp049::REVIVE_BLOCK_MESSAGE) =>
                {
                    session.on_scp_revive_block(conn);
                }
                ServerEvent::Message { conn, id, payload } => {
                    if !auth.message_ids().contains(&id) && seen.insert((conn, id)) {
                        let name = message_names.get(&id).map_or("?", String::as_str);
                        log(format!(
                            "connection {conn} sent {name} (not handled yet; logged once)"
                        ));
                    }
                    let bans = RefCell::new(&mut admin_data.bans);
                    // PlayerAuthenticationManager.CheckBans: a local user id ban.
                    let is_user_banned = |user_id: &str| {
                        bans.borrow_mut()
                            .query_ban(Some(user_id), None, Utc::now())
                            .inspect_err(|_| log("reading the ban lists failed"))
                            .map_or(true, |(ban, _)| ban.is_some())
                    };
                    let joined = auth.on_message(
                        &mut players,
                        &mut world,
                        &mut driver.mirror,
                        conn,
                        id,
                        &payload,
                        now,
                        Utc::now(),
                        &is_user_banned,
                    );
                    for (from, channel, content) in auth.take_inbox() {
                        admin::on_channel_message(&mut admin_ctx!(now), from, channel, &content);
                    }
                    if let Some(j) = joined {
                        if let Some(listing) = listing.as_mut()
                            && let Some(player) = auth.take_central_player(j.conn)
                        {
                            listing.add_player(player);
                        }
                        log(format!("connection {} authenticated", j.conn));
                        session.set_nickname(j.conn, j.nickname.clone());
                        // The `Footprint` of a later explosion detector keeps these.
                        session.set_player_identity(
                            j.conn,
                            auth.user_id(j.conn).map(str::to_owned),
                            auth.address(j.conn).unwrap_or_default().to_owned(),
                        );
                        // VoiceChatMutes flags, then ServerRoles.RefreshPermissions and the
                        // real id for admins.
                        let mutes = admin_data.mutes.flags_on_auth(
                            &j.user_id,
                            j.global_mute.as_deref().unwrap_or_default(),
                            true,
                            true,
                            false,
                            j.bypass_bans,
                        );
                        session.set_mute_flags(j.conn, mutes, &mut driver.mirror, now);
                        {
                            let mut ctx = admin_ctx!(now);
                            admin::roles::refresh_permissions(&mut ctx, j.conn, false);
                            admin::roles::refresh_real_id(&mut ctx, j.conn);
                        }
                        // ServerSpecificSettingsSync: the settings pack once authenticated.
                        session.sss_on_authenticated(j.conn, &mut driver.mirror, now);
                        if let Some(l) = session.on_ready_client(
                            j.conn,
                            &players,
                            &mut world,
                            &mut driver.mirror,
                            now,
                        ) {
                            log(l);
                        }
                        session.prepare_locker_late_join(&mut world);
                        world.release_authenticated_pickups(&mut driver.mirror, j.conn, now);
                        if let Some(handle) = players.get(j.conn) {
                            driver.mirror.plugin_events().dispatch(
                                &mut sl_plugin_api::PlayerJoined {
                                    connection_id: j.conn,
                                    net_id: handle.net_id,
                                    player_id: handle.player_id,
                                    player_incarnation: session.plugin_player_incarnation(j.conn),
                                },
                            );
                        }
                    }
                }
                // Mirror readiness permits bootstrap traffic. Gameplay and Remote Admin
                // commands on an online server require a fully authenticated identity.
                ServerEvent::Command { conn, ref call }
                    if config.network.online
                        && auth.user_id(conn).is_none()
                        && ![set_nick_hash, tag_preferences_hash, aspect_ratio_hash]
                            .contains(&call.function_hash) => {}
                ServerEvent::Command { conn, call }
                    if call.function_hash == doors.command_hash()
                        && call.payload.len() >= 4
                        && session.elevator_handles(u32::from_le_bytes(
                            call.payload[..4].try_into().unwrap(),
                        )) =>
                {
                    let own = players.get(conn).is_some_and(|h| h.net_id == call.net_id);
                    let target = u32::from_le_bytes(call.payload[..4].try_into().unwrap());
                    if own {
                        let Some(collider_id) = elevator_collider(&call.payload) else {
                            driver.mirror.disconnect(conn);
                            continue;
                        };
                        let moved = session.elevator_interact_with_collider(
                            conn,
                            target,
                            Some(collider_id),
                            Some(now),
                            &mut world,
                            &doors,
                        );
                        log(format!(
                            "connection {conn}: elevator {}",
                            if moved { "called" } else { "rejected" }
                        ));
                    }
                }
                ServerEvent::Command { conn, call }
                    if call.function_hash == doors.command_hash()
                        && call.payload.len() == 5
                        && session.locker_handles(u32::from_le_bytes(
                            call.payload[..4].try_into().unwrap(),
                        )) =>
                {
                    // CmdServerInteract on a locker: the collider id is the chamber.
                    let own = players.get(conn).is_some_and(|h| h.net_id == call.net_id);
                    let target = u32::from_le_bytes(call.payload[..4].try_into().unwrap());
                    if own {
                        let result = session.locker_interact(
                            conn,
                            target,
                            call.payload[4],
                            &players,
                            &mut world,
                            &mut driver.mirror,
                            now,
                        );
                        match result {
                            LockerInteraction::Toggled {
                                chamber,
                                open,
                                spawn,
                                ..
                            } => log(format!(
                                "connection {conn}: locker {target} chamber {chamber} {}{}",
                                if open { "opened" } else { "closed" },
                                if spawn.is_empty() {
                                    String::new()
                                } else {
                                    format!(", {} items spawned", spawn.len())
                                }
                            )),
                            LockerInteraction::DrawerToggled { open } => {
                                log(format!(
                                    "connection {conn}: pedestal {target} drawer {}",
                                    if open { "opened" } else { "closed" }
                                ))
                            }
                            LockerInteraction::Denied => {
                                log(format!("connection {conn}: locker {target} denied"))
                            }
                            LockerInteraction::Ignored => {}
                        }
                    }
                }
                ServerEvent::Command { conn, call }
                    if call.function_hash == doors.command_hash() =>
                {
                    if call.payload.len() != 5 {
                        driver.mirror.disconnect(conn);
                        continue;
                    }
                    // A command needs authority: only the player's own object.
                    let own = players.get(conn).is_some_and(|h| h.net_id == call.net_id);
                    let role = session.role(conn).unwrap_or_default();
                    if own {
                        let target = u32::from_le_bytes([
                            call.payload[0],
                            call.payload[1],
                            call.payload[2],
                            call.payload[3],
                        ]);
                        if session.admin_toy_handles(target) {
                            let permitted = roles.get(conn).is_some_and(|r| {
                                sl_admin::PermissionsHandler::is_permitted(
                                    r.effective_permissions(),
                                    sl_admin::permissions::perm::FACILITY_MANAGEMENT,
                                )
                            });
                            let result = session.interact_admin_toy(
                                conn,
                                target,
                                call.payload[4],
                                permitted,
                                &players,
                                &mut world,
                                &mut driver.mirror,
                                now,
                            );
                            log(format!("connection {conn}: toy interaction {result:?}"));
                            continue;
                        }
                        if session.candy_bowl_handles(target) {
                            session.interact_candy_bowl(
                                conn,
                                target,
                                call.payload[4],
                                &players,
                                &mut world,
                                &mut driver.mirror,
                                now,
                            );
                            continue;
                        }
                        if session.generator_handles(target) {
                            let result = session.interact_generator(
                                conn,
                                target,
                                call.payload[4],
                                &players,
                                &mut world,
                                &mut driver.mirror,
                                now,
                            );
                            log(format!("connection {conn}: generator {result:?}"));
                            continue;
                        }
                        if session.audio_log_handles(target) {
                            session.interact_audio_log(
                                conn,
                                target,
                                call.payload[4],
                                &players,
                                &mut world,
                                &mut driver.mirror,
                                now,
                            );
                            continue;
                        }
                        if session.coffee_handles(target) {
                            session.interact_coffee(conn, target, call.payload[4], &mut world);
                            continue;
                        }
                        if session.cake_handles(target) {
                            session.interact_cake(conn, &players, &mut world);
                            continue;
                        }
                        if session.workstation_handles(target) {
                            if !session.on_workstation_interact(
                                conn,
                                &mut world,
                                &call.payload,
                                now,
                            ) {
                                driver.mirror.disconnect(conn);
                            }
                            continue;
                        }
                        if session.scp914_handles(target) {
                            session.interact_scp914(
                                conn,
                                target,
                                call.payload[4],
                                &players,
                                &mut world,
                                &mut driver.mirror,
                                now,
                            );
                            continue;
                        }
                        if session.phone_handles(target) {
                            session.interact_phone(
                                conn,
                                target,
                                call.payload[4],
                                &players,
                                &mut world,
                                now,
                            );
                            continue;
                        }
                        if session.warhead_handles(target) {
                            session.interact_warhead(
                                conn,
                                target,
                                call.payload[4],
                                &mut world,
                                &mut driver.mirror,
                                now,
                            );
                            continue;
                        }
                        if let Some(point) = doors.release_point(target, call.payload[4]) {
                            if session.verify_release(conn, target, point, &players, &mut world) {
                                let result = doors.press_release(
                                    target,
                                    &mut world,
                                    &mut driver.mirror,
                                    sl_game::roles::is_scp(role.role),
                                    session.has_admin_flag(
                                        conn,
                                        sl_game::session::admin::admin_flag::BYPASS_MODE,
                                    ),
                                    now,
                                );
                                log(format!("connection {conn}: emergency release {result:?}"));
                            }
                            continue;
                        }
                        let target_open = doors.interaction_target_state(&world, &call.payload);
                        let player = Interactor {
                            position: role.position,
                            alive: session.can_interact(conn),
                            permissions: session.door_permissions_for(conn, target_open),
                            bypass: session.has_admin_flag(
                                conn,
                                sl_game::session::admin::admin_flag::BYPASS_MODE,
                            ),
                        };
                        let (result, feedback) = doors.interact_with_feedback_for_team(
                            &mut world,
                            &mut driver.mirror,
                            &call.payload,
                            player,
                            session.team_of(conn),
                            now,
                        );
                        if let Some(feedback) = &feedback {
                            session.on_keycard_permission_used(conn, feedback);
                        }
                        // Plugin notification: only when the door actually toggled.
                        if let Some(after) = doors.interaction_target_state(&world, &call.payload)
                            && target_open != Some(after)
                            && call.payload.len() >= 5
                            && driver
                                .mirror
                                .plugin_events()
                                .has_handlers::<sl_plugin_api::DoorInteracted>()
                        {
                            let door_net_id = u32::from_le_bytes([
                                call.payload[0],
                                call.payload[1],
                                call.payload[2],
                                call.payload[3],
                            ]);
                            let handle = players.get(conn);
                            driver.mirror.plugin_events().dispatch(
                                &mut sl_plugin_api::DoorInteracted {
                                    connection_id: conn,
                                    net_id: handle.map_or(0, |h| h.net_id),
                                    player_id: handle.map_or(0, |h| h.player_id),
                                    player_incarnation: session.plugin_player_incarnation(conn),
                                    door_net_id,
                                    collider_id: i32::from(call.payload[4]),
                                    opened: after,
                                },
                            );
                        }
                        log(format!("connection {conn}: door interaction {result:?}"));
                    }
                }
                ServerEvent::Command { conn, call }
                    if call.function_hash == Inventories::command_hash() =>
                {
                    let own = players.get(conn).is_some_and(|h| h.net_id == call.net_id);
                    if own
                        && !session.has_severed_hands(conn)
                        && let Some((serial, item)) = session.on_select_item(
                            conn,
                            &call.payload,
                            &players,
                            &mut world,
                            &mut driver.mirror,
                            now,
                        )
                    {
                        log(format!(
                            "connection {conn} holds item {item} (serial {serial})"
                        ));
                    }
                }
                ServerEvent::Command { conn, call }
                    if call.function_hash == function_hash(sl_game::inventory::CMD_DROP_AMMO) =>
                {
                    if players.get(conn).is_some_and(|p| p.net_id == call.net_id)
                        && !session.on_drop_ammo(
                            conn,
                            &call.payload,
                            &players,
                            &mut world,
                            &mut driver.mirror,
                            now,
                        )
                    {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Command { conn, call }
                    if call.function_hash == function_hash(sl_game::inventory::CMD_DROP_ITEM) =>
                {
                    if players.get(conn).is_some_and(|p| p.net_id == call.net_id)
                        && !session.on_drop(
                            conn,
                            &call.payload,
                            &players,
                            &mut world,
                            &mut driver.mirror,
                            now,
                        )
                    {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Command { conn, call }
                    if call.function_hash
                        == function_hash(sl_game::inventory::CMD_CONFIRM_ACQUISITION) =>
                {
                    if players.get(conn).is_some_and(|p| p.net_id == call.net_id)
                        && let Some(inventories) = session.inventories_mut()
                        && !inventories.confirm_acquisition(
                            conn,
                            &call.payload,
                            &players,
                            &mut world,
                            &mut driver.mirror,
                            now,
                        )
                    {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Command { conn, call } if call.function_hash == set_nick_hash => {
                    let own = players.get(conn).is_some_and(|h| h.net_id == call.net_id);
                    if own {
                        match session.on_set_nick(conn, &call.payload, &players, &mut world) {
                            Some(NickCommand::Empty) => auth.kick(
                                &players,
                                &world,
                                &mut driver.mirror,
                                conn,
                                "You may not have an empty name.",
                                now,
                            ),
                            Some(_) => {}
                            // A payload that does not deserialize disconnects the caller.
                            None => driver.mirror.disconnect(conn),
                        }
                    }
                }
                ServerEvent::Command { conn, call } if call.function_hash == password_hash => {
                    let own = players.get(conn).is_some_and(|h| h.net_id == call.net_id);
                    if own
                        && !admin::password::on_password_authentication(
                            &mut admin_ctx!(now),
                            conn,
                            &call.payload,
                        )
                    {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Command { conn, call }
                    if call.function_hash == tag_preferences_hash =>
                {
                    let own = players.get(conn).is_some_and(|h| h.net_id == call.net_id);
                    if own
                        && !admin::roles::on_tag_preferences(
                            &mut admin_ctx!(now),
                            conn,
                            &call.payload,
                        )
                    {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Command { conn, call } if call.function_hash == aspect_ratio_hash => {
                    let own = players.get(conn).is_some_and(|h| h.net_id == call.net_id);
                    if own && !session.on_aspect_ratio(conn, &call.payload) {
                        driver.mirror.disconnect(conn);
                    }
                }
                ServerEvent::Command { conn, call } => {
                    if seen.insert((conn, call.function_hash)) {
                        let name = command_names
                            .get(&call.function_hash)
                            .map_or("?", String::as_str);
                        log(format!(
                            "connection {conn} called {name} (not handled yet; logged once)"
                        ));
                    }
                }
                ServerEvent::EntityState { .. } => {}
                ServerEvent::Disconnected(conn) => {
                    metrics.disconnections.inc();
                    if let Some(handle) = players.get(conn) {
                        driver
                            .mirror
                            .plugin_events()
                            .dispatch(&mut sl_plugin_api::PlayerLeaving {
                                connection_id: conn,
                                net_id: handle.net_id,
                                player_id: handle.player_id,
                                player_incarnation: session.plugin_player_incarnation(conn),
                            });
                        if let Some(sf) = slforge.as_mut() {
                            sf.note_player_removed(conn);
                        }
                    }
                    let net_id = players.get(conn).map(|handle| handle.net_id);
                    let had_player = net_id.is_some();
                    // `disconnect_drop`: an alive leaving player dies first (ragdoll
                    // and drops), then the disconnect cleanup runs.
                    if had_player {
                        session.on_disconnect_kill(
                            conn,
                            &players,
                            &mut world,
                            &mut driver.mirror,
                            now,
                        );
                    }
                    session.on_disconnected(conn, net_id);
                    players.on_disconnected(&mut world, &mut driver.mirror, conn, now);
                    auth.on_disconnected(conn);
                    roles.on_disconnected(conn);
                    join_order.retain(|c| *c != conn);
                    requests.log_feed_players.remove(&conn);
                    requests.console_feed_players.remove(&conn);
                    connection_info.remove(&conn);
                    // The "logged once" set must not accumulate entries for gone connections
                    // across a long session with many reconnects.
                    seen.retain(|(c, _)| *c != conn);
                    addresses.remove(&conn);
                    log(format!("connection {conn} disconnected"));
                    let idle_now = Instant::now();
                    if had_player
                        && join_order.len() + players.dummies().len() <= 1
                        && let Some(transition) = idle.player_removed(
                            join_order.len() + players.dummies().len() + 1,
                            idle_now,
                        )
                    {
                        log_idle_transition(transition);
                    } else if addresses.is_empty()
                        && let Some(transition) = idle.peers_empty(idle_now)
                    {
                        log_idle_transition(transition);
                    }
                }
            }
        }

        metrics.record(Probe::Events, phase_start.elapsed());
        #[cfg(feature = "profiling")]
        drop(_profile_events);
        let phase_start = Instant::now();
        #[cfg(feature = "profiling")]
        let _profile_net_send = sl_profiling::begin(sl_profiling::scopes::NET_SEND);
        if let Some(runtime) = &mut tick_runtime {
            runtime.observe_clocks(now, last_gameplay_simulation_time);
        }
        driver.poll_send(&mut SendFrame {
            world: &mut world,
            runtime: tick_runtime
                .as_mut()
                .filter(|runtime| runtime.allow_publish(&runtime_owner)),
        })?;
        metrics.record(Probe::NetSend, phase_start.elapsed());
        #[cfg(feature = "profiling")]
        drop(_profile_net_send);
        if metrics.enabled() {
            refresh_replication_metrics(&metrics, &driver.mirror, &world, &mut replication_tick);
        }

        if std::mem::take(&mut requests.dummy_hub_added)
            && let Some(transition) = idle.player_added(Instant::now())
        {
            log_idle_transition(transition);
        }
        if std::mem::take(&mut requests.dummy_hub_removed)
            && let Some(transition) = idle.player_removed(
                join_order.len() + players.dummies().len() + 1,
                Instant::now(),
            )
        {
            log_idle_transition(transition);
        }
        if let Some(transition) = idle.update(
            Instant::now(),
            join_order.len() + players.dummies().len() + 1,
        ) {
            log_idle_transition(transition);
        }
        let simulation_now = idle.simulation_time(Instant::now());
        if let Some(runtime) = &mut tick_runtime {
            runtime.observe_clocks(now, simulation_now);
        }

        if let Some(at) = restart_at {
            if now >= at {
                seed = round_seed(&config);
                log(format!("reloading Facility, map seed {seed}"));
                // RoundRestart.ChangeLevel destroys every admin toy with the scene; remove
                // their collision bodies before the old world goes away.
                let toys = session.clear_admin_toys(&mut world, &mut driver.mirror, now);
                if toys > 0 {
                    log(format!("round restart removed {toys} admin toys"));
                }
                let visuals = world.destroy_all_private_visuals(&mut driver.mirror, now);
                if visuals > 0 {
                    log(format!("round restart removed {visuals} private visuals"));
                }
                for &conn in &join_order {
                    if let Some(handle) = players.get(conn) {
                        driver
                            .mirror
                            .plugin_events()
                            .dispatch(&mut sl_plugin_api::PlayerLeaving {
                                connection_id: conn,
                                net_id: handle.net_id,
                                player_id: handle.player_id,
                                player_incarnation: session.plugin_player_incarnation(conn),
                            });
                        if let Some(sf) = slforge.as_mut() {
                            sf.note_player_removed(conn);
                        }
                    }
                }
                world.clear_scene();
                auth.clear_scene();
                roles.clear();
                join_order.clear();
                seen.clear();
                let build_start = Instant::now();
                #[cfg(feature = "profiling")]
                let _profile_round_build = sl_profiling::begin(sl_profiling::scopes::ROUND_BUILD);
                if let Err(e) = assets.ensure(&config.world.data) {
                    session.note_shutdown();
                    return Err(e);
                }
                let mut next = match build_round(
                    &config,
                    &schema,
                    &templates,
                    &mapgen,
                    &assets,
                    &mut world,
                    &mut driver.mirror,
                    seed,
                    now,
                    physics_executor.as_ref(),
                ) {
                    Ok(scene) => scene,
                    Err(e) => {
                        // A failed rebuild leaves the old scene authoritative;
                        // close its ledger before returning.
                        session.note_shutdown();
                        return Err(e);
                    }
                };
                metrics.record(Probe::RoundBuild, build_start.elapsed());
                #[cfg(feature = "profiling")]
                drop(_profile_round_build);
                metrics.round_restarts.inc();
                next.session.carry_role_history(&mut session);
                next.session.carry_custom_item_types(&mut session);
                next.session.carry_custom_effect_types(&mut session);
                next.session.carry_resource_lifecycle(&session);
                next.session.carry_scp953_admin_timing(&session);
                next.session.note_round_restarted();
                next.session.queue_round_restarted();
                // RoundSummary.RoundLock and RoundStart.LobbyLock are static: they outlive
                // the round.
                next.session.set_round_locked(session.round_locked());
                next.session.round.lobby_lock = session.round.lobby_lock;
                session.drain_pending_events(&mut driver.mirror, &players);
                RoundScene {
                    players,
                    session,
                    doors,
                    distribution,
                    collisions,
                    pending_pocket_teleports,
                } = next;
                if collisions.is_none() {
                    return Err(
                        "collision world unavailable after round restart (check world/colliders.json; regenerate with tools/asset-extract)"
                            .into(),
                    );
                }
                physics_settled = false;
                collision_build_started = Instant::now();
                previous_gameplay_start = None;
                players.override_password_enabled = admin_data.permissions.override_enabled();
                let now = driver.now();
                driver.mirror.finish_scene_reload(now);
                // Open a new progress cycle now, even if the new collision world is
                // installed before the next network tick. Scene is already in the batch.
                scene_load_progress.broadcast(&mut driver.mirror, false, now);
                let connections: Vec<_> = driver.mirror.connections().collect();
                for conn in connections {
                    send_seed(&mut driver.mirror, conn, seed, now);
                }
                preauth.delay_connections = false;
                restart_at = None;
                fixed_time = now;
                idle.facility_loaded(Instant::now());
                last_gameplay_simulation_time = idle.simulation_time(Instant::now());
                // CharacterClassManager.Start on the new host.
                match admin_data
                    .logs
                    .start_logging(chrono::Local::now().fixed_offset(), &log_start)
                {
                    Ok(lines) => deliver_log_lines(
                        &lines,
                        &requests,
                        &mut auth,
                        driver.now(),
                        &mut driver.mirror,
                        query_server.as_ref(),
                    ),
                    Err(e) => log(format!("server logs: {e}")),
                }
                send_code(OutputCode::RoundRestart);
                server_info.rounds += 1;
                log("new lobby ready");
            }
            let tick = Instant::now();
            preauth.tick(tick - last_tick, tick);
            last_tick = tick;
            std::thread::sleep(if idle.active() {
                IDLE_POLL_INTERVAL
            } else {
                POLL_INTERVAL
            });
            continue;
        }

        #[cfg(feature = "profiling")]
        let _profile_auth_fixed = sl_profiling::begin(sl_profiling::scopes::AUTH_FIXED);
        while fixed_time + FIXED_DELTA_TIME as f64 <= now {
            fixed_time += FIXED_DELTA_TIME as f64;
            auth.fixed_update(&players, &world, &mut driver.mirror, now);
        }
        #[cfg(feature = "profiling")]
        drop(_profile_auth_fixed);
        let gameplay_due = idle.gameplay_due(Instant::now());
        let physics_was_settled = physics_settled;
        let game_start = Instant::now();
        #[cfg(feature = "profiling")]
        let _profile_game_tick = sl_profiling::begin(sl_profiling::scopes::GAME_TICK);
        // A build that never answers must not freeze the round forever.
        if !physics_settled && collision_build_started.elapsed() > Duration::from_secs(30) {
            return Err(
                "collision world unavailable: build did not finish within 30 s (check world/colliders.json)"
                    .into(),
            );
        }
        // Distinguish "not ready yet" (Empty) from "the build thread died" (Disconnected):
        // the latter is logged once and clears the receiver instead of polling a dead
        // channel every frame (which the old `.ok()` hid entirely).
        let arrived_collisions = match collisions.as_ref() {
            Some(rx) => match rx.try_recv() {
                Ok(world) => {
                    collisions = None;
                    Some(world)
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    // No world will ever arrive on this channel (load error or dead
                    // build thread): gameplay without collision geometry trusts
                    // client positions and lets shots through walls, so this is fatal
                    // rather than a degraded round.
                    return Err(
                        "collision world unavailable: build thread ended without delivering a world (check world/colliders.json)"
                            .into(),
                    );
                }
                Err(mpsc::TryRecvError::Empty) => None,
            },
            None => None,
        };
        if let Some((physics, walls, colliders, chopper, generation)) = arrived_collisions {
            // A build superseded by a newer round must never be applied. Consuming the
            // receiver without settling would freeze gameplay forever (the only sender
            // is gone), so a stale result is a fatal unavailable outcome, not a wait.
            if generation != current_collision_generation() {
                return Err("collision world unavailable: stale build result discarded".into());
            }
            if physics.is_none() {
                // Parsed file, failed build: no safe gameplay exists without geometry.
                return Err(
                    "collision world unavailable: physics build failed (see log above); regenerate world/colliders.json if it persists"
                        .into(),
                );
            }
            if let Some(reason) = physics
                .as_ref()
                .and_then(|p| collider_world_fatal_reason(p, config.generation_disabled()))
            {
                return Err(format!(
                    "collision world unavailable: {reason}; regenerate world/colliders.json"
                )
                .into());
            }
            {
                // Pocket teleports resolve their radii from this same parsed file.
                for pending in pending_pocket_teleports.drain(..) {
                    if let Some(radius) = pocket_teleport_radius(
                        &colliders,
                        &pending.room_prefab,
                        &pending.identity_path,
                    ) {
                        session.add_pocket_teleport(
                            pending.net_id,
                            &pending.template,
                            pending.position,
                            pending.rotation,
                            radius,
                        );
                    }
                }
                session.set_admin_toy_colliders(Some(colliders));
                // A failed physics build arrives as `None`: pocket/admin-toy data above
                // still applies, but there is no world to install or synchronize into.
                if let Some(physics) = physics {
                    session.set_physics(physics, &world);
                    if let Some(file) = chopper {
                        session.set_chopper(file);
                    }
                    session.sync_doors(doors.open_states(&world));
                    // The doors' own states (including the blast doors that spawn open) are more precise
                    // than `sync_doors`' on/off approximation; apply them before the first gameplay tick.
                    session.sync_door_physics(&world, &doors);
                    session.sync_locker_physics();
                    for (net_id, bitmask) in walls {
                        doors.set_wall_bitmask(&mut world, net_id, bitmask);
                    }
                    session.register_fog_doors(&doors);
                }
                // Report how many door groups got animated panels registered (a door with none keeps
                // static colliders and would block when open).
                if let Some(physics) = session.physics() {
                    let mut ids: Vec<u32> = doors.object_ids().collect();
                    ids.sort_unstable();
                    ids.dedup();
                    let with_panels = ids
                        .iter()
                        .filter(|&&id| physics.has_group_panels(id))
                        .count();
                    log(format!(
                        "door panels: {with_panels}/{} door groups animated",
                        ids.len()
                    ));
                }
                physics_settled = true;
            }
        }
        scene_load_progress.update(
            &mut driver.mirror,
            physics_settled && restart_at.is_none(),
            now,
        );
        if let Some(simulation_dt) = take_gameplay_delta(
            &mut last_gameplay_simulation_time,
            simulation_now,
            gameplay_due,
            physics_was_settled,
            physics_settled,
        ) {
            // Poll once per gameplay tick, not once per network iteration or event.
            #[cfg(all(
                feature = "greenfield-game-interop",
                target_arch = "x86_64",
                target_endian = "little"
            ))]
            if let Some(runtime) = &mut slforge {
                runtime.flush_event_interest();
            }
            if adaptive_physics {
                let period = Duration::from_secs_f64(1.0 / f64::from(config.network.tickrate));
                session.set_pickup_physics_deadline(frame_start + period);
            }
            players.update(&mut world, now)?;
            players.update_ambient(&world, &mut driver.mirror, now, simulation_now);
            doors.update(&mut world, simulation_dt as f32);
            for message in session.update_scp914(
                &players,
                &mut world,
                &mut driver.mirror,
                &mut doors,
                now,
                simulation_dt,
            ) {
                log(message);
            }
            if let Some(l) = session.update_map_with_simulation(
                &mut world,
                &mut doors,
                now,
                simulation_dt as f32,
            ) {
                log(l);
            }
            for pass in 0..2 {
                let changed = doors.take_changed(&world);
                for &(door, open) in &changed {
                    if open {
                        session.on_door_opened(door, &mut world);
                        let spawned = distribution.on_door_opened(
                            door,
                            &mapgen,
                            &schema,
                            &templates,
                            &mut session,
                            &mut world,
                            &mut driver.mirror,
                            now,
                        );
                        if spawned != Default::default() {
                            log(format!(
                                "door {door} opened: spawned {} structures, {} pickups",
                                spawned.structures, spawned.pickups
                            ));
                        }
                        for w in std::mem::take(&mut distribution.warnings) {
                            log(format!("WARNING: {w}"));
                        }
                    }
                }
                if !changed.is_empty() {
                    session.sync_doors(changed);
                }
                if pass == 0 {
                    let ready_clients: Vec<(ConnectionId, String)> = session
                        .player_order()
                        .iter()
                        .filter_map(|c| match auth.user_id(*c) {
                            Some(u) => Some((*c, u.to_owned())),
                            None if !config.network.online => Some((*c, format!("ID_Offline_{c}"))),
                            None => None,
                        })
                        .collect();
                    // The SSS examples validate FacilityManagement per action.
                    session.set_sss_permissions(
                        join_order
                            .iter()
                            .map(|c| (*c, roles.get(*c).map_or(0, |p| p.effective_permissions())))
                            .collect(),
                    );
                    let mut los = tick_runtime
                        .as_mut()
                        .and_then(|runtime| runtime.query_executor(&runtime_owner));
                    for l in session.update_owner_with_doors_and_los(
                        &players,
                        &mut world,
                        &mut driver.mirror,
                        &ready_clients,
                        &mut doors,
                        los.as_mut()
                            .map(|worker| worker as &mut dyn sl_game::session::LineOfSightBatch),
                        now,
                        simulation_now,
                        simulation_dt,
                    ) {
                        log(l);
                    }
                    session.flush_door_ops_with(
                        &mut world,
                        &mut doors,
                        Some(&mut driver.mirror),
                        Some(&players),
                        now,
                    );
                    session.update_door_crushers(
                        &mut doors,
                        server_info
                            .gameplay_config
                            .as_ref()
                            .is_none_or(|yaml| yaml.get_bool("crush_players", true)),
                        &players,
                        &mut world,
                        &mut driver.mirror,
                        now,
                    );
                    session.process_thrown_keycard_contacts(
                        &mut world,
                        &mut driver.mirror,
                        &mut doors,
                        now,
                    );
                    // `Scp106MovementModule.GetSlowdownFromCollider`: passing a closed
                    // passable door spawns what waited for it (`ServerSpawnForAllDoor`),
                    // without the door opening (and without releasing HID pedestals,
                    // which only poll TargetState/destroyed).
                    for door in session.take_scp106_spawn_doors() {
                        let spawned = distribution.on_door_opened(
                            door,
                            &mapgen,
                            &schema,
                            &templates,
                            &mut session,
                            &mut world,
                            &mut driver.mirror,
                            now,
                        );
                        if spawned != Default::default() {
                            log(format!(
                                "door {door} passed by SCP-106: spawned {} structures, {} pickups",
                                spawned.structures, spawned.pickups
                            ));
                        }
                        for w in std::mem::take(&mut distribution.warnings) {
                            log(format!("WARNING: {w}"));
                        }
                    }
                }
            }
            if let Some(previous) = previous_gameplay_start {
                metrics.record(
                    sl_metrics::Probe::FrameInterval,
                    game_start.saturating_duration_since(previous),
                );
            }
            previous_gameplay_start = Some(game_start);
            measured_tps.record(Instant::now());
            let game_tick = game_start.elapsed();
            metrics.record(Probe::GameTick, game_tick);
            // A gameplay block longer than the tick period missed its deadline (the
            // same definition the telemetry snapshot uses, idle excluded: idle ticks
            // run on the idle cadence, not the normal tickrate); counted here so the
            // Prometheus surface does not depend on the monitor being enabled.
            if !server_info.idle
                && game_tick
                    > Duration::from_secs_f64(1.0 / f64::from(config.network.tickrate.max(1)))
            {
                metrics.missed_deadlines.inc();
            }
            if let Some(telemetry) = monitor_telemetry.as_mut() {
                telemetry.note_game_tick(game_tick, server_info.idle);
            }
        }
        #[cfg(feature = "profiling")]
        drop(_profile_game_tick);
        // `FriendlyFireDetector.TakeAction`: the bans, kicks and kills the detector decided on
        // while the session was counting.
        for trigger in session.take_friendly_fire_triggers() {
            admin::detector::execute(&mut admin_ctx!(now), &trigger);
        }
        // `AFKManager.OnAFKKick` -> `BanPlayer.KickUser`.
        for conn in session.take_afk_kicks() {
            let reason = session.afk_kick_message().to_owned();
            auth.kick(
                &players,
                &world,
                &mut driver.mirror,
                conn,
                &format!("You have been kicked. Reason: {reason}"),
                now,
            );
            log(format!("connection {conn} kicked for being AFK"));
        }
        for (admin, text) in session.take_admin_toy_console(&players) {
            auth.console(&mut driver.mirror, admin, &text, "green", now);
        }
        // What the commands asked for.
        for (text, color) in std::mem::take(&mut requests.logs) {
            log_color(text, color);
        }
        // `ServerConsole.PrintOnOutputs`: every console line goes to the console feeds.
        let console_lines: Vec<String> = CONSOLE_FEED
            .get()
            .map(|feed| std::mem::take(&mut *feed.lock().unwrap_or_else(|e| e.into_inner())))
            .unwrap_or_default();
        if !console_lines.is_empty() {
            let feed_now = driver.now();
            if let Some(query) = query_server.as_ref() {
                for line in &console_lines {
                    query.console_feed(line);
                }
            }
            for line in &console_lines {
                admin::send_feed_line(
                    false,
                    line,
                    &requests,
                    &mut auth,
                    &mut driver.mirror,
                    feed_now,
                );
            }
        }
        if std::mem::take(&mut requests.reload_admin_data) {
            for e in admin_data.reload(config.admin.enable_whitelist, Utc::now()) {
                log_color(e, ConsoleColor::Red);
            }
            players.override_password_enabled = admin_data.permissions.override_enabled();
            if let Some(refusal) = admin_data.permissions.override_refusal() {
                log(refusal);
            }
        }
        if std::mem::take(&mut requests.reload_game_config) {
            // ConfigCommand.ReloadCommand: the gameplay config too, not just the RA files.
            // Re-stamp first so a same-size rewrite is not lost by the throttled poll.
            config_stamps = sl_config::reload::stamps(&watched_paths);
            config_watcher.note(Instant::now());
        }
        if std::mem::take(&mut requests.query_kick_all)
            && let Some(query) = &query_server
        {
            query.disconnect_all();
        }
        if let Some(result) = poll_central_ip_lookup(&mut central_ip_lookup) {
            match result {
                Ok(ip) => log(format!("IP: {ip}")),
                Err(error) => log(format!("Central Server IP lookup failed: {error}")),
            }
        }
        if std::mem::take(&mut requests.central_ip_lookup) {
            if central_ip_lookup.is_some() {
                log("A Central Server IP lookup is already running.");
            } else {
                let (send, receive) = mpsc::sync_channel(1);
                match std::thread::Builder::new()
                    .name("Central IP lookup".to_owned())
                    .spawn(move || {
                        let result = sl_auth::central::fetch_reported_ip(
                            &sl_auth::central::CentralConfig::default(),
                        );
                        let _ = send.send(result);
                    }) {
                    Ok(_) => central_ip_lookup = Some(receive),
                    Err(error) => log(format!("Could not start Central Server IP lookup: {error}")),
                }
            }
        }

        if let Some(client) = requests.query_disconnect.take()
            && let Some(query) = &query_server
        {
            query.disconnect(client);
        }
        if std::mem::take(&mut requests.reload_translations) {
            // TranslationReader.Refresh: re-read the server's translation files.
            server_info.translations = load_translations();
            log("Translations have been reloaded! Some elements may require full level reload.");
        }
        if let Some(state) = requests.idle.take() {
            // IdleMode.SetIdleMode.
            if let Some(transition) = idle.set_active(state, Instant::now()) {
                log_idle_transition(transition);
            }
        }
        if let Some(port) = requests.redirect_port.take() {
            server_info.redirect_port = port;
        }
        if let Some(action) = requests.next_round.take() {
            server_info.next_round = action;
            send_code(match action {
                NextRoundAction::DoNothing => OutputCode::ExitActionReset,
                NextRoundAction::Restart => OutputCode::ExitActionRestart,
                NextRoundAction::Shutdown => OutputCode::ExitActionShutdown,
            });
        }
        #[cfg(unix)]
        {
            requests.shutdown |= shutdown_signal.load(std::sync::atomic::Ordering::Relaxed);
        }
        #[cfg(windows)]
        {
            requests.shutdown |= windows_shutdown_signal::requested();
        }
        if std::mem::take(&mut requests.shutdown) {
            // Shutdown.Quit: ordinary shutdown is a separate client notice, not rr.
            send_code(OutputCode::ExitActionShutdown);
            queue_server_shutdown_notice(&mut driver.mirror, now);
            finish_server_shutdown(&mut driver);
            if let Ok(lines) = admin_data.logs.flush() {
                forward_query_logs(query_server.as_ref(), &lines);
            }
            shutdown.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(query) = query_server.take() {
                query.stop();
            }
            log("Shutting down the server...");
            session.note_shutdown();
            if let Some(sf) = slforge.as_mut() {
                let now = driver.now();
                sf.shutdown_with_game_api(
                    &mut session,
                    &mut world,
                    &mut doors,
                    &mut driver.mirror,
                    &players,
                    now,
                );
            }
            return Ok(());
        }
        if take_admin_round_restart_request(
            &mut requests.restart_round,
            restart_at.is_some(),
            physics_settled,
            server_info.next_round,
        ) && session.queue_round_restart_requested(false)
        {
            restart_by_admin = true;
        }
        if last_logs_flush.elapsed() >= SERVER_LOGS_FLUSH_INTERVAL {
            last_logs_flush = Instant::now();
            match admin_data.logs.flush() {
                Ok(lines) => deliver_log_lines(
                    &lines,
                    &requests,
                    &mut auth,
                    driver.now(),
                    &mut driver.mirror,
                    query_server.as_ref(),
                ),
                Err(e) => log(format!("server logs: {e}")),
            }
        }

        let auto_restart = session.take_restart_request();
        let admin_restart = std::mem::take(&mut restart_by_admin);
        if (auto_restart || admin_restart) && restart_at.is_none() {
            // RoundRestart.ChangeLevel: StopNextRound decides whether the server restarts or
            // quits instead of loading a new round.
            if server_info.next_round != NextRoundAction::DoNothing {
                let restart = server_info.next_round == NextRoundAction::Restart;
                if restart {
                    send_code(OutputCode::ExitActionRestart);
                    log("Restarting the server (RestartNextRound command was used)...");
                } else {
                    send_code(OutputCode::ExitActionShutdown);
                    log("Shutting down the server (StopNextRound command was used)...");
                }
                // ServerRebootRestart (with the rejoin delay byte) when restarting;
                // RedirectRestart to another port or a plain shutdown otherwise.
                let port = server_info.redirect_port;
                let payload = if restart {
                    vec![
                        SERVER_REBOOT_RESTART,
                        restart_delay_byte(FULL_RESTART_REJOIN_TIME),
                    ]
                } else if port != 0 {
                    log(format!("Redirecting players to port {port}..."));
                    let mut p = vec![REDIRECT_RESTART];
                    p.extend_from_slice(&port.to_le_bytes());
                    p.push(restart_delay_byte(0.0));
                    p
                } else {
                    Vec::new()
                };
                if restart || port != 0 {
                    // Restart and redirection deliberately suppress the shutdown notice.
                    let msg = pack(message_id(ROUND_RESTART_MESSAGE), &payload);
                    let connections: Vec<_> = driver.mirror.connections().collect();
                    for conn in connections {
                        driver.mirror.send_packed(conn, &msg, RELIABLE, now);
                    }
                    let_players_leave(&mut driver);
                } else {
                    queue_server_shutdown_notice(&mut driver.mirror, now);
                    finish_server_shutdown(&mut driver);
                }
                if let Ok(lines) = admin_data.logs.flush() {
                    forward_query_logs(query_server.as_ref(), &lines);
                }
                session.note_shutdown();
                shutdown.store(true, std::sync::atomic::Ordering::Relaxed);
                if let Some(query) = query_server.take() {
                    query.stop();
                }
                if let Some(sf) = slforge.as_mut() {
                    let now = driver.now();
                    sf.shutdown_with_game_api(
                        &mut session,
                        &mut world,
                        &mut doors,
                        &mut driver.mirror,
                        &players,
                        now,
                    );
                }
                return Ok(());
            }
            let msg = pack(message_id(ROUND_RESTART_MESSAGE), &[REGULAR_RESTART]);
            let connections: Vec<_> = driver.mirror.connections().collect();
            for &conn in &connections {
                driver.mirror.send_packed(conn, &msg, RELIABLE, now);
            }
            // RoundRestart.OnRestartTriggered: CassieAnnouncementDispatcher.ClearAll.
            let clear = session.cassie_clear();
            for conn in connections {
                if driver.mirror.is_ready(conn) {
                    driver.mirror.send_packed(conn, &clear, RELIABLE, now);
                }
            }
            world.begin_scene_reload(&mut driver.mirror, now);
            if let Some(runtime) = &mut tick_runtime {
                runtime.reset_round();
            }
            preauth.delay_connections = true;
            // `ServerRoundRestartOperation.InitOperation` loads the scene at once. The clients
            // must hear of the restart before the build blocks this thread, to load meanwhile.
            driver.flush()?;
            restart_at = Some(now);
        }

        let tick = Instant::now();
        #[cfg(feature = "profiling")]
        let _profile_preauth = sl_profiling::begin(sl_profiling::scopes::PREAUTH);
        preauth.tick(tick - last_tick, tick);
        metrics.record(Probe::Preauth, tick.elapsed());
        #[cfg(feature = "profiling")]
        drop(_profile_preauth);
        last_tick = tick;
        let frame_elapsed = frame_start.elapsed();
        if let Some(runtime) = &mut tick_runtime {
            runtime.observe_frame(frame_elapsed, config.network.tickrate);
        }
        metrics.record(Probe::Frame, frame_elapsed);
        if let Some(telemetry) = monitor_telemetry.as_mut() {
            telemetry.note_frame(frame_elapsed);
        }
        #[cfg(feature = "profiling")]
        drop(_profile_frame);
        refresh_gauges(&metrics, &driver, &world, &session, join_order.len() + 1);
        if let Some(telemetry) = monitor_telemetry.as_mut() {
            telemetry.maybe_publish(
                &config,
                &server_info,
                &players,
                &session,
                &world,
                &driver,
                &metrics,
                tick_runtime.as_ref(),
            );
        }
        if config.metrics.enabled
            && config.metrics.report_interval > 0
            && last_metrics_report.elapsed()
                >= Duration::from_secs(config.metrics.report_interval.into())
        {
            last_metrics_report = Instant::now();
            for l in metrics_report(&metrics) {
                log(l);
            }
            if let Some(runtime) = &tick_runtime {
                log(runtime.report());
            }
            if adaptive_physics
                && let Some(dynamics) = session.physics().and_then(|world| world.dynamics())
            {
                log(format!(
                    "Rapier {:?}; steps {:?}; costs {:?}",
                    dynamics.physics_decision(),
                    dynamics.step_counts(),
                    dynamics.physics_costs()
                ));
            }
        }
        std::thread::sleep(if idle.active() {
            IDLE_POLL_INTERVAL
        } else {
            POLL_INTERVAL
        });
    }
}

/// Extract the collider byte only from a complete CmdServerInteract payload.
fn elevator_collider(payload: &[u8]) -> Option<u8> {
    let [_, _, _, _, collider] = payload else {
        return None;
    };
    Some(*collider)
}

/// Publishes replication volume once per Mirror send tick. The counters are deltas of the
/// per-tick values, so a frame without a send tick must not add them again: `SendTickStats::tick`
/// is the monotonic serial that tells them apart.
fn refresh_replication_metrics(
    metrics: &Metrics,
    mirror: &sl_net::MirrorServer,
    world: &World,
    last_tick: &mut u64,
) {
    let send = mirror.last_send_stats();
    if send.tick == *last_tick {
        return;
    }
    *last_tick = send.tick;
    let stats = world.replication_stats();
    metrics.replication_ticks.inc();
    metrics.replication_states.add(stats.states as u64);
    metrics.replication_entity_states.add(send.entity_states);
    metrics
        .replication_payload_bytes
        .add(stats.payload_bytes as u64);
    metrics
        .replication_packed_bytes
        .add(stats.packed_bytes as u64);
    metrics
        .replication_shared_states
        .add(stats.shared_states as u64);
    metrics
        .replication_uncached_states
        .add(stats.uncached_states as u64);
    metrics.replication_batches.add(send.batches);
    metrics.replication_batch_bytes.add(send.batch_bytes);
    metrics.replication_last_states.set(stats.states as u64);
    metrics
        .replication_last_entity_states
        .set(send.entity_states);
    metrics
        .replication_last_payload_bytes
        .set(stats.payload_bytes as u64);
    metrics
        .replication_last_packed_bytes
        .set(stats.packed_bytes as u64);
    metrics
        .replication_last_shared_states
        .set(stats.shared_states as u64);
    metrics
        .replication_last_uncached_states
        .set(stats.uncached_states as u64);
    metrics.replication_last_batches.set(send.batches);
    metrics.replication_last_batch_bytes.set(send.batch_bytes);
}

/// Refreshes the point-in-time gauges from the live server state. Cheap: a few len() reads.
fn refresh_gauges(
    metrics: &Metrics,
    driver: &NetDriver,
    world: &World,
    session: &Session,
    players: usize,
) {
    if !metrics.enabled() {
        return;
    }
    metrics.players.set(players as u64);
    metrics.net_objects.set(world.objects().count() as u64);
    metrics
        .physics_bodies
        .set(session.physics().map_or(0, |p| p.instances().len()) as u64);
    let snapshot = driver.transport_snapshot();
    let (datagrams, bytes) = (snapshot.datagrams, snapshot.bytes);
    metrics.send_queue_datagrams.set(datagrams as u64);
    metrics.send_queue_bytes.set(bytes as u64);
    metrics
        .reliable_queue_bytes
        .set(snapshot.reliable_bytes as u64);
    // A single slow peer is what fills a reliable backlog first; the total can look healthy while
    // one connection is already near the per-peer budget.
    metrics
        .reliable_peer_peak_bytes
        .set(snapshot.max_peer_reliable_bytes as u64);
    metrics
        .pending_requests
        .set(snapshot.pending_requests as u64);
    metrics
        .resident_bytes
        .set(process_resident_bytes().unwrap_or(0));
    if let Some(logger) = LOGGER.get() {
        metrics.tcp_console_dropped.set(logger.tcp_dropped());
    }
}

/// The process's resident set size, for the memory gauge and reports.
fn process_resident_bytes() -> Option<u64> {
    #[cfg(windows)]
    {
        psapi_working_set()
    }
    #[cfg(not(windows))]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
        let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
        Some(kb * 1024)
    }
}

#[cfg(windows)]
fn psapi_working_set() -> Option<u64> {
    #[repr(C)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        #[link_name = "K32GetProcessMemoryInfo"]
        fn get_process_memory_info(
            process: isize,
            counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }
    let mut counters = ProcessMemoryCounters {
        cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
        page_fault_count: 0,
        peak_working_set_size: 0,
        working_set_size: 0,
        quota_peak_paged_pool_usage: 0,
        quota_paged_pool_usage: 0,
        quota_peak_non_paged_pool_usage: 0,
        quota_non_paged_pool_usage: 0,
        pagefile_usage: 0,
        peak_pagefile_usage: 0,
        private_usage: 0,
    };
    let ok = unsafe {
        get_process_memory_info(
            GetCurrentProcess(),
            &mut counters,
            std::mem::size_of::<ProcessMemoryCounters>() as u32,
        )
    };
    (ok != 0).then_some(counters.working_set_size as u64)
}

/// The `metrics` console command's text: histograms and the live gauges/counters.
fn metrics_report(metrics: &Metrics) -> Vec<String> {
    let mut out = Vec::new();
    if !metrics.enabled() {
        out.push("metrics: disabled (set [metrics] enabled = true in slrusted.toml)".into());
        return out;
    }
    for (probe, snap) in metrics.histograms() {
        if snap.count > 0 {
            out.push(snap.format_us(probe.name()));
        }
    }
    out.push(format!(
        "players {} | net objects {} | physics colliders {} | send queue {} datagrams / {} bytes | pending requests {}",
        metrics.players.get(),
        metrics.net_objects.get(),
        metrics.physics_bodies.get(),
        metrics.send_queue_datagrams.get(),
        metrics.send_queue_bytes.get(),
        metrics.pending_requests.get(),
    ));
    out.push(format!(
        "net in {} datagrams / {} bytes, out {} / {} | batches in {} out {} | messages in {} out {}",
        metrics.datagrams_in.get(),
        metrics.bytes_in.get(),
        metrics.datagrams_out.get(),
        metrics.bytes_out.get(),
        metrics.batches_in.get(),
        metrics.batches_out.get(),
        metrics.messages_in.get(),
        metrics.messages_out.get(),
    ));
    out.push(format!(
        "connections {} | disconnects {} | auth ok {} failed {} | preauth challenges {} rejected {} | rate limited {} | malformed disconnects {} | round restarts {}",
        metrics.connections.get(),
        metrics.disconnections.get(),
        metrics.auth_ok.get(),
        metrics.auth_failed.get(),
        metrics.preauth_challenges.get(),
        metrics.preauth_rejected.get(),
        metrics.rate_limited.get(),
        metrics.malformed_disconnects.get(),
        metrics.round_restarts.get(),
    ));
    out.push(format!(
        "resident memory {:.1} MiB",
        metrics.resident_bytes.get() as f64 / (1024.0 * 1024.0)
    ));
    out
}

#[cfg(test)]
mod round_restart_admission_tests {
    use super::{NextRoundAction, take_admin_round_restart_request, take_gameplay_delta};

    #[test]
    fn collision_readiness_admits_one_full_tick_without_replaying_load_time() {
        let mut last = 0.0;
        // A pending build cannot start gameplay even when the cadence is due.
        assert_eq!(
            take_gameplay_delta(&mut last, 2.0, true, false, false),
            None
        );
        assert_eq!(last, 0.0);

        // A result landing on a due frame admits the whole tick, starting at dt=0.
        assert_eq!(
            take_gameplay_delta(&mut last, 3.0, true, false, true),
            Some(0.0)
        );
        assert_eq!(
            take_gameplay_delta(&mut last, 3.125, false, true, true),
            None
        );
        assert_eq!(
            take_gameplay_delta(&mut last, 3.25, true, true, true),
            Some(0.25)
        );
        assert_eq!(
            take_gameplay_delta(&mut last, 3.5, true, true, true),
            Some(0.25)
        );

        // After a restart a result may land between two due frames. The first
        // complete tick gets only the interval since readiness, not the build.
        assert_eq!(
            take_gameplay_delta(&mut last, 7.0, true, false, false),
            None
        );
        assert_eq!(
            take_gameplay_delta(&mut last, 8.0, false, false, true),
            None
        );
        assert_eq!(last, 8.0);
        assert_eq!(
            take_gameplay_delta(&mut last, 8.125, true, true, true),
            Some(0.125)
        );
        assert_eq!(
            take_gameplay_delta(&mut last, 8.375, true, true, true),
            Some(0.25)
        );
    }

    #[test]
    fn in_process_restart_waits_for_collision_readiness_and_is_taken_once() {
        let mut pending = true;
        for _ in 0..2 {
            assert!(!take_admin_round_restart_request(
                &mut pending,
                false,
                false,
                NextRoundAction::DoNothing,
            ));
            assert!(pending);
        }

        assert!(take_admin_round_restart_request(
            &mut pending,
            false,
            true,
            NextRoundAction::DoNothing,
        ));
        assert!(!pending);
        assert!(!take_admin_round_restart_request(
            &mut pending,
            false,
            true,
            NextRoundAction::DoNothing,
        ));
    }

    #[test]
    fn whole_process_exit_actions_do_not_wait_for_collision_readiness() {
        for action in [NextRoundAction::Restart, NextRoundAction::Shutdown] {
            let mut pending = true;
            assert!(take_admin_round_restart_request(
                &mut pending,
                false,
                false,
                action,
            ));
            assert!(!pending);
        }
    }

    #[test]
    fn an_already_scheduled_restart_consumes_a_duplicate_request() {
        let mut pending = true;
        assert!(!take_admin_round_restart_request(
            &mut pending,
            true,
            true,
            NextRoundAction::DoNothing,
        ));
        assert!(!pending);
    }
}

#[cfg(test)]
mod elevator_command_tests {
    use super::elevator_collider;

    #[test]
    fn collider_requires_an_exact_interaction_payload() {
        assert_eq!(elevator_collider(&[1, 0, 0, 0, 7]), Some(7));
        assert_eq!(elevator_collider(&[1, 0, 0, 0]), None);
        assert_eq!(elevator_collider(&[1, 0, 0, 0, 7, 0]), None);
    }

    #[test]
    fn empty_built_world_is_fatal_not_settled() {
        use sl_physics::{Layers, PhysicsWorld};
        let layers = Layers {
            names: vec!["Default".to_string()],
            collision_matrix: vec![u32::MAX],
        };
        let empty = PhysicsWorld::new(layers, Vec::new(), Vec::new());
        assert_eq!(
            super::collider_world_fatal_reason(&empty, false),
            Some("built world has no collision geometry")
        );
        // A custom world builds no vanilla geometry: the empty world is expected there.
        assert_eq!(super::collider_world_fatal_reason(&empty, true), None);
    }

    #[test]
    fn disabled_generation_round_seed_is_the_disabled_seed() {
        use sl_config::Config;
        assert_eq!(super::GENERATION_DISABLED_SEED, -1);
        let disabled =
            Config::parse("[world]\ngeneration = 'disabled'\nseed = 12345\n", "test").unwrap();
        assert_eq!(super::round_seed(&disabled), -1);
        // Vanilla mode is untouched: a fixed seed still wins, -1 in YAML still means random.
        let fixed = Config::parse("[world]\nseed = 12345\n", "test").unwrap();
        assert_eq!(super::round_seed(&fixed), 12345);
        let random = Config::parse("[world]\nseed = -1\n", "test").unwrap();
        assert!(super::round_seed(&random) >= 1);
    }
}

#[test]
fn pb2_graceful_shutdown_notifies_ready_clients_without_round_restart() {
    let mut server = MirrorServer::new(ServerConfig::default());
    for conn in [1, 2, 3] {
        server.on_connected(conn, 0.0);
    }
    server.set_ready(1);
    server.set_ready(3);
    queue_server_shutdown_notice(&mut server, 1.0);
    server.flush(1.0);
    let expected = message_id("ServerShutdown+ServerShutdownMessage");
    let mut recipients = Vec::new();
    while let Some(tx) = server.poll_transmit() {
        let (_, messages) = mirror_proto::unbatch(&tx.data).unwrap();
        for bytes in messages {
            let (id, payload) = mirror_proto::unpack(bytes).unwrap();
            assert_ne!(id, message_id(ROUND_RESTART_MESSAGE));
            if id == expected {
                assert!(payload.is_empty());
                assert_eq!(tx.channel, 4);
                assert_eq!(tx.delivery, sl_net::server::CHANNELS[4]);
                recipients.push(tx.conn);
            }
        }
    }
    recipients.sort_unstable();
    assert_eq!(recipients, [1, 3]);
    assert_eq!(server.connections().count(), 3); // disconnect follows delivery window
}

#[test]
fn pb2_client_reports_reach_dispatch_on_join_and_rejoin() {
    let mut server = MirrorServer::new(ServerConfig::default());
    register_client_reports(&mut server);
    for conn in [1, 2] {
        server.on_connected(conn, 0.0);
        let _ = server.poll_event();
        for name in [
            "VoiceChat.VoiceChatPrivacySettings+VcPrivacyMessage",
            "UserSettings.ServerSpecific.SSSUserStatusReport",
            "VoiceChat.Networking.VoiceMessage",
            "PlayerRoles.Voice.VoiceChatReceivePrefs+GroupMuteFlagsMessage",
            "PlayerRoles.Voice.LandlinePhones.LandlineCallManager+SelfReportMessage",
        ] {
            let expected = message_id(name);
            let mut batch = mirror_proto::Batcher::new(usize::MAX);
            batch.add_message(&mirror_proto::pack(expected, &[0]), 0.0);
            server.on_data(conn, &batch.take_batch().unwrap(), 0.0);
            assert!(
                matches!(server.poll_event(), Some(ServerEvent::Message { id, .. }) if id == expected),
                "{name}"
            );
            assert_eq!(server.poll_disconnect(), None);
        }
        server.on_disconnected(conn);
        let _ = server.poll_event();
    }
}

#[test]
#[ignore = "requires the local PB2 build 27538155 runtime"]
fn pb2_room_spawns_keep_parent_local_pose_and_world_physics() {
    let root = std::path::PathBuf::from(std::env::var_os("SLRUSTED_TEST_DATA").unwrap());
    let schema = Schema::load(&root.join("schema/schema.json")).unwrap();
    let templates = Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let data = MapGenData::load(root.join("world/mapgen.json")).unwrap();
    let facility = MapGenerator::new(&data).unwrap().generate(210010996);
    let (objects, missing) = pb2_map_objects(&facility, &templates);
    assert!(missing.is_empty(), "{missing:?}");
    assert_eq!(objects.len(), 592);
    let mut changed = 0;
    for o in objects {
        if let Some(room) = facility.rooms.get(o.instance) {
            let identity = room
                .identities
                .iter()
                .find(|i| i.source_key == o.source_key)
                .unwrap();
            assert_eq!(o.object.position, o.template.local_position, "{}", o.path);
            assert_eq!(o.object.rotation, o.template.local_rotation);
            assert_eq!(o.object.scale, o.template.local_scale);
            assert_eq!(o.world_position, identity.position);
            assert_eq!(o.world_rotation, identity.rotation);
            assert_eq!(o.world_scale, identity.scale);
            if identity.extracted && o.object.position != identity.position {
                changed += 1;
            }
        } else {
            assert_eq!(o.object.position, o.world_position);
        }
    }
    assert!(changed >= 20);
}
