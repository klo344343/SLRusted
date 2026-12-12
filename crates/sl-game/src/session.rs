//! A round on the server: the lobby, the round start and player roles, tied to the networked
//! objects that show them (`RoundStart.Timer`, the host's `CharacterClassManager.RoundStarted`,
//! `RpcRoundStarted`, `RoleSyncInfo`).

#[derive(Clone, Copy)]
pub enum PhysicsQueryPhase {
    MotorClearance,
    ExplosionOcclusion,
    /// `TryRaycastRoom`'s vertical zone probes for the SCP-1853 visibility pass.
    VisionZone,
    /// The SCP-1853 line-of-sight queries for every observer's candidates.
    VisionLine,
}

/// Synchronous preparation of read-only queries and disjoint output buffers.
/// Why motor preparation was, or was not, submitted for the current gameplay update.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MotorPreparationGate {
    TraceEnabled,
    PhysicsUnavailable,
    CandidateThreshold,
    NoEligibleInputs,
    EligibleThreshold,
    Ready,
}

pub trait GameplayPreparation {
    fn parallel_physics_queries(&self, candidates: usize) -> bool {
        candidates > 1
    }

    /// Whether the SCP-1853 visibility queries may use the worker pool. The default keeps
    /// every caller on the owner thread until an execution backend opts in.
    fn parallel_visibility(&self, _queries: usize) -> bool {
        false
    }

    fn run(
        &mut self,
        view: sl_physics::query_batch::QueryView<'_>,
        queries: &[sl_physics::query_batch::IndexedQuery],
    ) -> Result<
        sl_physics::query_batch::Batch<Vec<sl_physics::query_batch::IndexedResult>>,
        sl_physics::query_batch::QueryBatchError,
    >;

    fn run_for(
        &mut self,
        _phase: PhysicsQueryPhase,
        view: sl_physics::query_batch::QueryView<'_>,
        queries: &[sl_physics::query_batch::IndexedQuery],
    ) -> Result<
        sl_physics::query_batch::Batch<Vec<sl_physics::query_batch::IndexedResult>>,
        sl_physics::query_batch::QueryBatchError,
    > {
        self.run(view, queries)
    }

    fn parallel_positions(&self, _recipients: usize, _targets: usize) -> bool {
        false
    }

    fn encode_positions(&mut self, _packets: &mut [crate::fpc::PositionPacket]) {}

    fn parallel_motor_sweeps(&self, _candidates: usize) -> bool {
        false
    }

    fn solve_motors(&mut self, _jobs: &mut [MotorSolveJob<'_>]) {}

    fn observe_motor_sweeps(&mut self, _accepted: usize) {}

    /// Owner-side eligibility diagnostics, called once per movement update when a backend exists.
    fn observe_motor_gate(
        &mut self,
        _gate: MotorPreparationGate,
        _candidates: usize,
        _eligible: usize,
    ) {
    }

    fn parallel_hitboxes(&self, _players: usize) -> bool {
        false
    }

    fn classify_hitboxes(&mut self, _jobs: &mut [HitboxMotionJob<'_>]) {}
}

pub use GameplayPreparation as LineOfSightBatch;
pub use hitreg::HitboxMotionJob;
pub use movement::MotorSolveJob;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use mirror_proto::{
    NetworkReader, NetworkWriter, ReadError, RemoteCall, function_hash, message_id, pack,
};
use rand::Rng;
use rand::seq::SliceRandom;
use serde_json::json;
use sl_net::server::RELIABLE;
use sl_net::world::{HOST_CONNECTION, World};
use sl_net::{ConnectionId, MirrorServer};
use sl_physics::PhysicsWorld;
use sl_physics::dynamics::Motion;
use sl_proto::{ObjectTemplate, Schema};

use crate::announcements::Part;
use crate::damage::{
    Attacker, DamageHandler, DeadPlayer, Health, Hitbox, Kind, Outcome, Ragdolls, Victim,
    apply_damage, cassie_death, translation, write_hitmarker,
};
use crate::doors::{Doors, lock};
use crate::effects::{Effect as Status, Effects};
use crate::elevators::{ChamberFrame, Elevators};
use crate::escape::Scenario;
use crate::fpc::{FpcState, PositionHistory, SyncData};
use crate::geometry::{Bounds, Camera, Vec3, add, euler, scale, sqr_distance, sub};
use crate::grenades::Grenades;
use crate::inventory::{Inventories, item};
use crate::lockers::{LockerInteraction, LockerPhysicsChange, Lockers};
use crate::nickname::{Nickname, clean_nick_command};
use crate::objects::set_sync_var;
use crate::players::Players;
use crate::respawn::{self, UnitNames, Wave, Waves};
use crate::roles::{PlayerRole, RoleAssigner, role, write_role_pack, write_role_sync_with_screen};
use crate::roles::{is_enemy, is_flamingo, is_scp, role_name, team};
use crate::round::{Round, RoundEvent};
use crate::round_end::{self, ClassList, RoundEnd};
use crate::scp_spawner::Preferences;
use crate::scp173::{
    self, Action, Collisions, Context, DEFAULT_X_SCREEN_EDGE, Me, OWNER_BACKTRACKING, Recipients,
    Scp173, Scp173Params, TARGET_BACKTRACKING, Viewer,
};
use crate::spawnpoints::RoleSpawnpoints;
use crate::stats::{
    StatValues, SyncMode, can_receive, class_changed, stamina_mode_for_role, write_stat,
};
use crate::subroutines::SubroutineMessage;
use crate::subtitles::ty;
use crate::voice::{self, Voice, VoiceRole};
use crate::waypoints::Waypoints;

const NICKNAME: &str = "NicknameSync";
const RPC_ROUND_STARTED: &str = "System.Void CharacterClassManager::RpcRoundStarted()";
const ROUND_START: &str = "GameCore.RoundStart";
const CLASS_MANAGER: &str = "CharacterClassManager";
/// How long positions are kept for backtracking (`FpcBacktracker`).
const HISTORY_SECONDS: f64 = 1.0;

/// A world position and the moving frame it was recorded in, if any.
#[derive(Clone, Copy)]
struct PositionSample {
    time: f64,
    position: Vec3,
    waypoint: Option<u8>,
}

/// `MovementTracer` stores positions relative to a waypoint, including positions from before
/// the player left that waypoint. Carry those samples with the chamber's current frame.
fn rebase_chamber_history(
    history: &mut HashMap<ConnectionId, VecDeque<PositionSample>>,
    waypoint: u8,
    transform: impl Fn(Vec3) -> Vec3,
) {
    for sample in history.values_mut().flatten() {
        if sample.waypoint == Some(waypoint) {
            sample.position = transform(sample.position);
        }
    }
}

#[cfg(test)]
mod elevator_history_tests {
    use super::*;

    #[test]
    fn chamber_motion_preserves_local_history_across_a_shaft_transfer() {
        let passenger = VecDeque::from([
            PositionSample {
                time: 1.0,
                position: [1.0, 0.0, 0.0],
                waypoint: Some(4),
            },
            PositionSample {
                time: 1.1,
                position: [1.1, 0.0, 0.0],
                waypoint: Some(4),
            },
            PositionSample {
                time: 1.2,
                position: [8.0, 0.0, 0.0],
                waypoint: None,
            },
        ]);
        let other = VecDeque::from([PositionSample {
            time: 1.0,
            position: [2.0, 0.0, 0.0],
            waypoint: Some(5),
        }]);
        let mut history = HashMap::from([(1, passenger), (2, other)]);
        let rotation = crate::geometry::yaw_rotation(90.0);
        rebase_chamber_history(&mut history, 4, |p| {
            add([500.0, 30.0, -200.0], crate::geometry::rotate(rotation, p))
        });
        let samples = &history[&1];
        assert!(crate::geometry::length(sub(samples[1].position, samples[0].position)) < 0.101);
        assert_eq!(samples[2].position, [8.0, 0.0, 0.0]);
        assert_eq!(history[&2][0].position, [2.0, 0.0, 0.0]);
        assert!((samples[0].position[0] - 500.0).abs() < 0.001);
        assert!((samples[0].position[2] + 201.0).abs() < 0.001);
    }
}

/// `SLRUSTED_SCP_TRACE=1`: log every SCP subroutine command (connection, role, net id, sync
/// index, payload size) and every read failure that disconnects its sender. Off by default;
/// the path is event-driven, so this never logs per game tick.
fn scp_trace() -> bool {
    static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRACE.get_or_init(|| std::env::var("SLRUSTED_SCP_TRACE").as_deref() == Ok("1"))
}

/// `SLRUSTED_PHYSICS_TRACE=<group>`: dump a locker chamber's flap pose at every progress step
/// (a chamber group starts at `0x8000_0000`, so it never collides with a pickup net id, which the
/// same variable traces in `dynamics`).
fn locker_trace(group: u32) -> bool {
    static TRACE: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *TRACE.get_or_init(|| std::env::var("SLRUSTED_PHYSICS_TRACE").ok()?.parse().ok()) == Some(group)
}

/// `SLRUSTED_DOOR_TRACE=1`: log door collision state changes (off by default).
/// `SLRUSTED_DOOR_TRACE=<net-id>`: also dump that door's panel registration and per-progress
/// collider poses once, for diagnosing a specific door.
fn door_trace() -> bool {
    static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRACE.get_or_init(|| {
        std::env::var("SLRUSTED_DOOR_TRACE").is_ok_and(|v| !v.is_empty() && v != "0")
    })
}

/// `SLRUSTED_ELEVATOR_TRACE=1`: log chamber and passenger motion (off by default).
fn elevator_trace() -> bool {
    static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRACE.get_or_init(|| std::env::var("SLRUSTED_ELEVATOR_TRACE").as_deref() == Ok("1"))
}

/// `SLRUSTED_CHOPPER_TRACE=1`: log the OH-58D animator's state, activation and first body pose.
fn chopper_trace() -> bool {
    static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRACE.get_or_init(|| std::env::var("SLRUSTED_CHOPPER_TRACE").as_deref() == Ok("1"))
}

/// The specific door net id to dump panel detail for (`SLRUSTED_DOOR_TRACE=<net-id>`), if any.
fn door_trace_id() -> Option<u32> {
    static ID: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *ID.get_or_init(|| {
        std::env::var("SLRUSTED_DOOR_TRACE")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
    })
}

#[derive(Clone, Copy)]
enum PickupSpawnState {
    Default,
    Candy(crate::scp330::Candy),
    DeployedJar,
    Scp914(Option<u16>),
}

pub mod admin;
pub mod cola;
mod deadman;
mod decontamination;
mod disarming;
mod dummies;
mod facility;
mod firearms;
mod flyby;
mod grenade_actions;
mod hitreg;
pub mod intercom;
mod jailbird;
mod marshmallow;
mod microhid;
mod movement;
mod objectives;
mod pit_death;
mod pocket_dimension;
mod scp021_j;
mod scp049;
mod scp0492;
mod scp079;
mod scp096;
mod scp106;
pub mod scp1344;
mod scp1507;
mod scp1509;
mod scp1853;
mod scp244;
mod scp268;
mod scp3114;
mod scp330;
mod scp914;
mod scp939;
mod scp953;
mod scp_throwables;
mod seasonal_objects;
pub mod spectating;
pub mod sss;
mod tantrum;
mod tesla;
mod visualize;
mod warhead;
pub mod workstations;

#[derive(Clone, Debug)]
pub struct SessionConfig {
    /// `PlayerAuthenticationManager.OnlineMode`: `CmdSetNick` is ignored while it is set.
    pub online_mode: bool,
    pub dms_enabled: bool,
    pub dms_activation_time: f64,
    /// `team_respawn_queue`.
    pub team_queue: String,
    /// `allow_scp_overflow`.
    pub allow_scp_overflow: bool,
    /// `lobby_waiting_time`.
    pub lobby_waiting_time: i16,
    /// `late_join_time`, seconds after the round start during which joiners still spawn.
    pub late_join_time: f64,
    /// `friendly_fire` (`ServerConsole.FriendlyFire`): whether teammates can be damaged at all.
    pub friendly_fire: bool,
    /// `friendly_fire_multiplier`: the damage multiplier of friendly fire while it is on.
    pub friendly_fire_multiplier: f32,
    /// `player_list_title` (`PlayerList.Title`): the player list's header, rich text allowed.
    pub player_list_title: String,
    /// `spawn_protect_*` (`CustomPlayerEffects.SpawnProtected`'s statics).
    pub spawn_protect: crate::spawn_protect::SpawnProtection,
    /// `ff_detector_*` (`FriendlyFireConfig`): the teamkill detector's settings.
    pub ff_detector: crate::friendly_fire::Config,
    /// `end_round_on_one_player`.
    pub end_round_on_one_player: bool,
    /// `auto_round_restart_time`.
    pub auto_round_restart_time: i32,
    /// `keep_items_after_escaping`.
    pub keep_items_after_escaping: bool,
    pub cuffed_escape_changes_team: bool,
    pub allow_disarmed_interaction: bool,
    /// `stamina_balance_*`.
    pub stamina: crate::motor::StaminaSettings,
    /// `GameCore.Version.ActiveHoliday` override (0 = None, the 14.2.9 compiled value).
    /// Seasonal content (SCP-3114 spawns, SCP-1507, SCP-956/559/2536) only activates
    /// when this is set to a holiday; the stock build never does.
    pub active_holiday: i32,
}

impl SessionConfig {
    /// `AttackerDamageHandler._ffMultiplier`: the multiplier when friendly fire is on, else 0.
    pub fn ff_multiplier(&self) -> f32 {
        if self.friendly_fire {
            self.friendly_fire_multiplier
        } else {
            0.0
        }
    }
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            online_mode: true,
            dms_enabled: true,
            dms_activation_time: crate::deadman::DEFAULT_ACTIVATION_TIME,
            team_queue: crate::roles::DEFAULT_TEAM_QUEUE.into(),
            allow_scp_overflow: false,
            lobby_waiting_time: 20,
            late_join_time: 0.0,
            friendly_fire: false,
            friendly_fire_multiplier: 0.4,
            player_list_title: "<color=red>SL: Rusted</color>".into(),
            spawn_protect: Default::default(),
            ff_detector: crate::friendly_fire::Config::default(),
            end_round_on_one_player: false,
            auto_round_restart_time: 10,
            keep_items_after_escaping: true,
            cuffed_escape_changes_team: true,
            allow_disarmed_interaction: false,
            stamina: Default::default(),
            active_holiday: crate::seasonal::holiday::NONE,
        }
    }
}

/// What `NicknameSync.UserCode_CmdSetNick__String` did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NickCommand {
    /// `NickSet` or online mode: the name is left as it is.
    Ignored,
    /// `SetNick` ran: `nicknames` and `_myNickSync` hold the cleaned value.
    Applied,
    /// Nothing printable: `ServerConsole.Disconnect(conn, "You may not have an empty name.")`.
    Empty,
}

/// A spawned `Hazards.PrismaticCloud`: the networked object plus its 30 s lifetime.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PrismaticCloudState {
    pub net_id: u32,
    pub expires: f64,
}

struct ActiveLockerWaypoint {
    id: u8,
    frame: crate::waypoints::LockerFrame,
}

pub struct Session {
    pub(crate) facility: crate::facility::FacilityObjects,
    pub(crate) windows: crate::windows::BreakableWindows,
    pub(crate) teslas: crate::tesla::TeslaGates,
    scp914: Option<crate::scp914::Instance>,
    scp914_recipes: crate::scp914::Recipes,
    pocket_dimension: crate::pocket_dimension::PocketDimension,
    intercom: Option<intercom::IntercomRuntime>,
    workstations: workstations::Workstations,
    deadman: crate::deadman::DeadmanSwitch,
    pub config: SessionConfig,
    pub round: Round,
    /// Message ids: one immutable owner, no loose numbers in the tick loop.
    pub(crate) network: crate::resources::NetworkIds,
    /// Lifecycle ledger and generation used to reject stale prepared work.
    pub(crate) lifecycle: crate::resources::ResourceLifecycle,
    /// Process-wide identity of this world instance. Never reused, so work
    /// prepared against a previous `Session` is rejected even after a fast
    /// restart reuses the same connection ids.
    pub(crate) world_id: u64,
    /// `DrawableLine.DrawableLines`: the debug line system's server-side statics.
    pub drawable_lines: crate::drawable_lines::DrawableLines,
    /// `DisplayKitManager.ServerCanvases`: server DisplayKit canvases.
    pub(crate) display_canvases: crate::displaykit::CanvasRegistry,
    /// The spawned `ServerConfigSynchronizer` (`setconfig` refreshes its SyncVars live).
    config_synchronizer: Option<(sl_proto::ObjectTemplate, u32)>,
    pub waypoints: Waypoints,
    pub(crate) schema: Arc<Schema>,
    assigner: RoleAssigner,
    pub(crate) spawnpoints: RoleSpawnpoints,
    /// The `RoundStart` scene object.
    round_start: Option<(u32, ObjectTemplate)>,
    summary: Option<RoundSummary>,
    restart_requested: bool,
    waves: Waves,
    unit_names: UnitNames,
    /// `CassieAnnouncementDispatcher`: the queued announcements and their playback timers.
    cassie: crate::cassie::Queue,
    previous_wave: HashMap<ConnectionId, Wave>,
    scp_damage_steps: HashMap<ConnectionId, i32>,
    pub(crate) roles: HashMap<ConnectionId, PlayerRole>,
    /// `PlayerFollower` components on dummy players.
    dummy_followers: HashMap<ConnectionId, ConnectionId>,
    /// `DummyKeyEmulator` entries of each dummy's equipped items: (owner, serial, key).
    dummy_keys: HashMap<(ConnectionId, u16, crate::dummy_keys::Key), dummies::DummyKeyState>,
    /// `DummyKeyEmulator._registeredListeners`: a key enters the catalogue only after the
    /// item's module has actually polled it for the first time.
    dummy_key_registrations: HashSet<(ConnectionId, u16, crate::dummy_keys::Key)>,
    /// `DummyKeyEmulator` entries of a dummy's role subroutines: (owner, subroutine type, key).
    dummy_role_keys:
        HashMap<(ConnectionId, &'static str, crate::dummy_keys::Key), dummies::DummyKeyState>,
    /// `DummyEmulator.AnyListeners` of the role's subroutines; a key enters the catalogue only
    /// after its ability has polled it for the first time.
    dummy_role_key_registrations: HashSet<(ConnectionId, &'static str, crate::dummy_keys::Key)>,
    /// `VisualizeCollidersCommand.ActiveInstances`: primitive toys per visualized room.
    visualized_colliders: HashMap<usize, Vec<u32>>,
    /// `RoleAssigner.AlreadySpawnedPlayers` contains the shared `ID_Dummy` for this round.
    dummy_spawned_this_round: bool,
    role_started_at: HashMap<ConnectionId, f64>,
    /// Trigger overlaps at the previous authoritative motor sample, including ignored entries.
    pit_contacts: HashMap<ConnectionId, Vec<usize>>,
    /// Local, opt-in `role_trace` diagnostics (never records tokens, IPs or Steam ids).
    role_trace: crate::role_trace::RoleTrace,
    /// Wave whose spawn loop is currently assigning roles; recorded in `role_trace`.
    active_wave: Option<Wave>,
    /// Optional note for the next recorded role change, set by RA target resolution.
    trace_note: &'static str,
    /// `ReferenceHub.AllHubs` order: the host, then players in join order.
    pub(crate) order: Vec<ConnectionId>,
    /// Players whose `Start` has not sent them the role pack yet.
    pending_pack: Vec<ConnectionId>,
    started_at: Option<f64>,
    /// `ReserveAmmoSync.ServerLastSent`: the last (ammo type, reserve) told per owner.
    reserve_last_sent: HashMap<ConnectionId, (i32, u16)>,
    /// `ScpSpawnPreferences.Preferences`, by connection.
    preferences: HashMap<ConnectionId, Preferences>,
    /// `RoleAssigner.ScpsOverflowing` for this round.
    scps_overflowing: bool,
    scp_shield_overflow_bonus: f32,
    /// Players whose stats changed role this frame (sent on the next update).
    pending_stats: Vec<ConnectionId>,
    /// The movement of every player with a first person role.
    pub(crate) fpc: HashMap<ConnectionId, FpcState>,
    /// The server side of each first person player's movement module.
    pub(crate) motors: HashMap<ConnectionId, movement::Motor>,
    /// `SLRUSTED_MOTOR_TRACE`: the last logged (contact instance, divergence bucket) per player,
    /// so near-identical frames are not logged every tick.
    pub(crate) motor_trace_last: HashMap<ConnectionId, (Option<usize>, u32)>,
    /// `FpcGravityController.SyncedValues`: the gravity of each player it was changed for.
    pub(crate) gravities: HashMap<ConnectionId, Vec3>,
    /// `FpcServerPositionDistributor.PreviouslySent`: (receiver, target) → what it last got.
    sent: PositionHistory,
    /// Per-tick buffers and network cadence, owned by the runtime.
    pub(crate) runtime: crate::resources::RuntimeScratch,
    last_update: Option<f64>,
    pub(crate) simulation_now: f64,
    /// Inventories, when item data is available.
    pub(crate) inventories: Option<Inventories>,
    pub(crate) searches: crate::pickups::Searches,
    /// The admin toys (`spawntoy`): their prefabs, searches and target damage reports.
    pub(crate) admin_toys: crate::admin_toys::AdminToys,
    /// `ServerSpecificSettingsSync`: the server settings tab and its implementation examples.
    pub(crate) sss: sss::Sss,
    /// The RA permissions of every connection, refreshed by the main loop for the SSS examples
    /// and the friendly fire detector immunity.
    pub(crate) sss_permission_cache: HashMap<ConnectionId, u64>,
    /// `FriendlyFireHandler` of every player and the `ff_detector_*` settings.
    pub(crate) friendly_fire: crate::friendly_fire::FriendlyFire,
    /// The detector actions waiting for the main loop.
    pub(crate) friendly_fire_triggers: Vec<crate::friendly_fire::Trigger>,
    /// `Footprint.LogUserID` and `IpAddress` of every connection for the detector's bans.
    /// The identities of players who already left, by net id (`Footprint` keeps them).
    candy: scp330::State,
    cold: HashMap<ConnectionId, scp244::Cold>,
    fog_layout: crate::scp244::transfer::Layout,
    generators: crate::generators::Generators,
    pub(crate) medicines: crate::medicines::Medicines,
    /// `Scp1576Item`: the headset use, its transmission and the validated receivers.
    scp1576: crate::scp1576::Scp1576,
    pub(crate) scp268: crate::scp268::Scp268,
    pub(crate) effects: Effects,
    pub(crate) hume_shield: crate::hume_shield::HumanHumeShield,
    /// Private SCP shield timing caches, separate from the public effect owners.
    pub(crate) shields: crate::resources::ShieldResources,
    pub(crate) scp1853: crate::scp1853::Scp1853s,
    pub(crate) grenades: Grenades,
    /// `Scp018Projectile._damagedPlayersSinceLastBounce`, keyed by projectile net id.
    pub(crate) scp018_damaged: HashMap<u32, std::collections::HashSet<ConnectionId>>,
    /// The cola state: conflict explosions on their timers and the previous tick positions.
    cola: cola::Colas,
    pub(crate) spectating: spectating::Spectating,
    pub(crate) disarming: crate::disarming::Disarming,
    voice: Voice,
    /// SCP-173's prefab data, when roles.json has it; without it SCP-173 has no abilities.
    scp173_params: Option<Scp173Params>,
    scp173: HashMap<ConnectionId, Scp173>,
    /// SCP-049's prefab data, when roles.json has it; without it SCP-049 has no abilities.
    scp049_params: Option<crate::scp049::Scp049Params>,
    scp049: HashMap<ConnectionId, crate::scp049::Scp049>,
    /// SCP-049-2's prefab data, when roles.json has it; without it the zombie has no abilities.
    scp0492_params: Option<crate::scp0492::Scp0492Params>,
    scp0492: HashMap<ConnectionId, crate::scp0492::Scp0492>,
    /// SCP-096's prefab data, when roles.json has it; without it SCP-096 has no abilities.
    scp096_params: Option<crate::scp096::Scp096Params>,
    scp096: HashMap<ConnectionId, crate::scp096::Scp096>,
    /// `Scp096RageManager.HumeShieldBlocked`: the shield does not regenerate while enraged.
    scp096_shield_blocked: std::collections::HashSet<ConnectionId>,
    /// SCP-106's prefab data, when roles.json has it; without it SCP-106 has no abilities.
    scp106_params: Option<crate::scp106::Scp106Params>,
    scp106: HashMap<ConnectionId, crate::scp106::Scp106>,
    /// `Corroding.AttackerHub` by victim.
    corroding_attacker: HashMap<ConnectionId, Attacker>,
    /// `Scp1509Resurrected._lastSaveTime`: the 3 s damage-immunity window starts on enable.
    scp1509_save_at: HashMap<ConnectionId, f64>,
    /// SCP-939's prefab data, when roles.json has it; without it SCP-939 has no abilities.
    scp939_params: Option<crate::scp939::Scp939Params>,
    scp939: HashMap<ConnectionId, crate::scp939::Scp939>,
    /// The Amnestic Cloud Hazard prefab and the spawned cloud objects by owner.
    scp939_cloud_template: Option<ObjectTemplate>,
    scp939_cloud_ids: HashMap<ConnectionId, u32>,
    scp953_params: Option<crate::scp953::Scp953Params>,
    chaoscar_params: Option<crate::chaoscar::ChaosCarParams>,
    scp953: HashMap<ConnectionId, crate::scp953::Scp953>,
    scp953_prefab: Option<crate::scp953::physics::GrapplePrefab>,
    scp953_serial_clock: u16,
    scp953_simulators: std::collections::BTreeMap<u16, crate::scp953::physics::Simulator>,
    scp953_snapshot_receivers: HashMap<ConnectionId, u32>,
    /// Moved, not copied: an attacker death and its role change cannot enqueue twice.
    scp953_pending_gone: VecDeque<scp953::DepartedGrapple>,
    detached_scp939_clouds: Vec<(u32, crate::scp939::Cloud)>,
    /// The TantrumObj prefab and the spawned tantrums (`TantrumEnvironmentalHazard`).
    tantrum_template: Option<ObjectTemplate>,
    tantrums: Vec<tantrum::Tantrum>,
    /// The `PrismaticCloud` prefab and its spawned hazards (`Hazards.PrismaticCloud`).
    prismatic_cloud_template: Option<ObjectTemplate>,
    prismatic_clouds: Vec<PrismaticCloudState>,
    /// `SugarHigh._cachedMaxHealth`: the pre-candy maximum while the 200 point addition is
    /// decaying after the effect ends.
    sugar_high: HashMap<ConnectionId, f32>,
    /// SCP-049 indicator resyncs queued by a role change (sent on the next ability update).
    pending_scp049_actions: Vec<(ConnectionId, crate::scp049::Action)>,
    /// `Scp049ResurrectAbility.ResurrectedPlayers`, by connection (static in the game, cleared
    /// when the player becomes a human or Overwatch).
    resurrections: HashMap<ConnectionId, u32>,
    /// `CardiacArrest._attacker` by victim.
    cardiac_attacker: HashMap<ConnectionId, Attacker>,
    /// `ZombieRole._syncMaxHealth` / `_showConfirmationBox`, computed at the role spawn.
    zombie_health: HashMap<ConnectionId, (u16, bool)>,
    /// SCP-079's prefab data, the camera registry of the map and the per-player state.
    pub(crate) scp079_params: Option<crate::scp079::Params>,
    pub(crate) scp079_cameras: crate::scp079::Cameras,
    pub(crate) scp079: HashMap<ConnectionId, crate::scp079::Scp079>,
    /// `Scp079Recontainer` of the HCZ_079 room, when its data is extracted.
    pub(crate) scp079_recontainer: Option<crate::scp079::recontainer::Recontainer>,
    /// `HumanBlockingRewards._lastBlockTime` / `TeammateProtectionRewards._grantTargetCooldown`.
    pub(crate) scp079_last_block: f64,
    pub(crate) scp079_protection_cooldown: f64,
    /// `TeammateProtectionRewards.Teammates`: FPC SCPs and their recent attackers.
    pub(crate) scp079_teammates: HashMap<ConnectionId, crate::scp079::TrackedTeammate>,
    /// `HidStoppedReward._available` / `_microDamageCooldown`.
    pub(crate) scp079_hid_available: bool,
    pub(crate) scp079_hid_damage_cooldown: f64,
    /// The door states SCP-079's commands and update read (refreshed each frame from Doors).
    pub(crate) scp079_door_snapshot: HashMap<u32, crate::scp079::DoorViewRooms>,
    pub(crate) scp079_door_info: HashMap<u32, (u16, f32)>,
    pub(crate) scp079_door_forward: HashMap<u32, [f32; 3]>,
    /// Doors whose class accepts `ServerInteract` (BasicDoor subclasses).
    pub(crate) scp079_door_interactable: std::collections::HashSet<u32>,
    /// Player ids and net ids by connection (the session does not own the Players handles).
    pub(crate) scp079_player_ids: HashMap<ConnectionId, i32>,
    pub(crate) scp079_net_ids: HashMap<ConnectionId, u32>,
    /// `Scp079LostSignalHandler.ServerLoseSignal` requests (a Ghostlight shattered).
    pub(crate) scp079_pending_signal_loss: Vec<(ConnectionId, f64)>,
    /// SCP-3114's prefab data and per-connection state.
    pub(crate) scp3114_params: Option<crate::scp3114::Scp3114Params>,
    pub(crate) scp3114: HashMap<ConnectionId, crate::scp3114::Scp3114>,
    /// SCP-1507's prefab data and per-connection state (the flamingo roles).
    pub(crate) scp1507_params: Option<crate::scp1507::Scp1507Params>,
    pub(crate) scp1507: HashMap<ConnectionId, crate::scp1507::Scp1507>,
    /// The seasonal (holiday) NetworkBehaviours: the SCP-956 pinata and the SCP-559 cake.
    pub(crate) seasonal_objects: seasonal_objects::SeasonalObjects,
    /// The extracted `data/world/seasonal.json` (spawnables, room spawnpoints).
    pub(crate) seasonal: crate::seasonal::SeasonalData,
    /// The breakable doors the pinata picks its spawn door from, once per round.
    pub(crate) pinata_doors: Vec<seasonal_objects::PinataDoor>,
    /// The tape-triggered flamingo spawner and per-ragdoll revival progress.
    pub(crate) flamingo_spawner: scp1507::FlamingoSpawner,
    pub(crate) flamingo_revival: HashMap<u32, f32>,
    /// `Scp3114InitialRagdollSpawner._ragdollsSpawned`, reset each round.
    pub(crate) scp3114_initial_ragdolls_done: bool,
    /// SCP-3114 actions queued by `on_disconnected` (no world/server there).
    pub(crate) pending_scp3114_actions: Vec<(ConnectionId, crate::scp3114::Action)>,
    /// Ragdolls destroyed by cleanup; the wearers are revealed on the next update.
    pub(crate) pending_scp3114_ragdoll_removals: Vec<u32>,
    /// `Scp3114History.RoundOverallHistory`: what `scp3114history` prints.
    pub(crate) scp3114_history: crate::scp3114_history::Scp3114History,
    /// Actions of SCP-173s waiting for the next update (a player left while observing).
    pending_actions: Vec<(ConnectionId, Action)>,
    /// Recent first-person positions and the movable frame of each sample.
    history: HashMap<ConnectionId, VecDeque<PositionSample>>,
    locomotion_poses: crate::hitboxes::locomotion::LocomotionPoses,
    hitbox_motion: HashMap<ConnectionId, hitreg::HitboxMotion>,
    /// `AspectRatioSync.XScreenEdge`.
    x_screen_edges: HashMap<ConnectionId, f32>,
    /// `NicknameSync.MyNick`.
    pub(crate) nicknames: HashMap<ConnectionId, String>,
    /// Player metadata with its own disconnect lifecycle.
    pub(crate) player_meta: crate::resources::PlayerIdentityResources,
    /// `FpcScaleController.SyncedValues`: the scale of each player it was changed for.
    pub(crate) scales: HashMap<ConnectionId, Vec3>,
    /// `Scp1344NetworkHandler.AlreadySyncedJoinNetIds`.
    scp1344_synced: std::collections::HashSet<u32>,
    scp1344: scp1344::State,
    /// `AdminFlagsStat.Flags`.
    admin_flags: HashMap<ConnectionId, u8>,
    /// `VoiceChatMutes.Flags`.
    mute_flags: HashMap<ConnectionId, u8>,
    /// `FpcNoclip.PermittedPlayers`.
    noclip_permitted: std::collections::HashSet<ConnectionId>,
    /// `QueryProcessor.GameplayData`, mirrored so the role sync can obfuscate `Overwatch`
    /// without the admin state.
    gameplay_data: std::collections::HashSet<ConnectionId>,
    pub(crate) ragdolls: Ragdolls,
    /// `BasicRagdoll` objects still spawned, with their `Info.CreationTime`.
    pub(crate) ragdolls_alive: Vec<(u32, f64)>,
    /// `RagdollManager.AllRagdolls` with the data the corpse abilities read.
    pub(crate) ragdoll_records: HashMap<u32, crate::damage::RagdollRecord>,
    /// The facility's collisions, when colliders.json is available.
    pub(crate) physics: Option<PhysicsWorld>,
    /// The OH-58D animator driving the chopper's dynamic collision body.
    chopper: Option<crate::chopper::Chopper>,
    /// Door collision states last applied to the physics world.
    door_states: HashMap<u32, crate::doors::DoorPhysics>,
    /// The flap change last applied to each locker chamber's collision group.
    locker_states: HashMap<u32, LockerPhysicsChange>,
    /// The inner-door progress last applied to each elevator chamber's collision group.
    chamber_states: HashMap<u32, f32>,
    /// Queued door operations from firearm/throwable/special-weapon ticks.
    pub(crate) pending_door_ops: Vec<crate::doors::DoorOp>,
    /// `PryableDoor` snapshots for SCP-096. `Session` never owns `Doors`: the gameplay frame
    /// refreshes this before movement, and a pry command validates against the snapshot.
    pry_gates: HashMap<(u32, usize), crate::doors::PryableGate>,
    /// Damageable doors by net id, with the world position of their object (`ExplodeDoor`
    /// measures the distance to `DoorVariant.transform.position`).
    pub(crate) door_targets: HashMap<u32, [f32; 3]>,
    /// Death screens for the spectator spawn data a player gets next.
    /// Health of living players.
    pub(crate) health: HashMap<ConnectionId, Health>,
    pub(crate) elevators: Elevators,
    pub(crate) lockers: Lockers,
    locker_waypoints: std::collections::BTreeMap<(u32, usize), ActiveLockerWaypoint>,
    locker_waypoint_ids: HashMap<(u32, usize), u8>,
    /// The scene's `DecontaminationController`, when its phases are extracted.
    decontamination: Option<crate::decontamination::Decontamination>,
    /// Controller events waiting for the players' side of `update`.
    decontamination_events: Vec<crate::decontamination::Event>,
    /// When `KillPlayers` next checks zones.
    decontamination_check: f64,
    pub(crate) warhead: Option<crate::warhead::Warhead>,
    warhead_panels: crate::warhead::Panels,
    warhead_events: Vec<crate::warhead::Event>,
    /// The facility's rooms by grid cell, and each player's last known zone.
    pub(crate) rooms: crate::zones::Rooms,
    /// The spawned connectors (`RoomCullingConnection` poses) of the pocket exit finder.
    pub(crate) connector_poses: Vec<crate::pocket_exit::ConnectorPose>,
    /// Whether `Timed173PryableDoor` has opened this round.
    timed_173_done: bool,
    /// `LockdownCommand`'s pending timed unlock: the zone filter and the time.
    lockdown_unlock: Option<(Option<i32>, f64)>,
    /// Players who still need the firearm state of everyone (`ServerOnPlayerConnected`).
    pending_firearm_sync: Vec<ConnectionId>,
}

struct RoundSummary {
    net_id: u32,
    template: ObjectTemplate,
    end: RoundEnd,
}

/// Something worth logging.
pub type Log = String;

impl Session {
    pub fn new(
        config: SessionConfig,
        schema: Arc<Schema>,
        spawnpoints: RoleSpawnpoints,
        waypoints: Waypoints,
        round_start: Option<(u32, ObjectTemplate)>,
        reserved_max_players: usize,
    ) -> Self {
        let round = Round::new(config.lobby_waiting_time, reserved_max_players);
        let friendly_fire = crate::friendly_fire::FriendlyFire::new(config.ff_detector.clone());
        let mut roles = HashMap::new();
        roles.insert(HOST_CONNECTION, PlayerRole::default());
        let mut unit_names = UnitNames::default();
        unit_names.add(&mut rand::thread_rng());
        Self {
            facility: Default::default(),
            windows: Default::default(),
            teslas: Default::default(),
            scp914: None,
            scp914_recipes: crate::scp914::Recipes::default(),
            pocket_dimension: Default::default(),
            intercom: None,
            workstations: workstations::Workstations::default(),
            deadman: crate::deadman::DeadmanSwitch::new(config.dms_activation_time),
            config,
            round,
            network: crate::resources::NetworkIds::new(),
            lifecycle: {
                let mut lifecycle = crate::resources::ResourceLifecycle::default();
                // The ledger must be authoritative in release builds too.
                lifecycle.record(crate::resources::LifecycleEvent::SessionCreated);
                lifecycle
            },
            world_id: crate::resources::next_world_id(),
            drawable_lines: crate::drawable_lines::DrawableLines::default(),
            display_canvases: Default::default(),
            config_synchronizer: None,
            waypoints,
            schema: schema.clone(),
            assigner: RoleAssigner::default(),
            spawnpoints,
            round_start,
            summary: None,
            restart_requested: false,
            waves: Waves::default(),
            unit_names,
            cassie: Default::default(),
            previous_wave: HashMap::new(),
            scp_damage_steps: HashMap::new(),
            roles,
            dummy_followers: HashMap::new(),
            dummy_keys: HashMap::new(),
            dummy_key_registrations: HashSet::new(),
            dummy_role_keys: HashMap::new(),
            dummy_role_key_registrations: HashSet::new(),
            visualized_colliders: HashMap::new(),
            dummy_spawned_this_round: false,
            role_started_at: HashMap::new(),
            pit_contacts: HashMap::new(),
            role_trace: crate::role_trace::RoleTrace::default(),
            active_wave: None,
            trace_note: "none",
            order: vec![HOST_CONNECTION],
            pending_pack: Vec::new(),
            started_at: None,
            reserve_last_sent: HashMap::new(),
            preferences: HashMap::new(),
            scps_overflowing: false,
            scp_shield_overflow_bonus: 0.0,
            pending_stats: Vec::new(),
            fpc: HashMap::new(),
            motors: HashMap::new(),
            motor_trace_last: HashMap::new(),
            gravities: HashMap::new(),
            sent: HashMap::new(),
            last_update: None,
            simulation_now: 0.0,
            runtime: crate::resources::RuntimeScratch::default(),
            inventories: None,
            searches: crate::pickups::Searches::with_schema(schema.clone()),
            admin_toys: crate::admin_toys::AdminToys::with_schema(schema),
            sss: sss::Sss::default(),
            sss_permission_cache: HashMap::new(),
            friendly_fire,
            friendly_fire_triggers: Vec::new(),
            candy: Default::default(),
            cold: HashMap::new(),
            fog_layout: Default::default(),
            generators: crate::generators::Generators::default(),
            medicines: Default::default(),
            scp1576: Default::default(),
            scp268: Default::default(),
            effects: Effects::default(),
            hume_shield: Default::default(),
            shields: crate::resources::ShieldResources::default(),
            scp1853: Default::default(),
            grenades: Grenades::default(),
            scp018_damaged: HashMap::new(),
            cola: cola::Colas::default(),
            spectating: Default::default(),
            disarming: Default::default(),
            voice: Voice::default(),
            scp173_params: None,
            scp173: HashMap::new(),
            scp049_params: None,
            scp049: HashMap::new(),
            scp0492_params: None,
            scp0492: HashMap::new(),
            scp096_params: None,
            scp096: HashMap::new(),
            scp096_shield_blocked: std::collections::HashSet::new(),
            scp106_params: None,
            scp106: HashMap::new(),
            corroding_attacker: HashMap::new(),
            scp1509_save_at: HashMap::new(),
            scp939_params: None,
            scp939: HashMap::new(),
            scp939_cloud_template: None,
            scp939_cloud_ids: HashMap::new(),
            detached_scp939_clouds: Vec::new(),
            scp953_params: None,
            chaoscar_params: None,
            scp953: HashMap::new(),
            scp953_prefab: None,
            scp953_serial_clock: 0,
            scp953_simulators: Default::default(),
            scp953_snapshot_receivers: HashMap::new(),
            scp953_pending_gone: VecDeque::new(),
            tantrum_template: None,
            tantrums: Vec::new(),
            prismatic_cloud_template: None,
            prismatic_clouds: Vec::new(),
            sugar_high: HashMap::new(),
            pending_scp049_actions: Vec::new(),
            resurrections: HashMap::new(),
            cardiac_attacker: HashMap::new(),
            zombie_health: HashMap::new(),
            scp079_params: None,
            scp079_cameras: Default::default(),
            scp079: HashMap::new(),
            scp079_recontainer: None,
            scp079_last_block: f64::NEG_INFINITY,
            scp079_protection_cooldown: f64::NEG_INFINITY,
            scp079_teammates: HashMap::new(),
            scp079_hid_available: false,
            scp079_hid_damage_cooldown: f64::NEG_INFINITY,
            scp079_door_snapshot: HashMap::new(),
            scp079_door_info: HashMap::new(),
            scp079_door_forward: HashMap::new(),
            scp079_door_interactable: Default::default(),
            scp079_player_ids: HashMap::new(),
            scp079_net_ids: HashMap::new(),
            scp079_pending_signal_loss: Vec::new(),
            scp3114_params: None,
            scp3114: HashMap::new(),
            scp1507_params: None,
            scp1507: HashMap::new(),
            flamingo_spawner: scp1507::FlamingoSpawner::default(),
            flamingo_revival: HashMap::new(),
            seasonal_objects: seasonal_objects::SeasonalObjects::default(),
            seasonal: crate::seasonal::SeasonalData::default(),
            pinata_doors: Vec::new(),
            scp3114_initial_ragdolls_done: false,
            pending_scp3114_actions: Vec::new(),
            pending_scp3114_ragdoll_removals: Vec::new(),
            scp3114_history: Default::default(),
            pending_actions: Vec::new(),
            history: HashMap::new(),
            locomotion_poses: Default::default(),
            hitbox_motion: HashMap::new(),
            x_screen_edges: HashMap::new(),
            player_meta: crate::resources::PlayerIdentityResources::default(),
            nicknames: HashMap::new(),
            scales: HashMap::new(),
            scp1344_synced: std::collections::HashSet::new(),
            scp1344: Default::default(),
            admin_flags: HashMap::new(),
            mute_flags: HashMap::new(),
            noclip_permitted: Default::default(),
            gameplay_data: Default::default(),
            ragdolls: Ragdolls::default(),
            ragdolls_alive: Vec::new(),
            ragdoll_records: HashMap::new(),
            physics: None,
            chopper: None,
            door_states: HashMap::new(),
            locker_states: HashMap::new(),
            chamber_states: HashMap::new(),
            pending_door_ops: Vec::new(),
            pry_gates: HashMap::new(),
            door_targets: HashMap::new(),
            health: HashMap::new(),
            elevators: Elevators::default(),
            decontamination: None,
            decontamination_events: Vec::new(),
            decontamination_check: 0.0,
            warhead: None,
            warhead_panels: Default::default(),
            warhead_events: Vec::new(),
            rooms: crate::zones::Rooms::default(),
            connector_poses: Vec::new(),
            lockers: Lockers::default(),
            locker_waypoints: Default::default(),
            locker_waypoint_ids: HashMap::new(),
            timed_173_done: false,
            lockdown_unlock: None,
            pending_firearm_sync: Vec::new(),
        }
    }

    /// Disjoint mutable projections of one authoritative world. This is the
    /// only API that hands out several resource groups at once; no field is
    /// borrowed twice and nothing is copied.
    pub fn resources_mut(&mut self) -> crate::resources::SessionViews<'_> {
        use crate::resources as r;
        let Self {
            roles,
            health,
            player_meta,
            inventories,
            searches,
            medicines,
            physics,
            waypoints,
            pending_door_ops,
            scp173,
            scp079,
            grenades,
            facility,
            elevators,
            rooms,
            round,
            waves,
            cassie,
            effects,
            hume_shield,
            shields,
            network,
            sent,
            reserve_last_sent,
            runtime,
            simulation_now,
            lifecycle,
            ..
        } = self;
        r::SessionViews {
            player: r::PlayerResources {
                roles,
                health,
                identity: player_meta,
            },
            inventory: r::InventoryResources {
                inventories,
                searches,
                medicines,
            },
            physics: r::PhysicsResources {
                physics,
                waypoints,
                pending_door_ops,
            },
            scp: r::ScpResources {
                scp173,
                scp079,
                grenades,
            },
            facility: r::FacilityResources {
                facility,
                elevators,
                rooms,
            },
            round: r::RoundResources {
                round,
                waves,
                cassie,
            },
            effect: r::EffectResources {
                effects,
                hume_shield,
                shields,
            },
            network: r::NetworkResources {
                ids: &*network,
                sent,
                reserve_last_sent,
            },
            runtime: r::RuntimeResources {
                scratch: runtime,
                simulation_now,
                lifecycle: &*lifecycle,
            },
        }
    }

    /// Read-only lifecycle ledger for diagnostics and prepared-work epochs.
    pub fn resource_lifecycle(&self) -> &crate::resources::ResourceLifecycle {
        &self.lifecycle
    }

    /// Marks the final lifecycle transition. The integrator calls this once
    /// when the runtime stops before dropping the session; it returns `false`
    /// if a transition is already in progress.
    pub fn note_shutdown(&mut self) -> bool {
        self.lifecycle
            .record(crate::resources::LifecycleEvent::Shutdown)
    }

    /// Marks that a restart request was accepted but the new world is not built
    /// yet. Cached plans are invalidated immediately; the round generation is
    /// advanced only after [`Self::note_round_restarted`].
    pub fn note_round_restart_requested(&mut self) -> bool {
        self.lifecycle
            .record(crate::resources::LifecycleEvent::RoundRestartRequested)
    }

    /// Marks a successfully rebuilt world. Must be called by the integrator
    /// after the replacement `Session` is ready, before any prepared work is
    /// accepted for the new round.
    pub fn note_round_restarted(&mut self) -> bool {
        self.lifecycle
            .record(crate::resources::LifecycleEvent::RoundRestarted)
    }

    /// Identity of this world instance; never reused during the process.
    pub fn world_id(&self) -> u64 {
        self.world_id
    }

    /// Carries monotonic lifecycle epochs into the `Session` built for the
    /// next round. The world id is deliberately *not* inherited: the rebuilt
    /// scene is a different instance.
    pub fn carry_resource_lifecycle(&mut self, previous: &Self) {
        self.lifecycle.inherit(&previous.lifecycle);
    }

    /// Captures the full validity stamp for prepared work. `player` is the
    /// connection whose identity/role the task reads, `object` is an optional
    /// net id, and `input_epoch` is supplied by the system that produced the
    /// input snapshot.
    pub fn work_epoch(
        &self,
        player: Option<sl_net::ConnectionId>,
        object: Option<u32>,
        input_epoch: u64,
    ) -> crate::resources::WorkEpoch {
        crate::resources::WorkEpoch {
            world_id: self.world_id,
            generation: self.lifecycle.generation(),
            plan_revision: self.lifecycle.plan_revision(),
            player_epoch: player
                .and_then(|conn| self.player_meta.incarnation(conn))
                .unwrap_or(0),
            object_epoch: object.unwrap_or(0) as u64,
            input_epoch,
        }
    }

    /// Validates a prepared result against the current epoch. Returns the
    /// payload only when every component still matches; otherwise the caller
    /// should count a rejected result and drop it.
    pub fn accept_work<T>(
        &self,
        work: crate::resources::PreparedWork<T>,
        current: crate::resources::WorkEpoch,
    ) -> Option<T> {
        // The world/round/plan components are owned by the session and must
        // not be supplied by the caller: a stale result cannot be rescued by
        // passing a stale "current" stamp.
        let session_current = current.world_id == self.world_id
            && current.generation == self.lifecycle.generation()
            && current.plan_revision == self.lifecycle.plan_revision();
        if session_current && work.epoch().matches(current) {
            Some(work.into_payload())
        } else {
            None
        }
    }

    /// Enables SCP-173's abilities.
    pub fn set_scp173(&mut self, params: Scp173Params) {
        self.scp173_params = Some(params);
    }

    /// `StareCommand.PeanutStare`: `Scp173ObserversTracker.SimulatedStare`.
    pub fn scp173_set_simulated_stare(&mut self, conn: ConnectionId, duration: f32) -> bool {
        let now = self.simulation_now;
        match self.scp173.get_mut(&conn) {
            Some(s) => {
                s.set_simulated_stare(duration, now);
                true
            }
            None => false,
        }
    }

    /// `StareCommand.ZombieStare`: `ZombieBloodlustAbility.SimulatedStare`.
    pub fn scp0492_set_simulated_stare(&mut self, conn: ConnectionId, duration: f32) -> bool {
        let now = self.simulation_now;
        match self.scp0492.get_mut(&conn) {
            Some(s) => {
                s.set_simulated_stare(duration, now);
                true
            }
            None => false,
        }
    }

    /// Enables SCP-049's abilities.
    pub fn set_scp049(&mut self, params: crate::scp049::Scp049Params) {
        self.scp049_params = Some(params);
    }

    /// Enables SCP-049-2's abilities.
    pub fn set_scp0492(&mut self, params: crate::scp0492::Scp0492Params) {
        self.scp0492_params = Some(params);
    }

    /// Enables SCP-096's abilities.
    pub fn set_scp096(&mut self, params: crate::scp096::Scp096Params) {
        self.scp096_params = Some(params);
    }

    /// Enables SCP-106's abilities.
    pub fn set_scp106(&mut self, params: crate::scp106::Scp106Params) {
        self.scp106_params = Some(params);
    }

    /// `pd_exit_count`: how many Pocket Dimension teleports let a captive out.
    pub fn set_pocket_exit_count(&mut self, count: usize) {
        self.pocket_dimension = crate::pocket_dimension::PocketDimension::new(count);
    }

    /// Load the grapple rig alongside the other extracted role data.
    pub fn load_scp953_rig(&mut self, path: &std::path::Path) -> std::io::Result<()> {
        self.scp953_prefab = Some(serde_json::from_slice(&std::fs::read(path)?)?);
        Ok(())
    }

    /// Enables SCP-953's abilities.
    pub fn set_scp953(&mut self, params: crate::scp953::Scp953Params) {
        self.scp953_params = Some(params);
        // Valid registry data: SCP-953 may enter the round-start pool. Without
        // this call (missing/broken `disguises.json`) it stays excluded.
        self.assigner.set_scp953_available(true);
    }

    /// Whether SCP-953's abilities were initialized from valid extracted data.
    pub fn scp953_available(&self) -> bool {
        self.scp953_params.is_some()
    }

    /// Enables the ChaosCar frame relay (`ChaosCarSynchronizer` indices).
    pub fn set_chaoscar(&mut self, params: crate::chaoscar::ChaosCarParams) {
        self.chaoscar_params = Some(params);
    }

    /// Whether the ChaosCar relay was initialized from valid extracted data.
    pub fn chaoscar_available(&self) -> bool {
        self.chaoscar_params.is_some()
    }

    pub fn set_scp939(&mut self, params: crate::scp939::Scp939Params) {
        self.scp939_params = Some(params);
    }

    /// The Amnestic Cloud Hazard prefab.
    pub fn set_scp939_cloud_template(&mut self, template: ObjectTemplate) {
        self.scp939_cloud_template = Some(template);
    }

    /// Enables SCP-079's abilities with the map's camera registry.
    pub fn set_scp079(&mut self, params: crate::scp079::Params, cameras: crate::scp079::Cameras) {
        self.scp079_params = Some(params);
        self.scp079_cameras = cameras;
    }

    /// `Scp079Recontainer.Start`: the containment gates close and lock.
    pub fn set_scp079_recontainer(
        &mut self,
        recontainer: crate::scp079::recontainer::Recontainer,
        world: &mut World,
        doors: &mut Doors,
    ) {
        for action in recontainer.initial() {
            if let crate::scp079::recontainer::Action::Gates { open, locked } = action {
                for &door in &recontainer.gates {
                    doors.set_open(world, door, open);
                    doors.change_lock(world, door, lock::SPECIAL_DOOR_FEATURE, locked);
                }
            }
        }
        self.scp079_recontainer = Some(recontainer);
    }

    /// Enables collision checks. Toys spawned before the collision world arrived get their
    /// bodies now (their poses resolve against `world`).
    pub fn set_physics(&mut self, mut physics: PhysicsWorld, world: &World) {
        self.windows.sync_physics(&mut physics);
        if let Some(sim) = physics.dynamics_mut() {
            for (id, _, center, size) in self.elevators.chamber_waypoints() {
                sim.set_chamber_waypoint(id, center, size);
            }
        }
        self.admin_toys.attach_physics(&mut physics, world);
        self.chamber_states.clear();
        self.locker_states.clear();
        self.lockers.refresh_physics();
        if let Some(chopper) = self.chopper.as_mut() {
            chopper.attach(&physics);
        }
        self.physics = Some(physics);
        self.pit_contacts.clear();
        self.pose_chambers();
        self.sync_chopper_physics(0.0);
    }

    /// Installs the extracted OH-58D animation. Called when `chopper.json` arrives with the
    /// collision world; a late-joining round starts at the controller's default `Startup` pose.
    pub fn set_chopper(&mut self, file: crate::chopper::ChopperFile) {
        let mut animator = crate::chopper::Chopper::new(file);
        if let Some(physics) = self.physics.as_ref() {
            animator.attach(physics);
        }
        self.chopper = Some(animator);
        self.sync_chopper_physics(0.0);
    }

    /// Drives the chopper's body and `Colliders` activation from the same clock as the gameplay
    /// frame. Called before the movement sweeps, so players cannot walk through a capsule the
    /// client has already switched off (or be blocked by one it has switched on again).
    fn sync_chopper_physics(&mut self, dt: f32) {
        let Some(chopper) = self.chopper.as_mut() else {
            return;
        };
        if chopper.bodies().is_empty()
            && let Some(physics) = self.physics.as_ref()
        {
            chopper.attach(physics);
        }
        let poses = chopper.tick(dt);
        let active = chopper.is_active();
        let state = chopper.state();
        let bodies = chopper.bodies().len();
        let Some(physics) = self.physics.as_mut() else {
            return;
        };
        for (id, position, rotation) in poses {
            physics.set_body_pose(id, position, rotation);
        }
        physics.set_group_enabled(crate::chopper::CHOPPER_GROUP, active);
        if chopper_trace() {
            // The room index is not necessarily 0, so ask the animator which body it drives.
            let pose = chopper
                .bodies()
                .first()
                .and_then(|body| physics.body_pose(body.id));
            eprintln!(
                "chopper trace state={state} active={active} bodies={bodies} first_body={pose:?}"
            );
        }
    }

    /// The chambers' collision bodies follow the chambers.
    fn pose_chambers(&mut self) {
        let Some(physics) = &mut self.physics else {
            self.elevators.take_relocations().for_each(drop);
            return;
        };
        for change in self.elevators.take_relocations() {
            if let Some(dynamics) = physics.dynamics_mut() {
                dynamics.relocate_chamber(change.net_id, change.offset);
            }
        }
        for chamber in self.elevators.chamber_frames() {
            physics.set_body_pose(chamber.net_id, chamber.position, chamber.rotation);
            // `ElevatorSquish.Update`: the trigger is enabled on arrival at level zero.
            physics.set_group_enabled(
                crate::collision::elevator_pit_group(chamber.net_id),
                chamber.destination == 0
                    && chamber.sequence == crate::elevators::Sequence::Arriving,
            );
        }
        // The body is at this frame's pose first: a chamber leaf's collider is local to it, so
        // applying the animation after the move keeps the query and Rapier worlds in step.
        for (net_id, progress) in self.elevators.chamber_door_states() {
            if self.chamber_states.insert(net_id, progress) == Some(progress) {
                continue;
            }
            physics.set_group_progress(net_id, progress);
            if elevator_trace() {
                for (index, position, rotation, path) in physics.group_panel_poses(net_id) {
                    eprintln!(
                        "elevator trace inner door chamber={net_id} progress={progress:.3} collider={index} pos={position:?} rotation={rotation:?} path={path}"
                    );
                }
            }
        }
        if let Some(dynamics) = physics.dynamics() {
            Self::sample_chambers(&self.elevators, dynamics, &mut self.waypoints);
        }
    }

    /// `FirstPersonMovementModule.OnWaypointMoved`: carry the continuous server position in
    /// the chamber's frame before running the motor and its collision sweeps. Membership is
    /// the server's last accepted waypoint, never the untrusted client target.
    fn move_elevator_passengers(&mut self, before: &[ChamberFrame]) {
        for (old, new) in before.iter().zip(self.elevators.chamber_frames()) {
            let changed = old.position != new.position || old.rotation != new.rotation;
            if elevator_trace() && (changed || old.sequence != new.sequence) {
                eprintln!(
                    "elevator trace group={} chamber={} waypoint={} sequence={:?}->{:?} \
                     destination={} from={:?} to={:?} delta={:?}",
                    new.group,
                    new.net_id,
                    new.waypoint,
                    old.sequence,
                    new.sequence,
                    new.destination,
                    old.position,
                    new.position,
                    sub(new.position, old.position),
                );
            }
            if !changed {
                continue;
            }
            let delta_rotation =
                crate::geometry::multiply(new.rotation, crate::geometry::conjugate(old.rotation));
            let transform = |position| {
                add(
                    new.position,
                    crate::geometry::rotate(delta_rotation, sub(position, old.position)),
                )
            };
            // The original MovementTracer stores RelativePosition. Its samples inside a
            // movable waypoint follow that waypoint even after the player has stepped out.
            // Rebase only those samples: the shaft transfer must not become player velocity
            // or a facility-wide lag-compensation bounding box.
            rebase_chamber_history(&mut self.history, old.waypoint, transform);
            for (&conn, fpc) in &self.fpc {
                if fpc.position.waypoint != old.waypoint {
                    continue;
                }
                let Some(role) = self.roles.get_mut(&conn) else {
                    continue;
                };
                let previous = role.position;
                let position = transform(previous);
                role.position = position;
                if elevator_trace() {
                    eprintln!(
                        "elevator trace group={} chamber={} passenger={} from={previous:?} \
                         to={position:?} delta={:?}",
                        new.group,
                        new.net_id,
                        conn,
                        sub(position, previous),
                    );
                }
            }
        }
    }

    fn sample_chambers(
        elevators: &Elevators,
        dynamics: &sl_physics::dynamics::Dynamics,
        waypoints: &mut Waypoints,
    ) {
        for (id, waypoint, _, _) in elevators.chamber_waypoints() {
            if let Some(motion) = dynamics.chamber_motion(id) {
                waypoints.set_physics_sample(waypoint, motion);
            }
        }
    }

    pub fn physics(&self) -> Option<&PhysicsWorld> {
        self.physics.as_ref()
    }

    pub fn physics_events(&self) -> &crate::physics_events::PhysicsEvents {
        &self.runtime.physics_events
    }

    /// The live owner sets this once per frame when adaptive Rapier is enabled.
    pub fn set_pickup_physics_deadline(&mut self, deadline: std::time::Instant) {
        self.runtime.pickup_physics_deadline = Some(deadline);
    }

    fn update_pickup_dynamics(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        simulation_dt: f64,
    ) {
        let deadline = self.runtime.pickup_physics_deadline.take();
        let Some(dynamics) = self.physics.as_mut().and_then(PhysicsWorld::dynamics_mut) else {
            return;
        };
        self.searches.sync_bodies(dynamics, world, &self.waypoints);
        if let Some(deadline) = deadline {
            dynamics.set_physics_cpu_budget(
                deadline.saturating_duration_since(std::time::Instant::now()),
            );
        } else {
            dynamics.clear_physics_cpu_budget();
        }
        dynamics.advance_with_contacts(
            simulation_dt,
            &mut self.runtime.physics_updates,
            &mut self.runtime.pickup_contact_scratch,
        );
        for contact in self.runtime.pickup_contact_scratch.drain(..) {
            if let Some(item_type) = self.searches.pickup_item(contact.net_id) {
                self.runtime.physics_events.pickup_contacts.push(
                    crate::physics_events::PickupContactEvent {
                        item_type,
                        network_time: now,
                        simulation_time: self.simulation_now - contact.seconds_before_update,
                        contact,
                    },
                );
            }
        }
        Self::sample_chambers(&self.elevators, dynamics, &mut self.waypoints);
        for (id, motion) in self.runtime.physics_updates.drain(..) {
            if let Some(serial) =
                self.searches
                    .sync_motion(id, motion, &self.waypoints, world, server, now)
            {
                Self::retire_pickup_state(
                    &mut self.inventories,
                    &mut self.lockers,
                    &mut self.pocket_dimension,
                    id,
                    serial,
                );
            }
        }
        self.searches.remove_bodies(dynamics);
    }

    /// Door panels block while their door is closed: (door net id, open).
    pub fn sync_doors(&mut self, states: impl IntoIterator<Item = (u32, bool)>) {
        let Some(physics) = &mut self.physics else {
            return;
        };
        for (net_id, open) in states {
            let state = crate::doors::DoorPhysics {
                enabled: true,
                trigger: false,
                progress: if open { 1.0 } else { 0.0 },
            };
            if self.door_states.insert(net_id, state) != Some(state) {
                physics.set_group_enabled(net_id, !open);
                physics.set_group_progress(net_id, state.progress);
            }
        }
    }

    /// Applies changed locker flaps to the query world and the rigid-body map (pickups
    /// collide with the flap where it is now).
    /// Called on the same ticks as `sync_door_physics`.
    pub fn sync_locker_physics(&mut self) {
        let Some(physics) = &mut self.physics else {
            return;
        };
        for (group, change) in self.lockers.take_physics_changes() {
            if self.locker_states.get(&group) == Some(&change) {
                continue;
            }
            match &change {
                LockerPhysicsChange::Linear(progress) => {
                    physics.set_group_progress(group, *progress)
                }
                LockerPhysicsChange::Native(motions) => {
                    if !physics.set_group_panel_affines(group, motions) {
                        // A failed apply must not suppress a later update for this group.
                        self.locker_states.remove(&group);
                        continue;
                    }
                }
            }
            if locker_trace(group) {
                let progress = match &change {
                    LockerPhysicsChange::Linear(progress) => Some(*progress),
                    LockerPhysicsChange::Native(_) => None,
                };
                for (index, position, rotation, path) in physics.group_panel_poses(group) {
                    eprintln!(
                        "physics trace locker group={group} progress={progress:?} collider={index} pos={position:?} rotation={rotation:?} path={path}"
                    );
                }
            }
            self.locker_states.insert(group, change);
        }
    }

    /// Installs the map's animated locker chambers; they are built before the collision world and
    /// need no net id (a chamber's colliders are grouped by `LockerPanelSet`). A new map resets
    /// any applied flap state.
    pub fn set_locker_panels(&mut self, panels: crate::lockers::LockerPanelSet) {
        self.lockers.set_panels(panels);
        self.locker_states.clear();
        self.lockers.refresh_physics();
    }

    /// Applies the doors' animation state to the collision world: panel progress, the closing
    /// trigger phase and destroyed-door disabling. Called every gameplay frame; only groups
    /// whose state changed touch the physics world.
    pub fn sync_door_physics(&mut self, world: &World, doors: &Doors) {
        self.pry_gates.clear();
        self.pry_gates.extend(
            doors
                .pryable_gates(world)
                .map(|gate| ((gate.net_id, usize::from(gate.component)), gate)),
        );
        let Some(physics) = &mut self.physics else {
            return;
        };
        let mut ids: Vec<u32> = doors.object_ids().collect();
        ids.sort_unstable();
        ids.dedup();
        let trace_id = door_trace_id();
        for net_id in ids {
            let state = doors.physics_state(world, net_id);
            if self.door_states.insert(net_id, state) == Some(state) {
                continue;
            }
            physics.set_group_enabled(net_id, state.enabled);
            physics.set_group_trigger(net_id, state.trigger);
            physics.set_group_progress(net_id, state.progress);
            let native = doors.native_panel_affines(net_id);
            if let Some(motions) = native {
                physics.set_group_panel_affines(net_id, &motions);
            }
            if door_trace() {
                eprintln!(
                    "door trace id={net_id} enabled={} trigger={} progress={:.3} panels={}",
                    state.enabled,
                    state.trigger,
                    state.progress,
                    physics.group_panel_count(net_id)
                );
            }
            // `SLRUSTED_DOOR_TRACE=<net-id>`: dump the panel colliders' world positions at each
            // progress change, to confirm they actually slide (and match the client animation).
            if trace_id == Some(net_id) {
                for (index, pos, path) in physics.group_panel_positions(net_id) {
                    eprintln!(
                        "door trace id={net_id} progress={:.3} collider={index} pos={pos:?} path={path}",
                        state.progress
                    );
                }
            }
        }
    }

    pub(crate) fn context(&self, now: f64) -> Context<'_> {
        Context {
            waypoints: &self.waypoints,
            collisions: self.physics.as_ref().map(Collisions::new),
            now,
        }
    }

    /// `Cleanup.CorpsesCommand`: destroys the `limit` newest ragdolls still spawned.
    pub fn cleanup_ragdolls(
        &mut self,
        limit: usize,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> usize {
        self.ragdolls_alive
            .retain(|(net_id, _)| world.get(*net_id).is_some());
        let mut alive = self.ragdolls_alive.clone();
        alive.sort_by(|a, b| b.1.total_cmp(&a.1));
        let targets: Vec<u32> = alive
            .into_iter()
            .take(limit)
            .map(|(net_id, _)| net_id)
            .collect();
        for &net_id in &targets {
            self.ragdolls_alive.retain(|(id, _)| *id != net_id);
            self.ragdolls.forget(net_id);
            self.pending_scp3114_ragdoll_removals.push(net_id);
            self.ragdoll_records.remove(&net_id);
            world.destroy(server, net_id, now);
        }
        targets.len()
    }

    /// `Cleanup.ItemsCommand`: destroys the spawned item pickups.
    pub fn cleanup_items(
        &mut self,
        limit: usize,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> usize {
        let inventories = &mut self.inventories;
        let lockers = &mut self.lockers;
        let pocket = &mut self.pocket_dimension;
        let count =
            self.searches
                .cleanup_items_retiring(limit, world, server, now, |id, serial| {
                    Self::retire_pickup_state(inventories, lockers, pocket, id, serial);
                });
        if let Some(dynamics) = self.physics.as_mut().and_then(PhysicsWorld::dynamics_mut) {
            self.searches.remove_bodies(dynamics);
        }
        count
    }

    fn retire_pickup_state(
        inventories: &mut Option<Inventories>,
        lockers: &mut crate::lockers::Lockers,
        pocket: &mut crate::pocket_dimension::PocketDimension,
        id: u32,
        serial: u16,
    ) {
        if let Some(inventories) = inventories {
            inventories.destroy_item_state(serial);
        }
        lockers.forget_pickup(id);
        pocket.remove_item(id);
    }

    /// Enables ragdolls.
    pub fn set_ragdolls(&mut self, ragdolls: Ragdolls) {
        self.ragdolls = ragdolls;
    }

    /// Test hook: the spawned amnestic cloud hazard's asset id, so tests can find its object.
    #[doc(hidden)]
    pub fn scp939_cloud_asset_for_test(&self) -> Option<u32> {
        self.scp939_cloud_template.as_ref().map(|t| t.asset_id)
    }

    /// Test hook: reproduce a role whose hume-shield curve could not be evaluated (the old
    /// raw-`m_Curve` roles.json), so the sentinel path is exercised. Not used by the game.
    #[doc(hidden)]
    pub fn break_hume_curve_for_test(&mut self, role: i8) {
        self.spawnpoints.clear_hume_curve(role);
        if let Some(stats) = self.spawnpoints.stats_mut(role as i32) {
            stats.hume_shield = None;
        }
    }

    /// Test hook: give a player the persistent 450/450 process left by SCP-021-J without
    /// consuming an item. Not used by the game.
    #[doc(hidden)]
    pub fn grant_evil_ahp_for_test(&mut self, conn: ConnectionId) -> bool {
        let Some(health) = self.health.get_mut(&conn) else {
            return false;
        };
        health.ahp.kill_all_processes();
        health.ahp.add_process(450.0, 450.0, 0.0, 1.0, 0.0, true);
        true
    }

    /// Test hook: the raw `CurrentAmount` of a player's first AHP process, before the synced
    /// `CurValue` is clamped to the process limit by `ServerUpdateProcesses`. Not used by the game.
    #[doc(hidden)]
    pub fn ahp_process_amount_for_test(&self, conn: ConnectionId) -> Option<f32> {
        self.health.get(&conn)?.ahp.process_amount_for_test(0)
    }

    /// Test hook: `StatusEffectBase.ServerSetState` by the effect's script name. Not used by the
    /// game.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn set_effect_state_for_test(
        &mut self,
        conn: ConnectionId,
        script: &str,
        intensity: u8,
        duration: f32,
        now: f64,
        players: &Players,
        world: &mut World,
    ) -> bool {
        let Some(effect) = Status::from_script(script) else {
            return false;
        };
        self.effects
            .set_state(conn, effect, intensity, duration, now, players, world);
        true
    }

    /// Test hook: the `StatusEffectBase.Intensity` of an effect, 0 when it is off.
    #[doc(hidden)]
    pub fn effect_intensity_for_test(&self, conn: ConnectionId, script: &str) -> u8 {
        Status::from_script(script).map_or(0, |effect| self.effects.intensity(conn, effect))
    }

    /// `NicknameSync.DisplayName` of a player, once known.
    pub fn set_nickname(&mut self, conn: ConnectionId, nickname: String) {
        self.nicknames.insert(conn, nickname);
        self.sync_card_owner(conn);
    }

    /// `NicknameSync.DisplayName`: the cleaned custom name, or `MyNick` when none is set.
    pub fn display_name(&self, conn: ConnectionId) -> Option<String> {
        self.player_meta
            .display_names
            .get(&conn)
            .and_then(|raw| Self::clean_display_name(raw))
            .or_else(|| self.nicknames.get(&conn).cloned())
    }

    /// Keeps `NametagDetail`'s `WriteNewItem` text (`KeycardDetailSynchronizer`) in step with
    /// the player's name and role; the payload is baked when a keycard is added to the inventory.
    fn sync_card_owner(&mut self, conn: ConnectionId) {
        let name = self.display_name(conn);
        let role = self
            .roles
            .get(&conn)
            .map_or(crate::roles::role::NONE, |r| r.role);
        if let Some(inventories) = &mut self.inventories {
            inventories.set_card_owner(conn, name, role);
        }
    }

    /// `NicknameSync.UpdateCustomName`: the cleaned display name, or `None` when the raw
    /// value is null or whitespace. Rich text is stripped, the result trimmed and cut to 48
    /// UTF-16 units, then the custom-name marker is appended.
    fn clean_display_name(raw: &str) -> Option<String> {
        if raw.trim().is_empty() {
            return None;
        }
        let stripped = raw.replace(['\n', '\r'], "");
        let sanitized = stripped.replace(['<', '>'], "");
        let sanitized = sanitized.replace("\\u003c", "").replace("\\u003e", "");
        let trimmed = sanitized.trim();
        let units: Vec<u16> = trimmed.encode_utf16().take(48).collect();
        let mut clean = String::from_utf16_lossy(&units);
        clean.push_str("<color=#855439>*</color>");
        Some(clean)
    }

    /// `NicknameSync.DisplayName` setter (`setname`): the raw value goes to `_displayName`
    /// (a SyncVar); `None` resets it. The cleaned name is what CombinedName shows.
    pub fn set_display_name(
        &mut self,
        conn: ConnectionId,
        name: Option<&str>,
        players: &Players,
        world: &mut World,
    ) {
        match name {
            Some(name) => {
                self.player_meta.display_names.insert(conn, name.to_owned());
            }
            None => {
                self.player_meta.display_names.remove(&conn);
            }
        }
        if let Some(handle) = players.get(conn)
            && let Some(object) = world.get_mut(handle.net_id)
        {
            let _ = players
                .factory
                .set(object, NICKNAME, "_displayName", json!(name));
        }
        self.sync_card_owner(conn);
    }

    /// `NicknameSync.CustomPlayerInfo` setter (`custominfo`): `_customPlayerInfoString`.
    pub fn set_custom_info(
        &mut self,
        conn: ConnectionId,
        info: Option<&str>,
        players: &Players,
        world: &mut World,
    ) {
        match info {
            Some(info) => {
                self.player_meta.custom_infos.insert(conn, info.to_owned());
            }
            None => {
                self.player_meta.custom_infos.remove(&conn);
            }
        }
        if let Some(handle) = players.get(conn)
            && let Some(object) = world.get_mut(handle.net_id)
        {
            let _ = players
                .factory
                .set(object, NICKNAME, "_customPlayerInfoString", json!(info));
        }
    }

    /// `NicknameSync.CombinedName`: the cleaned custom name plus ` (MyNick)`, or MyNick.
    pub fn combined_name(&self, conn: ConnectionId) -> String {
        let nick = self.nickname(conn).unwrap_or("(null)");
        match self
            .player_meta
            .display_names
            .get(&conn)
            .and_then(|raw| Self::clean_display_name(raw))
        {
            Some(clean) => format!("{clean} ({nick})"),
            None => nick.to_owned(),
        }
    }

    /// The message ids of `AutosyncMessage` and `AttachmentsSetupPreference`.
    pub fn autosync_id(&self) -> u16 {
        self.network.autosync_id
    }

    /// The message id of `ReserveAmmoSync.ReserveAmmoMessage`.
    pub fn reserve_ammo_message_id(&self) -> u16 {
        self.network.reserve_ammo_id
    }

    /// `(ammo type, reserve)` of every firearm the connection carries (`ReserveAmmoSync`).
    pub fn reserve_ammo_of(&self, conn: ConnectionId) -> Vec<(i32, u16)> {
        self.inventories.as_ref().map_or_else(Vec::new, |inv| {
            inv.reserve_ammo_entries()
                .into_iter()
                .filter(|(owner, _, _)| *owner == conn)
                .map(|(_, ammo_type, amount)| (ammo_type, amount))
                .collect()
        })
    }

    pub fn attachment_preference_id(&self) -> u16 {
        self.network.attachment_preference_id
    }

    /// An `AutosyncMessage` from a client (its items' subcomponents).
    pub fn on_autosync(&mut self, conn: ConnectionId, payload: &[u8], now: f64) -> bool {
        if self.scp953_grappled(conn) {
            return crate::firearms::read_autosync(payload).is_ok();
        }
        if self.has_severed_hands(conn) {
            return crate::firearms::read_autosync(payload).is_ok();
        }
        let ctx = self.firearm_owner_context(conn, now);
        match &mut self.inventories {
            Some(inv) => inv
                .on_autosync_with_context(conn, payload, &ctx, now)
                .is_ok(),
            None => true,
        }
    }

    /// `AttachmentsSetupPreference`.
    pub fn on_attachment_preference(&mut self, conn: ConnectionId, payload: &[u8]) -> bool {
        match &mut self.inventories {
            Some(inv) => inv.on_preference(conn, payload),
            None => true,
        }
    }

    /// Enables elevators (their chambers are spawned already).
    pub fn set_elevators(&mut self, elevators: Elevators) {
        self.elevators = elevators;
    }

    pub fn elevators(&self) -> &Elevators {
        &self.elevators
    }

    /// `ElevatorChamber.ServerSetDestination` of a group (`ElevatorSendCommand`).
    pub fn set_elevator_destination(
        &mut self,
        group: i32,
        level: usize,
        allow_queueing: bool,
        world: &mut World,
    ) {
        let schema = self.schema.clone();
        self.elevators
            .set_destination(&schema, world, group, level, allow_queueing);
    }

    /// `ElevatorChamber.DynamicAdminLock` setter (`ElevatorLockCommand`).
    pub fn set_elevator_dynamic_lock(
        &mut self,
        world: &mut World,
        doors: &mut crate::doors::Doors,
        group: i32,
        state: bool,
    ) {
        self.elevators.set_dynamic_lock(world, doors, group, state);
    }

    /// Whether a door interaction targets an elevator door or chamber.
    pub fn elevator_handles(&self, net_id: u32) -> bool {
        self.elevators.handles(net_id)
    }

    /// `StandardDistanceVerification`: a live first-person role and no general blocker.
    pub fn can_interact(&self, conn: ConnectionId) -> bool {
        self.roles.get(&conn).is_some_and(|r| r.is_alive())
            && self.fpc.contains_key(&conn)
            && (self.config.allow_disarmed_interaction || !self.is_disarmed(conn))
            && !self.has_severed_hands(conn)
            && !self
                .scp106
                .get(&conn)
                .is_some_and(|state| state.stalk_active)
    }

    pub fn elevator_interact(
        &mut self,
        conn: ConnectionId,
        net_id: u32,
        world: &mut World,
        doors: &Doors,
    ) -> bool {
        self.elevator_interact_with_collider(conn, net_id, None, None, world, doors)
    }

    /// Handle an elevator command and retain its collider ID for diagnostics.
    pub fn elevator_interact_with_collider(
        &mut self,
        conn: ConnectionId,
        net_id: u32,
        collider_id: Option<u8>,
        now: Option<f64>,
        world: &mut World,
        doors: &Doors,
    ) -> bool {
        static FILTER: std::sync::OnceLock<Option<ConnectionId>> = std::sync::OnceLock::new();
        let trace = crate::doors::interact_trace()
            && FILTER
                .get_or_init(|| {
                    std::env::var("SLRUSTED_INTERACT_TRACE_CONN")
                        .ok()?
                        .parse()
                        .ok()
                })
                .is_none_or(|selected| selected == conn);
        if !self.can_interact(conn) {
            if trace {
                let reason = if !self.roles.get(&conn).is_some_and(|role| role.is_alive()) {
                    "dead_or_missing_role"
                } else if !self.config.allow_disarmed_interaction && self.is_disarmed(conn) {
                    "disarmed"
                } else if self.has_severed_hands(conn) {
                    "severed_hands"
                } else {
                    "player_blocked"
                };
                eprintln!(
                    "interact trace: elevator conn={conn} target={net_id} collider={collider_id:?} reason={reason}"
                );
            }
            return false;
        }
        let Some(state) = self.roles.get(&conn).copied() else {
            return false;
        };
        if trace {
            let received = self.motors.get(&conn).and_then(|motor| motor.received());
            let client = received.map(|position| self.waypoints.world(&position));
            eprintln!(
                "interact trace: elevator conn={conn} target={net_id} collider={collider_id:?} server={:?} client={client:?} received={received:?}",
                state.position
            );
        }
        self.elevators.interact(
            &self.schema,
            world,
            doors,
            net_id,
            state.position,
            collider_id,
            now,
            trace,
        )
    }

    /// The frame update of the map's moving parts: elevator chambers, and SCP-173's gate opening
    /// 25 s into the round (`Timed173PryableDoor`). Returns something to log.
    pub fn update_map(&mut self, world: &mut World, doors: &mut Doors, now: f64) -> Option<Log> {
        self.update_map_inner(world, doors, now, None)
    }

    pub fn update_map_with_simulation(
        &mut self,
        world: &mut World,
        doors: &mut Doors,
        now: f64,
        dt: f32,
    ) -> Option<Log> {
        self.update_map_inner(world, doors, now, Some(dt))
    }

    fn update_map_inner(
        &mut self,
        world: &mut World,
        doors: &mut Doors,
        now: f64,
        dt: Option<f32>,
    ) -> Option<Log> {
        // Drops received before the map update belong to the current waypoint. Bind them before
        // the chamber can switch shafts so they are carried across with the other rigid bodies.
        if let Some(dynamics) = self.physics.as_mut().and_then(PhysicsWorld::dynamics_mut) {
            self.searches.sync_bodies(dynamics, world, &self.waypoints);
        }
        self.elevators.apply_queued(&self.schema, world);
        let chamber_frames: Vec<_> = self.elevators.chamber_frames().collect();
        self.elevators
            .update(world, doors, &mut self.waypoints, now);
        self.move_elevator_passengers(&chamber_frames);
        self.pose_chambers();
        self.update_decontamination_map(world, doors, now, dt);
        self.update_warhead_map(world, doors, now);
        self.update_lockdown(world, doors, now);
        // Only the damage/force-open/2176 ops flush here; SCP-079's interactions need the
        // server handle and flush in `flush_door_ops_with` after the gameplay update.
        self.flush_map_door_ops(world, doors);
        let started = self.started_at?;
        if self.timed_173_done || now - started < 25.0 {
            return None;
        }
        self.timed_173_done = true;
        let scp173 = self.roles.values().any(|r| r.role == scp173::ROLE);
        let opened = doors.unlock_timed_173(world, scp173);
        Some(format!("SCP-173's gate unlocked ({opened} opened)"))
    }

    /// Moves a living player (`ServerOverridePosition`).
    pub fn teleport(
        &mut self,
        conn: ConnectionId,
        position: Vec3,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        if !position.iter().all(|coordinate| coordinate.is_finite())
            || !self.roles.get(&conn).is_some_and(|r| r.is_alive())
        {
            return false;
        }
        // `ChaosCarRole.ServerOverridePosition`: the car has no FPC motor; the
        // override rides its position-receiver subroutine to the owner only.
        if self
            .roles
            .get(&conn)
            .is_some_and(|r| r.role == role::DRIVABLE_CHAOS_CAR)
        {
            let Some(p) = self.chaoscar_params else {
                return false;
            };
            self.rooms.forget(conn);
            self.hitbox_motion.remove(&conn);
            self.history.remove(&conn);
            if let Some(r) = self.roles.get_mut(&conn) {
                r.position = position;
            }
            self.record_position(conn, position, now);
            let player_id = self.scp079_player_ids.get(&conn).copied().unwrap_or(0);
            let msg = SubroutineMessage {
                index: p.position_override,
                target: player_id,
                role: role::DRIVABLE_CHAOS_CAR,
                payload: {
                    let mut w = NetworkWriter::new();
                    for c in position {
                        w.write_f32(c);
                    }
                    w.into_bytes()
                },
            };
            let mut w = NetworkWriter::new();
            msg.write(&mut w);
            let packed = pack(self.network.subroutine_id, w.as_bytes());
            server.send_packed(conn, &packed, sl_net::server::RELIABLE, now);
            return true;
        }
        if !self.fpc.contains_key(&conn) {
            return false;
        }
        // `ServerOverridePosition`: `MainModule.Position` becomes the requested point and the
        // wire copy is its fixed-point encoding. Keeping the server's own pose continuous (not
        // the 1/256 m copy) is what keeps the movement sweep out of walls.
        let relative = self.waypoints.relative(position);
        let previous_frame = self
            .motors
            .get(&conn)
            .and_then(|motor| motor.received())
            .map(|received| received.waypoint)
            .or_else(|| self.fpc.get(&conn).map(|state| state.position.waypoint));
        let grounded = self.teleport_grounded(conn, position);
        if let Some(motor) = self.motors.get_mut(&conn) {
            motor.overwrite_position(grounded, now);
        }
        if let Some(f) = self.fpc.get_mut(&conn) {
            if let Some(previous_frame) = previous_frame.filter(|&id| id != relative.waypoint) {
                let yaw = self
                    .waypoints
                    .world_yaw(previous_frame, f.rot_h as f32 / 65535.0 * 360.0);
                f.rot_h = crate::roles::sync_horizontal(
                    self.waypoints.relative_yaw(relative.waypoint, yaw),
                );
            }
            f.position = relative;
            if let Some(grounded) = grounded {
                f.grounded = grounded;
            }
        }
        self.rooms.forget(conn);
        self.hitbox_motion.remove(&conn);
        // The authoritative destination starts a new trace. A correction that only restates the
        // current pose does not go through this path and retains its prior movement samples.
        self.history.remove(&conn);
        if let Some(r) = self.roles.get_mut(&conn) {
            r.position = position;
        }
        self.record_position(conn, position, now);
        self.send_position_override(conn, relative, server, now);
        true
    }

    /// A player's current health, if alive.
    pub fn health(&self, conn: ConnectionId) -> Option<Health> {
        self.health.get(&conn).cloned()
    }

    /// The message id of `SubroutineMessage`.
    pub fn subroutine_id(&self) -> u16 {
        self.network.subroutine_id
    }

    /// The message id of `DisplayKit.Messages.CanvasConstructedMessage`.
    pub fn canvas_constructed_id(&self) -> u16 {
        self.network.canvas_constructed_id
    }

    /// `DisplayKitManager.OnCanvasConstructed`: the client acked a canvas.
    /// `InternalPlayerCanvasConstructed` transitions only the sender's own
    /// already-issued canvas (sender must be a registered observer of that
    /// canvas); unknown or foreign ids change nothing. A malformed payload
    /// disconnects like other client messages.
    pub fn on_canvas_constructed(&mut self, conn: ConnectionId, payload: &[u8]) -> bool {
        let Ok(canvas_id) = crate::displaykit::read_canvas_id(payload) else {
            return false;
        };
        self.display_canvases.ack(conn, canvas_id);
        true
    }

    /// `DisplayCanvas.Create()`: allocate and register a server canvas.
    pub fn display_canvas_create(&mut self) -> i32 {
        self.display_canvases.create_canvas()
    }

    fn send_display(
        &self,
        server: &mut MirrorServer,
        now: f64,
        id: u16,
        outs: Vec<(ConnectionId, Vec<u8>)>,
    ) {
        for (conn, payload) in outs {
            let packed = pack(id, &payload);
            server.send_packed(conn, &packed, RELIABLE, now);
        }
    }

    /// `DisplayCanvas.Spawn()`: construct to every listed non-observer.
    pub fn display_canvas_spawn_all(
        &mut self,
        server: &mut MirrorServer,
        now: f64,
        canvas_id: i32,
        connections: &[ConnectionId],
    ) {
        let outs = self.display_canvases.spawn_all(canvas_id, connections);
        self.send_display(server, now, self.network.canvas_construct_id, outs);
    }

    /// `DisplayCanvas.Spawn(connectionId)`: construct to one new observer.
    pub fn display_canvas_spawn_to(
        &mut self,
        server: &mut MirrorServer,
        now: f64,
        canvas_id: i32,
        conn: ConnectionId,
    ) {
        let outs = self
            .display_canvases
            .spawn_to(canvas_id, conn)
            .map(|payload| vec![(conn, payload)])
            .unwrap_or_default();
        self.send_display(server, now, self.network.canvas_construct_id, outs);
    }

    /// `DisplayCanvas.SetVisibility` (globally, or for one connection).
    pub fn display_canvas_set_visibility(
        &self,
        server: &mut MirrorServer,
        now: f64,
        canvas_id: i32,
        visible: bool,
        only: Option<ConnectionId>,
    ) {
        let outs = self
            .display_canvases
            .set_visibility(canvas_id, visible, only);
        self.send_display(server, now, self.network.canvas_visibility_id, outs);
    }

    /// `DisplayCanvas.Update` flush of pending element changes.
    pub fn display_canvas_flush(&mut self, server: &mut MirrorServer, now: f64, canvas_id: i32) {
        let outs = self.display_canvases.flush_updates(canvas_id);
        self.send_display(server, now, self.network.canvas_update_id, outs);
    }

    /// `Element.AddElement()` under a parent; when the canvas is globally
    /// spawned the add fan-out is sent to all observers.
    pub fn display_canvas_add_element(
        &mut self,
        server: &mut MirrorServer,
        now: f64,
        canvas_id: i32,
        parent_id: i32,
    ) -> Option<i32> {
        let (id, outs) = self.display_canvases.add_element(canvas_id, parent_id)?;
        self.send_display(server, now, self.network.canvas_add_element_id, outs);
        Some(id)
    }

    /// `Element.AddText(text)` under a parent.
    pub fn display_canvas_add_text(
        &mut self,
        server: &mut MirrorServer,
        now: f64,
        canvas_id: i32,
        parent_id: i32,
        content: &str,
    ) -> Option<i32> {
        let (id, outs) = self
            .display_canvases
            .add_text(canvas_id, parent_id, content)?;
        self.send_display(server, now, self.network.canvas_add_element_id, outs);
        Some(id)
    }

    /// `Element.Remove()` of one element.
    pub fn display_canvas_remove_element(
        &mut self,
        server: &mut MirrorServer,
        now: f64,
        canvas_id: i32,
        element_id: i32,
    ) {
        if let Some(outs) = self.display_canvases.remove_element(canvas_id, element_id) {
            self.send_display(server, now, self.network.canvas_remove_element_id, outs);
        }
    }

    /// `DisplayCanvas.Destroy()`: notify observers, unregister, release the id.
    pub fn display_canvas_destroy(&mut self, server: &mut MirrorServer, now: f64, canvas_id: i32) {
        let outs = self.display_canvases.destroy(canvas_id);
        self.send_display(server, now, self.network.canvas_destroy_id, outs);
    }

    /// Mutably borrow any element of a canvas tree by id (for field setters).
    pub fn display_canvas_element_mut(
        &mut self,
        canvas_id: i32,
        element_id: i32,
    ) -> Option<&mut crate::displaykit::Element> {
        self.display_canvases.element_mut(canvas_id, element_id)
    }

    /// `VoiceChatPrivacySettings.VcPrivacyMessage`: the client's consent flags. Their only
    /// reader is `MimicryRecorder.IsPrivacyAccepted` (SCP-939 mimicry).
    pub fn on_vc_privacy(&mut self, conn: ConnectionId, payload: &[u8], players: &Players) -> bool {
        let Ok(flags) = NetworkReader::new(payload).read_u8() else {
            return false;
        };
        // `ReferenceHub.TryGetHub(conn, out hub)`: a connection without a player is ignored.
        if players.get(conn).is_some() {
            self.player_meta.vc_privacy.insert(conn, flags);
            if !crate::scp939_mimicry::consent(Some(flags)) {
                for state in self.scp939.values_mut() {
                    state.mimicry.queue_revocation(conn);
                }
            }
        }
        true
    }

    /// `VoiceChatPrivacySettings.FlagsOfPlayers[hub]`: `None` until the client sent a message.
    pub fn vc_privacy_flags(&self, conn: ConnectionId) -> Option<u8> {
        self.player_meta.vc_privacy.get(&conn).copied()
    }

    /// `NicknameSync.UserCode_CmdSetNick__String`. Returns `None` when the payload does not
    /// deserialize, which disconnects the caller in Mirror.
    pub fn on_set_nick(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        players: &Players,
        world: &mut World,
    ) -> Option<NickCommand> {
        let Ok(name) = NetworkReader::new(payload).read_string() else {
            return None;
        };
        // `NickSet || PlayerAuthenticationManager.OnlineMode`.
        if self.config.online_mode || self.nicknames.contains_key(&conn) {
            return Some(NickCommand::Ignored);
        }
        let Some(handle) = players.get(conn) else {
            return Some(NickCommand::Ignored);
        };
        let nickname = clean_nick_command(name.as_deref());
        let synced = nickname.synced();
        if let Some(object) = world.get_mut(handle.net_id) {
            let _ = players
                .factory
                .set(object, NICKNAME, "_myNickSync", json!(synced.clone()));
        }
        self.nicknames.insert(conn, synced);
        self.sync_card_owner(conn);
        Some(if nickname == Nickname::Empty {
            NickCommand::Empty
        } else {
            NickCommand::Applied
        })
    }

    /// `AspectRatioSync.CmdSetAspectRatio`.
    pub fn on_aspect_ratio(&mut self, conn: ConnectionId, payload: &[u8]) -> bool {
        match NetworkReader::new(payload).read_f32() {
            Ok(ratio) => {
                self.x_screen_edges
                    .insert(conn, scp173::x_screen_edge(ratio));
                true
            }
            Err(_) => false,
        }
    }

    pub fn role(&self, conn: ConnectionId) -> Option<PlayerRole> {
        self.roles.get(&conn).copied()
    }

    /// `ConfigFile.ReloadGameConfigs` for the settings the session reads live: the lobby
    /// countdown, the stamina rates of living players, the wave flags and the Deadman Switch.
    /// Role assignment reads `team_queue` at the next round start; nothing here regenerates
    /// the map or touches network sessions.
    /// The spawned `ServerConfigSynchronizer`: registered once the scene is built.
    pub fn set_config_synchronizer(&mut self, template: sl_proto::ObjectTemplate, net_id: u32) {
        self.config_synchronizer = Some((template, net_id));
    }

    /// `ServerConfigSynchronizer.RefreshAllConfigs` after `setconfig`: `RefreshMainBools`
    /// (friendly fire) and `RefreshRAConfigs`' server name. The inventory limits do not
    /// change, so the two SyncLists are left alone.
    pub fn refresh_server_config(&mut self, world: &mut World) {
        let Some((template, net_id)) = self.config_synchronizer.clone() else {
            return;
        };
        let config = crate::objects::SceneConfig {
            player_list_title: self.config.player_list_title.clone(),
            friendly_fire: self.config.friendly_fire,
            ..Default::default()
        };
        let _ = crate::objects::refresh_config_synchronizer(&template, net_id, &config, world);
    }

    /// `SpawnProtected.CheckPlayer`: the effect is on and protection is enabled.
    fn spawn_protected(&self, conn: ConnectionId) -> bool {
        self.config.spawn_protect.enabled
            && self.effects.active(
                conn,
                crate::effects::Effect::SpawnProtected,
                self.simulation_now,
            )
    }

    /// `PlayerEffectsController.ServerSendPulse`: the owner and everyone spectating them get the
    /// same `TargetRpcReceivePulse`, irrespective of whether the effect changes intensity.
    fn send_effect_pulse(
        &self,
        target: ConnectionId,
        effect: crate::effects::Effect,
        players: &Players,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let spectators = players.get(target).map_or_else(Vec::new, |player| {
            self.spectating.observers_of(player.net_id)
        });
        crate::effects::Effects::send_pulse(
            target,
            &spectators,
            effect,
            players,
            world,
            server,
            now,
        );
    }

    pub fn reload_gameplay_config(&mut self, config: SessionConfig) {
        self.round.set_lobby_waiting_time(config.lobby_waiting_time);
        for (&conn, motor) in &mut self.motors {
            let human = self
                .roles
                .get(&conn)
                .is_some_and(|r| crate::roles::is_human(r.role));
            motor.reload_stamina(human, &config.stamina);
        }
        self.configure_deadman(config.dms_enabled, config.dms_activation_time);
        // `ConfigFile.ReloadGameConfigs`: PauseDetector survives a reload.
        self.friendly_fire.set_config(config.ff_detector.clone());
        self.config = config;
    }

    /// The net ids of the ragdolls still spawned (`RagdollManager.AllRagdolls`).
    pub fn ragdoll_ids(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self.ragdoll_records.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// `ZombieMovementModule.MovementSpeed` of a zombie (for tests and the console).
    pub fn zombie_speed(&self, conn: ConnectionId) -> Option<f32> {
        self.scp0492.get(&conn).map(|s| s.speed())
    }

    /// `StatusEffectBase.Intensity` of an effect by name (for tests and the console).
    pub fn effect_intensity(&self, conn: ConnectionId, name: &str) -> u8 {
        crate::effects::by_name(name).map_or(0, |e| self.effects.intensity(conn, e))
    }

    /// `PlayerEffectsController.EnableEffect<T>(duration)` by effect name. A test and admin
    /// hook: normal gameplay applies effects through the SCP and item handlers below.
    #[allow(clippy::too_many_arguments)]
    pub fn enable_effect(
        &mut self,
        conn: ConnectionId,
        name: &str,
        duration: f32,
        players: &Players,
        world: &mut World,
    ) -> bool {
        let Some(effect) = crate::effects::by_name(name) else {
            return false;
        };
        self.effects
            .enable(conn, effect, duration, self.simulation_now, players, world);
        true
    }

    pub fn on_player_added(&mut self, conn: ConnectionId) {
        // Connection ids are reused by LiteNetLib's free list; a fresh incarnation
        // prevents prepared work from the previous owner being applied here.
        self.player_meta.touch(conn);
        self.roles.insert(conn, PlayerRole::default());
        self.friendly_fire
            .on_player_added(conn, self.simulation_now);
        self.order.push(conn);
        self.pending_pack.push(conn);
        self.pending_firearm_sync.push(conn);
    }

    /// `ReferenceHub.AllHubs` in insertion order, excluding the dedicated host.
    pub fn player_order(&self) -> &[ConnectionId] {
        &self.order[1..]
    }

    /// Caches the player's ids for the SCP-079 reward hooks (the session does not own the
    /// Players handles). Called by the main loop when a player is added.
    pub fn set_scp079_ids(&mut self, conn: ConnectionId, player_id: i32, net_id: u32) {
        self.scp079_player_ids.insert(conn, player_id);
        self.scp079_net_ids.insert(conn, net_id);
    }

    /// `SpectatorNetworking.SpectatedNetIdSyncMessage`: apply the observer's selected target.
    pub fn on_spectated_net_id(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        if !server.is_ready(conn) {
            return true;
        }
        let Ok(net_id) = spectating::Spectating::read_target(payload) else {
            return false;
        };
        let Some(observer_role) = self.roles.get(&conn).copied() else {
            return true;
        };
        let target_conn = self.order.iter().copied().find(|&target| {
            players
                .get(target)
                .is_some_and(|handle| handle.net_id == net_id)
        });
        // `SpectatableModuleBase.IsSpectatingAllowed` reads the visibility manager. The native
        // handler applies this gate only to a target that currently has a spectatable module.
        let target_allowed = target_conn.and_then(|target| {
            self.roles
                .get(&target)
                .filter(|role| crate::roles::is_spectatable(role.role))
                .map(|_| !self.spectating.is_hidden(target))
        });
        let previous = self.spectating.target_of(conn);
        let accepted = self
            .spectating
            .set_target(conn, observer_role, net_id, target_allowed)
            .unwrap_or(false);
        if accepted
            && previous != Some(net_id)
            && let Some(target_conn) = target_conn
            && self
                .roles
                .get(&target_conn)
                .is_some_and(|r| crate::roles::is_spectatable(r.role))
        {
            self.send_stats(target_conn, players, server, now);
        }
        // A valid but disallowed selection is ignored by the native message handler.
        true
    }

    /// Enables inventories: role changes grant loadouts.
    pub fn set_inventories(&mut self, inventories: Inventories) {
        self.medicines.configs = inventories.medicine_configs();
        self.searches
            .set_jar_settings(inventories.jar_settings().clone());
        self.scp1576.configure(inventories.scp1576_use_time());
        let (use_time, cancel_time) = inventories.scp268_times();
        self.scp268.configure(use_time, cancel_time);
        self.inventories = Some(inventories);
        let owners: Vec<(ConnectionId, Option<String>)> = self
            .nicknames
            .keys()
            .copied()
            .map(|conn| (conn, self.display_name(conn)))
            .collect();
        if let Some(inventories) = &mut self.inventories {
            for (conn, name) in owners {
                let role = self
                    .roles
                    .get(&conn)
                    .map_or(crate::roles::role::NONE, |r| r.role);
                inventories.set_card_owner(conn, name, role);
            }
        }
    }

    pub fn configure_waves(&mut self, enabled: [bool; 4], size: [f32; 2]) {
        self.waves.configure(enabled, size);
    }

    pub fn inventories(&self) -> Option<&Inventories> {
        self.inventories.as_ref()
    }

    pub fn inventories_mut(&mut self) -> Option<&mut Inventories> {
        self.inventories.as_mut()
    }

    pub fn register_pickup(&mut self, world: &World, net_id: u32, template: &ObjectTemplate) {
        self.searches.register(world, net_id, template);
    }

    /// The tracked floor pickups (`Searches.pickup_views`), for inspection and tests.
    pub fn pickup_views(&self, world: &World) -> Vec<crate::pickups::PickupView> {
        self.searches.pickup_views(world)
    }

    /// Prepare current ordinary-waypoint snapshots for this connection's mass spawn.
    pub fn prepare_locker_late_join(&self, world: &mut World) {
        let snapshots = self.searches.locker_late_join_snapshots(
            world,
            self.physics.as_ref().and_then(PhysicsWorld::dynamics),
            &self.waypoints,
        );
        world.set_next_spawn_list_overrides(snapshots);
    }

    /// `AuthenticationResponse` is dispatched by the client's Unity Update after locker Start.
    pub fn defer_locker_late_join(&self, conn: ConnectionId, world: &mut World) {
        world.defer_pickups_until_authenticated(
            conn,
            self.searches.pickup_ids().collect(),
            self.searches.pickup_asset_ids(),
        );
    }

    /// Replay active assignments after the joining client has received the locker spawns.
    pub fn send_locker_late_join(&self, conn: ConnectionId, server: &mut MirrorServer, now: f64) {
        for (&key, active) in &self.locker_waypoints {
            server.send_packed(
                conn,
                &Self::locker_waypoint_packet(key, active.id),
                RELIABLE,
                now,
            );
        }
    }

    /// `ItemDistributor.SpawnPickup` of a distributed item: a new serial (with the item's
    /// initial state, e.g. a firearm's full magazine), its pickup model at the pose. Needs the
    /// inventories and the pickup templates.
    pub fn place_pickup(
        &mut self,
        pickup: &sl_mapgen::pickups::SpawnedPickup,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Result<u32, String> {
        self.place_pickup_with_state(pickup, PickupSpawnState::Default, world, server, now)
    }

    fn place_pickup_with_state(
        &mut self,
        pickup: &sl_mapgen::pickups::SpawnedPickup,
        state: PickupSpawnState,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Result<u32, String> {
        let (template, _) = self
            .searches
            .template(pickup.item_type)
            .cloned()
            .ok_or_else(|| format!("no pickup template for item {}", pickup.item_type))?;
        let inv = self.inventories.as_mut().ok_or("no item data")?;
        let serial = inv.next_serial();
        let mut object = crate::pickups::instantiate_pickup(
            &self.schema,
            &template,
            pickup,
            serial,
            &self.waypoints,
        )
        .map_err(|e| e.to_string())?;
        let sync = match state {
            PickupSpawnState::Default | PickupSpawnState::Scp914(None) => None,
            PickupSpawnState::Scp914(Some(ammo)) => Some((
                "InventorySystem.Items.Firearms.Ammo.AmmoPickup",
                "SavedAmmo",
                u32::from(ammo),
            )),
            PickupSpawnState::Candy(candy) => {
                Some((crate::scp330::PICKUP, "ExposedCandy", candy as u32))
            }
            PickupSpawnState::DeployedJar => Some((
                crate::scp244::PICKUP,
                "_syncState",
                crate::scp244::State::Active as u32,
            )),
        };
        if let Some((script, field, value)) = sync {
            set_sync_var(
                &self.schema,
                &template,
                &mut object,
                script,
                field,
                json!(value),
            )
            .map_err(|e| e.to_string())?;
        }
        if matches!(state, PickupSpawnState::Scp914(_)) {
            inv.initialize_pickup(serial, pickup.item_type, crate::firearms::AddReason::Scp914);
        } else {
            inv.distribute_pickup(serial, pickup.item_type);
        }
        if let Err(error) = inv.apply_pickup_state(&self.schema, &template, &mut object, serial) {
            inv.destroy_item_state(serial);
            return Err(error.to_string());
        }
        let net_id = world.spawn(server, object, None, now);
        self.searches.register(world, net_id, &template);
        if let PickupSpawnState::Candy(candy) = state {
            self.searches.set_pickup_candies(net_id, vec![candy]);
        }
        if let Some(code) = inv.firearms.attachment_code(serial) {
            self.searches.set_attachment_code(net_id, code);
        }
        if matches!(
            pickup.source,
            sl_mapgen::pickups::PickupSource::Locker { .. }
        ) {
            self.searches.mark_from_locker(net_id);
        }
        Ok(net_id)
    }

    pub fn lockers(&self) -> &Lockers {
        &self.lockers
    }

    pub fn lockers_mut(&mut self) -> &mut Lockers {
        &mut self.lockers
    }

    /// Whether a `CmdServerInteract` targets a locker.
    pub fn locker_handles(&self, net_id: u32) -> bool {
        self.lockers.handles(net_id)
    }

    /// A player uses a locker chamber; its first opening unlocks the items inside and spawns
    /// the ones held back.
    #[allow(clippy::too_many_arguments)]
    pub fn locker_interact(
        &mut self,
        conn: ConnectionId,
        net_id: u32,
        collider_id: u8,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> LockerInteraction {
        if !self.can_interact(conn) {
            return LockerInteraction::Ignored;
        }
        let role = self.roles.get(&conn).copied().unwrap_or_default();
        let player = crate::doors::Interactor {
            position: role.position,
            alive: role.is_alive(),
            permissions: self.door_permissions(conn),
            bypass: self.has_admin_flag(conn, crate::session::admin::admin_flag::BYPASS_MODE),
        };
        let (result, feedback) =
            self.lockers
                .interact_with_feedback(world, server, net_id, collider_id, player, now);
        if let Some(feedback) = &feedback {
            self.on_keycard_permission_used(conn, feedback);
        }
        if let LockerInteraction::Toggled {
            chamber,
            unlock,
            spawn,
            ..
        } = &result
        {
            for &pickup in unlock {
                self.searches.set_locked(world, pickup, false);
            }
            for p in spawn {
                if let Ok(id) = self.place_pickup(p, world, server, now) {
                    self.searches.set_locked(world, id, false);
                    if let sl_mapgen::pickups::PickupSource::Locker { locker, chamber } = p.source {
                        self.lockers.add_content(locker, chamber, id);
                    }
                }
            }
            // LockerChamber.SetDoor calls OnFirstTimeOpen before OnDoorStatusSet.
            self.begin_locker_waypoint(net_id, *chamber, world, server, now);
        }
        result
    }

    fn begin_locker_waypoint(
        &mut self,
        locker: u32,
        chamber: usize,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let key = (locker, chamber);
        if self.locker_waypoints.contains_key(&key) {
            return;
        }
        let Some((frame, _)) = self.lockers.pickup_waypoint_frame(locker, chamber) else {
            return;
        };
        let Some(id) = self
            .locker_waypoint_ids
            .get(&key)
            .copied()
            .or_else(|| self.waypoints.claim_id())
        else {
            return;
        };
        self.locker_waypoint_ids.insert(key, id);
        self.searches.revalidate_locker_pickups(
            id,
            frame,
            world,
            self.physics.as_mut().and_then(PhysicsWorld::dynamics_mut),
        );
        self.searches.adopt_locker_pickups(
            id,
            frame,
            world,
            self.physics
                .as_mut()
                .and_then(PhysicsWorld::dynamics_mut)
                .as_deref(),
        );
        self.locker_waypoints
            .insert(key, ActiveLockerWaypoint { id, frame });
        self.waypoints.set_locker_frame(id, frame, true);
        // The client must register its animated Transform before any pickup snapshot uses the ID.
        Self::send_locker_waypoint(server, key, id, now);
    }

    fn send_locker_waypoint(server: &mut MirrorServer, key: (u32, usize), id: u8, now: f64) {
        let packet = Self::locker_waypoint_packet(key, id);
        let mut ready = Vec::new();
        server.ready_connections(&mut ready);
        for conn in ready {
            server.send_packed(conn, &packet, RELIABLE, now);
        }
    }

    fn locker_waypoint_packet((locker, chamber): (u32, usize), id: u8) -> Vec<u8> {
        let mut writer = NetworkWriter::new();
        writer
            .write_u32(locker)
            .write_u8(chamber as u8)
            .write_u8(id);
        pack(
            message_id("RelativePositioning.LockerWaypoint+LockerWaypointAssignMessage"),
            writer.as_bytes(),
        )
    }

    fn update_locker_waypoints(
        &mut self,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<(
        u8,
        crate::waypoints::LockerFrame,
        crate::waypoints::LockerFrame,
        bool,
    )> {
        let mut transports = Vec::new();
        self.locker_waypoints.retain(|&(locker, chamber), active| {
            let Some((frame, until)) = self.lockers.pickup_waypoint_frame(locker, chamber) else {
                self.waypoints
                    .set_locker_frame(active.id, active.frame, false);
                Self::send_locker_waypoint(server, (locker, chamber), 0, now);
                return false;
            };
            let moving = now < until;
            transports.push((active.id, active.frame, frame, !moving));
            active.frame = frame;
            self.waypoints.set_locker_frame(active.id, frame, moving);
            if !moving {
                Self::send_locker_waypoint(server, (locker, chamber), 0, now);
            }
            moving
        });
        transports
    }

    /// A door opened: a Micro-HID pedestal behind it releases its Micro-HID.
    pub fn on_door_opened(&mut self, door: u32, world: &mut World) {
        for pickup in self.lockers.on_door_opened(door) {
            self.searches.set_locked(world, pickup, false);
        }
    }

    pub fn add_pickup_template(
        &mut self,
        item_type: i32,
        template: ObjectTemplate,
        weight: Option<f32>,
    ) {
        self.searches.add_template(item_type, template, weight);
    }

    pub fn on_drop(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let mut r = NetworkReader::new(payload);
        let (Ok(serial), Ok(try_throw)) = (r.read_u16(), r.read_bool()) else {
            return false;
        };
        if r.remaining() != 0 {
            return false;
        }
        let Some(role) = self.roles.get(&conn).copied() else {
            return true;
        };
        if !crate::roles::is_human(role.role) || !role.position.iter().all(|v| v.is_finite()) {
            return true;
        }
        // `Inventory.UserCode_CmdDropItem`: an unknown serial or `AllowDropping == false` is
        // ignored. An equipped marshmallow has `AllowHolster == false`, so it cannot be dropped.
        if !self.inventories.as_ref().is_some_and(|inv| {
            inv.item_by_serial(conn, serial).is_some() && inv.allow_dropping(serial)
        }) {
            return true;
        }
        if self.start_visor_drop(conn, serial, players, world, server, now) {
            return true;
        }
        if self
            .inventories
            .as_ref()
            .and_then(|inv| inv.item_by_serial(conn, serial))
            .is_some_and(crate::scp244::is_jar)
        {
            self.drop_jar(conn, serial, false, players, world, server, now);
            return true;
        }
        if self
            .grenades
            .held
            .get(&conn)
            .is_some_and(|h| h.serial() == serial)
        {
            if self.release_primed_grenade(conn, players, world, server, now) {
                return true;
            }
            self.reset_throw(conn, players, world, server, now);
        }
        // `Inventory.ServerDropItem` → `ServerRemoveItem` → `DestroyItemInstance` runs the held
        // item's `OnHolstered` on the server before the refresh; stop a transmitting headset first.
        self.holster_scp1576(conn, serial, players, world, server, now);
        let motion = self.drop_motion(conn, serial, &role, try_throw);
        // `InventoryExtensions.ServerCreatePickup` uses the inventory owner's transform position
        // even when a physics prototype is unavailable.
        let spawn_position = role.position;
        let id = {
            let Some(inv) = &mut self.inventories else {
                return true;
            };
            self.searches.drop_item_with_motion(
                conn,
                serial,
                spawn_position,
                motion,
                inv,
                players,
                world,
                server,
                now,
                &self.waypoints,
            )
        };
        if let (Some(id), Some(motion)) = (id, motion) {
            self.trace_spawn(conn, id, "drop", motion, now, &role);
        }
        true
    }

    /// `SLRUSTED_PHYSICS_TRACE`: the spawn inputs of one physical item, in gameplay and in the
    /// fixed-step frame the solver receives (`Waypoints::spawn_motion`).
    fn trace_spawn(
        &self,
        conn: ConnectionId,
        id: u32,
        kind: &str,
        motion: Motion,
        now: f64,
        state: &PlayerRole,
    ) {
        if sl_physics::dynamics::traced_item() != Some(id) {
            return;
        }
        let camera = self.camera(conn, state);
        let view = camera.forward();
        let chamber = self.waypoints.movable_sample(motion.position);
        let local = chamber.map(|(_, _, rotation, _)| {
            crate::geometry::rotate(crate::geometry::conjugate(rotation), view)
        });
        eprintln!(
            "physics trace spawn id={id} time={now:.6} kind={kind} yaw={:.3} pitch={:.3}              view_world={view:?} view_local={local:?} gameplay_motion={motion:?}              rapier_motion={:?} chamber={chamber:?}",
            camera.yaw,
            camera.pitch,
            self.waypoints.spawn_motion(motion),
        );
    }

    /// `Inventory.CmdDropItem`: regular drops use the pickup's prefab rotation composed with
    /// the camera pose, and throws start from the camera with weight-dependent velocity.
    fn drop_motion(
        &self,
        conn: ConnectionId,
        serial: u16,
        state: &PlayerRole,
        throw: bool,
    ) -> Option<Motion> {
        let inv = self.inventories.as_ref()?;
        let item = inv.item_by_serial(conn, serial)?;
        let (template, weight) = self.searches.template(item)?;
        let prefab_rotation = self
            .physics
            .as_ref()?
            .dynamics()?
            .default_rotation(template.asset_id, item)?;
        let camera = self.camera(conn, state);
        let rotation = crate::geometry::multiply(
            crate::geometry::euler(-camera.pitch, camera.yaw, 0.0),
            prefab_rotation,
        );
        let mut motion = Motion::at(state.position, rotation);
        if throw {
            // GetVelocity reads FpcMotor.Velocity, not the last two distinct movement samples.
            let player_velocity = self
                .motors
                .get(&conn)
                .map_or([0.0; 3], movement::Motor::frame_velocity);
            let mass = inv
                .pickup_weight(serial, *weight)
                .unwrap_or_default()
                .max(crate::pickups::MIN_PHYSICS_WEIGHT);
            let mass_factor = ((7.0 - mass) / (7.0 - 0.1)).clamp(0.0, 1.0);
            let velocity = add(
                scale(player_velocity, 1.0 / 3.0),
                scale(camera.forward(), 6.0 * (mass_factor + 0.3)),
            );
            motion.position = camera.position;
            motion.velocity = std::array::from_fn(|i| {
                player_velocity[i].abs().max(velocity[i].abs())
                    * if velocity[i] < 0.0 { -1.0 } else { 1.0 }
            });
            motion.angular_velocity = inv.drop_torque(item, rand::thread_rng().r#gen());
        }
        Some(motion)
    }

    fn blocks_item_search(&self, conn: ConnectionId) -> bool {
        self.is_disarmed(conn)
            || self.scp953_grappled(conn)
            || self.scp953_inventory_blocked(conn)
            || self.has_severed_hands(conn)
            || self.scp3114_blocks_grab(conn)
            || self.scp3114_strangle_victim(conn)
            || self.marshmallow_blocks(conn, crate::marshmallow::interaction::GRAB_ITEMS)
    }

    pub fn on_search(
        &mut self,
        conn: ConnectionId,
        id: u16,
        payload: &[u8],
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        use crate::pickups::SearchMessage;

        let Some(message) = SearchMessage::read(id, payload) else {
            return false;
        };
        let (request_id, target) = match message {
            SearchMessage::Request { id, target } => (id, target),
            SearchMessage::Abort(id) => {
                // One `SearchSessionPipe` per player: the abort names the active search, whichever
                // completor owns it.
                if self.searches.active_id(conn) == Some(id) {
                    self.searches.cancel(conn, world, server, now);
                } else {
                    self.admin_toys
                        .on_invalidation(conn, id, world, server, now);
                }
                return true;
            }
        };
        if self.blocks_item_search(conn) {
            self.searches.cancel(conn, world, server, now);
            self.admin_toys.cancel(conn, world, server, now);
            SearchMessage::invalidate(server, conn, request_id, now);
            return true;
        }
        if self.admin_toys.is_searchable_toy(target) {
            if self.admin_toys.start_search(
                conn,
                request_id,
                target,
                &self.roles,
                world,
                server,
                now,
            ) {
                self.searches.cancel(conn, world, server, now);
            }
            return true;
        }
        let Some(inv) = &self.inventories else {
            SearchMessage::invalidate(server, conn, request_id, now);
            return true;
        };
        let search_mult =
            crate::scp1853::search_time_multiplier(self.effects.intensity(conn, Status::Scp1853));
        let (cold_multiplier, cold_addition) = self.cold_search_modifiers(conn);
        if self.searches.start_search(
            conn,
            request_id,
            target,
            false,
            search_mult * cold_multiplier,
            cold_addition,
            &self.roles,
            inv,
            world,
            server,
            now,
        ) {
            self.admin_toys.cancel(conn, world, server, now);
        }
        true
    }

    /// `AdminToyBase` prefabs: `spawntoy` can place them once loaded.
    pub fn set_admin_toy_templates(
        &mut self,
        templates: &sl_proto::Templates,
        scp079_map_count: Option<u16>,
    ) -> (usize, Vec<String>) {
        self.admin_toys.set_camera_map_count(scp079_map_count);
        self.admin_toys.load(templates)
    }

    /// The extracted collision geometry for the toys' server-side bodies.
    pub fn set_admin_toy_colliders(
        &mut self,
        colliders: Option<Arc<sl_physics::data::ColliderFile>>,
    ) {
        self.admin_toys.set_colliders(colliders);
    }

    /// Every available toy's `CommandName`, in `spawntoy`'s order.
    pub fn admin_toy_commands(&self) -> Vec<&str> {
        self.admin_toys.commands()
    }

    pub fn admin_toy_kind(&self, name: &str) -> Option<crate::admin_toys::ToyKind> {
        self.admin_toys.kind_for_command(name)
    }

    /// `Instantiate` + `OnSpawned` of a toy, posed by the spawning admin.
    pub fn spawn_admin_toy(
        &mut self,
        admin: ConnectionId,
        kind: crate::admin_toys::ToyKind,
        args: &[&str],
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Result<u32, crate::admin_toys::ToyError> {
        let state = self.roles.get(&admin).copied().unwrap_or_default();
        let camera = self.camera(admin, &state);
        let pose = crate::admin_toys::Pose {
            camera: camera.position,
            camera_rotation: euler(-camera.pitch, camera.yaw, 0.0),
            feet: state.position,
            yaw: camera.yaw,
            fpc: self.fpc.contains_key(&admin),
            room: self
                .rooms
                .main_coords(camera.position, self.physics.as_ref()),
        };
        let net_id = self.admin_toys.spawn(
            kind,
            admin,
            args,
            pose,
            self.physics.as_mut(),
            world,
            &mut self.waypoints,
            server,
            now,
        )?;
        // A camera toy joins the SCP-079 camera registry (`Scp079CameraToy.OnStartServer`).
        if kind.is_camera()
            && let Some((_, sync_id, label, vertical, horizontal, zoom)) = self
                .admin_toys
                .camera_toys()
                .into_iter()
                .find(|(id, ..)| *id == net_id)
        {
            self.scp079_cameras
                .add_toy(sync_id, pose.camera, label, vertical, horizontal, zoom);
        }
        Ok(net_id)
    }

    /// The `CommandName` of a spawned toy.
    pub fn admin_toy_name(&self, net_id: u32) -> Option<String> {
        self.admin_toys.command_of(net_id).map(str::to_owned)
    }

    pub fn admin_toy_handles(&self, net_id: u32) -> bool {
        self.admin_toys.contains(net_id)
    }

    /// `InteractionCoordinator.CmdServerInteract` routed to a toy.
    #[allow(clippy::too_many_arguments)]
    pub fn interact_admin_toy(
        &mut self,
        conn: ConnectionId,
        net_id: u32,
        collider_id: u8,
        permitted: bool,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Option<crate::admin_toys::Interact> {
        if !self.can_interact(conn) {
            return None;
        }
        let state = self.roles.get(&conn).copied()?;
        if !self
            .admin_toys
            .in_interact_range(net_id, collider_id, state.position, world)
        {
            return None;
        }
        // `StandardDistanceVerification`'s `_cancel268`.
        self.effects
            .disable(conn, crate::effects::Effect::Invisible, players, world);
        Some(self.admin_toys.interact(
            conn,
            net_id,
            collider_id,
            permitted,
            world,
            &mut self.waypoints,
            self.physics.as_mut(),
            server,
            now,
        ))
    }

    /// `NetworkServer.Destroy` of a toy; the toy's `CommandName`.
    pub fn destroy_admin_toy(
        &mut self,
        net_id: u32,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Option<String> {
        self.lifecycle
            .record(crate::resources::LifecycleEvent::ObjectDestroyed);
        let camera_sync_id = self
            .admin_toys
            .camera_toys()
            .into_iter()
            .find(|(id, ..)| *id == net_id)
            .map(|(_, sync_id, ..)| sync_id);
        let command = self.admin_toys.destroy_with_physics(
            net_id,
            world,
            &mut self.waypoints,
            self.physics.as_mut(),
            server,
            now,
        );
        if let Some(sync_id) = camera_sync_id {
            self.scp079_cameras.remove_toy(sync_id);
        }
        command
    }

    /// `AdminToyBase.NetworkPosition/Rotation/Scale` of a toy (server-side API, as LabAPI's
    /// `AdminToy.Position/Rotation/Scale` setters).
    #[allow(clippy::too_many_arguments)]
    pub fn set_admin_toy_transform(
        &mut self,
        net_id: u32,
        position: Option<Vec3>,
        rotation: Option<[f32; 4]>,
        scale: Option<Vec3>,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        self.admin_toys.set_transform(
            net_id,
            position,
            rotation,
            scale,
            world,
            &mut self.waypoints,
            self.physics.as_mut(),
            server,
            now,
        )
    }

    /// `AdminToyBase.NetworkMovementSmoothing`.
    pub fn set_admin_toy_smoothing(
        &mut self,
        net_id: u32,
        smoothing: u8,
        world: &mut World,
    ) -> bool {
        self.admin_toys.set_smoothing(net_id, smoothing, world)
    }

    /// `AdminToyBase.NetworkIsStatic`.
    pub fn set_admin_toy_static(
        &mut self,
        net_id: u32,
        is_static: bool,
        world: &mut World,
    ) -> bool {
        self.admin_toys
            .set_static(net_id, is_static, world, &mut self.waypoints)
    }

    /// `AdminToy.Parent` (`RpcChangeParent`).
    pub fn set_admin_toy_parent(
        &mut self,
        net_id: u32,
        parent: u32,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        self.admin_toys.set_parent(
            net_id,
            parent,
            world,
            &mut self.waypoints,
            self.physics.as_mut(),
            server,
            now,
        )
    }

    /// `PrimitiveObjectToy.NetworkPrimitiveType`.
    pub fn set_admin_toy_primitive_type(
        &mut self,
        net_id: u32,
        primitive_type: i32,
        world: &mut World,
    ) -> bool {
        self.admin_toys
            .set_primitive_type(net_id, primitive_type, world, self.physics.as_mut())
    }

    /// `PrimitiveObjectToy.NetworkMaterialColor`.
    pub fn set_admin_toy_primitive_color(
        &mut self,
        net_id: u32,
        color: [f32; 4],
        world: &mut World,
    ) -> bool {
        self.admin_toys.set_primitive_color(net_id, color, world)
    }

    /// `PrimitiveObjectToy.NetworkPrimitiveFlags`.
    pub fn set_admin_toy_primitive_flags(
        &mut self,
        net_id: u32,
        flags: u8,
        world: &mut World,
    ) -> bool {
        self.admin_toys
            .set_primitive_flags(net_id, flags, world, self.physics.as_mut())
    }

    /// A `LightSourceToy` SyncVar by name.
    pub fn set_admin_toy_light(
        &mut self,
        net_id: u32,
        field: &str,
        value: serde_json::Value,
        world: &mut World,
    ) -> bool {
        self.admin_toys.set_light_var(net_id, field, value, world)
    }

    /// `TextToy.Network_textFormat`.
    pub fn set_admin_toy_text(
        &mut self,
        net_id: u32,
        text: Option<&str>,
        world: &mut World,
    ) -> bool {
        self.admin_toys.set_text(net_id, text, world)
    }

    /// `TextToy.Network_displaySize`.
    pub fn set_admin_toy_text_size(
        &mut self,
        net_id: u32,
        size: [f32; 2],
        world: &mut World,
    ) -> bool {
        self.admin_toys.set_text_size(net_id, size, world)
    }

    /// `TextToy.Arguments`.
    pub fn set_admin_toy_text_arguments(
        &mut self,
        net_id: u32,
        arguments: &[String],
        world: &mut World,
    ) -> bool {
        self.admin_toys.set_text_arguments(net_id, arguments, world)
    }

    /// `CapybaraToy.NetworkCollisionsEnabled`.
    pub fn set_admin_toy_capybara_collisions(
        &mut self,
        net_id: u32,
        enabled: bool,
        world: &mut World,
    ) -> bool {
        self.admin_toys
            .set_capybara_collisions(net_id, enabled, world, self.physics.as_mut())
    }

    /// `InvisibleInteractableToy.NetworkIsLocked`.
    pub fn set_admin_toy_interactable_locked(
        &mut self,
        net_id: u32,
        locked: bool,
        world: &mut World,
    ) -> bool {
        self.admin_toys
            .set_interactable_locked(net_id, locked, world)
    }

    /// `InvisibleInteractableToy.NetworkInteractionDuration`.
    pub fn set_admin_toy_interactable_duration(
        &mut self,
        net_id: u32,
        duration: f32,
        world: &mut World,
    ) -> bool {
        self.admin_toys
            .set_interactable_duration(net_id, duration, world)
    }

    /// `SpeakerToy.NetworkControllerId`.
    pub fn set_admin_toy_speaker_controller(
        &mut self,
        net_id: u32,
        controller_id: u8,
        world: &mut World,
    ) -> bool {
        self.admin_toys
            .set_speaker_controller(net_id, controller_id, world)
    }

    /// A `SpeakerToy` SyncVar by name.
    pub fn set_admin_toy_speaker(
        &mut self,
        net_id: u32,
        field: &str,
        value: serde_json::Value,
        world: &mut World,
    ) -> bool {
        self.admin_toys.set_speaker_var(net_id, field, value, world)
    }

    /// `WaypointToy.NetworkBoundsSize`.
    pub fn set_admin_toy_waypoint_bounds(
        &mut self,
        net_id: u32,
        size: Vec3,
        world: &mut World,
    ) -> bool {
        self.admin_toys
            .set_waypoint_bounds(net_id, size, world, &mut self.waypoints)
    }

    /// `WaypointToy.NetworkPriority`.
    pub fn set_admin_toy_waypoint_priority(
        &mut self,
        net_id: u32,
        priority: f32,
        world: &mut World,
    ) -> bool {
        self.admin_toys
            .set_waypoint_priority(net_id, priority, world, &mut self.waypoints)
    }

    /// `WaypointToy.NetworkVisualizeBounds`.
    pub fn set_admin_toy_waypoint_visualize(
        &mut self,
        net_id: u32,
        visualize: bool,
        world: &mut World,
    ) -> bool {
        self.admin_toys
            .set_waypoint_visualize(net_id, visualize, world)
    }

    /// `AudioTransmitter`: an Opus frame to the speakers listening to `controller_id`.
    pub fn send_admin_toy_audio(
        &self,
        controller_id: u8,
        opus: &[u8],
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        self.admin_toys
            .send_audio(controller_id, opus, players, server, now)
    }

    /// The toy's world pose (its local pose under its parent chain).
    pub fn admin_toy_world_pose(
        &self,
        net_id: u32,
        world: &World,
    ) -> Option<(Vec3, [f32; 4], Vec3)> {
        self.admin_toys.world_pose(net_id, world)
    }

    /// Every spawned toy's net id.
    pub fn admin_toy_ids(&self) -> Vec<u32> {
        self.admin_toys.ids()
    }

    /// Destroys every admin toy (round restart). Returns how many were removed.
    pub fn clear_admin_toys(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> usize {
        let ids = self.admin_toys.ids();
        let mut removed = 0;
        for id in ids {
            if self.destroy_admin_toy(id, world, server, now).is_some() {
                removed += 1;
            }
        }
        removed
    }

    /// The lines the toys sent to their spawner's game console, as `(admin, text)`.
    pub fn take_admin_toy_console(&mut self, players: &Players) -> Vec<(ConnectionId, String)> {
        let events = self.admin_toys.take_events();
        let mut lines = Vec::new();
        for event in events {
            if players.get(event.admin).is_none() {
                continue;
            }
            let Some(actor) = players.get(event.actor) else {
                continue;
            };
            lines.push((
                event.admin,
                format!(
                    "ReferenceHub (Name='Player(Clone)', NetID='{}', PlayerID='{}') triggered {}",
                    actor.net_id, actor.player_id, event.suffix
                ),
            ));
        }
        lines
    }

    pub fn on_drop_ammo(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let mut r = NetworkReader::new(payload);
        let (Ok(t), Ok(amount)) = (r.read_u8(), r.read_u16()) else {
            return false;
        };
        if r.remaining() != 0 {
            return false;
        }
        let Some(role) = self.roles.get(&conn) else {
            return true;
        };
        if !crate::roles::is_human(role.role) || !role.position.iter().all(|v| v.is_finite()) {
            return true;
        }
        if let Some(inv) = &mut self.inventories {
            self.searches.drop_ammo(
                conn,
                t as i32,
                amount,
                add(role.position, [0.0, 0.25, 0.0]),
                inv,
                players,
                world,
                server,
                now,
                &self.waypoints,
            );
        }
        true
    }

    /// `MarshmallowItem.ServerRequestHolster`: the turn-back animation request sent when the
    /// holiday effect reaches intensity 255. Only the equipped marshmallow can request it.
    pub fn request_marshmallow_holster(&mut self, conn: ConnectionId) -> bool {
        let Some(inv) = &mut self.inventories else {
            return false;
        };
        let Some((serial, item_type)) = inv.current(conn) else {
            return false;
        };
        if item_type != item::MARSHMALLOW || inv.marshmallows.get(serial).is_none() {
            return false;
        }
        inv.marshmallows.request_holster(serial);
        true
    }

    /// `InteractionCoordinator.AnyBlocker` for held marshmallows.
    pub fn marshmallow_blocks(&self, conn: ConnectionId, flag: u8) -> bool {
        self.inventories
            .as_ref()
            .is_some_and(|inv| inv.marshmallow_blocks(conn, flag))
    }

    /// `Inventory.CmdSelectItem` → `ServerSelectItem`: the held item's `OnHolstered` runs on the
    /// server when the selection changes, so a transmitting headset stops before it is deselected.
    /// Returns the newly held `(serial, item)`, or `None` when the selection did not change.
    pub fn on_select_item(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Option<(u16, i32)> {
        let mut r = NetworkReader::new(payload);
        let serial = r.read_u16().ok()?;
        if r.remaining() != 0 {
            return None;
        }
        // `Inventory.UserCode_CmdSelectItem`: `CmdSelectItem` is ignored while
        // `BlockedInteraction.OpenInventory` is active.
        if self.scp3114_blocks_grab(conn)
            || self.marshmallow_blocks(conn, crate::marshmallow::interaction::OPEN_INVENTORY)
            || self
                .effects
                .active(conn, Status::Strangled, self.simulation_now)
        {
            return None;
        }
        if let Some((held, _)) = self.inventories.as_ref().and_then(|inv| inv.current(conn))
            && held != serial
        {
            self.holster_scp1576(conn, held, players, world, server, now);
        }
        self.inventories
            .as_mut()?
            .select_serial(conn, serial, players, world)
    }

    pub fn on_item_state_message(&mut self, conn: ConnectionId, id: u16, payload: &[u8]) -> bool {
        if !self
            .roles
            .get(&conn)
            .is_some_and(|r| crate::roles::is_human(r.role))
        {
            return true;
        }
        let Some(inv) = &mut self.inventories else {
            return true;
        };
        if id == message_id(crate::item_states::RADIO_COMMAND) {
            inv.on_radio_command(conn, payload)
        } else {
            inv.on_light(conn, payload)
        }
    }

    pub fn on_voice_preferences(&mut self, conn: ConnectionId, payload: &[u8]) -> bool {
        let [flags] = payload else { return false };
        self.voice.set_flags(conn, *flags);
        true
    }

    /// `OverwatchSettingsController.ProcessMessage`: the overwatch window's voice settings.
    pub fn on_overwatch_settings(&mut self, conn: ConnectionId, payload: &[u8]) -> bool {
        let mut r = NetworkReader::new(payload);
        let (Ok(spatial), Ok(disabled), Ok(player_info), Ok(hitreg)) =
            (r.read_bool(), r.read_u32(), r.read_bool(), r.read_bool())
        else {
            return false;
        };
        if r.remaining() != 0 {
            return false;
        }
        // The two HUD flags feed the client's info and hitreg windows only;
        // `ServerHitRegEnabled` is never read by the server.
        let _ = (player_info, hitreg);
        // `hub.roleManager.CurrentRole is OverwatchRole { VoiceModule: OverwatchVoiceModule }`.
        if !self
            .roles
            .get(&conn)
            .is_some_and(|r| r.role == role::OVERWATCH)
        {
            return true;
        }
        self.voice.set_overwatch(conn, disabled, spatial);
        true
    }

    /// `VoiceTransceiver.ServerReceiveMessage`. Treat the Opus frame as opaque bytes.
    pub fn on_voice(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
        verified: impl Fn(ConnectionId) -> bool,
    ) -> bool {
        let Some(frame) = voice::Frame::read(payload) else {
            return false;
        };
        let Some(channel) = frame.channel else {
            return true;
        };
        let Some((handle, speaker)) = players.get(conn).zip(self.roles.get(&conn)) else {
            return true;
        };
        let Some(role) = VoiceRole::for_role(speaker.role) else {
            return true;
        };
        if !server.is_ready(conn)
            || !verified(conn)
            || handle.player_id != frame.speaker
            || frame.opus.is_empty()
        {
            return true;
        }
        // VoiceTransceiver.ServerReceiveMessage: the rate limit runs before the channel and
        // mute checks.
        if !self.voice.check_rate_limit(conn, now) || self.is_muted(conn) {
            return true;
        }
        let radio_usable = self
            .inventories
            .as_ref()
            .is_some_and(|i| i.radio_usable(conn));
        let sent = {
            let ctx = voice::SendContext {
                has_radio: radio_usable,
                scp939: speaker.role == role::SCP_939,
                scp1576_receiver: self.scp1576.is_receiver(conn),
                scp079_can_transmit: self.scp079.get(&conn).is_none_or(|s| !s.lost(now)),
                scp3114_disguised: self.scp3114_disguised(conn),
            };
            let Some(sent) = role.validate_send(channel, &ctx) else {
                return true;
            };
            sent
        };
        self.voice.set_channel(conn, sent, now);
        let summary = self.summary.as_ref().is_some_and(|s| s.end.showing());
        let round_started = self.round_started();
        // Intercom.CheckPerms(speaker) is the same for every listener.
        let intercom = self.intercom_permits(conn, speaker.position);
        // `speaker.roleManager.CurrentRole is SpectatorRole`: overwatch derives from it too.
        let speaker_is_spectator = matches!(
            VoiceRole::for_role(speaker.role),
            Some(VoiceRole::Spectator | VoiceRole::Overwatch)
        );
        let speaker_fpc = crate::roles::is_fpc(speaker.role);
        // `GetActiveFlags` raises `Scp268` while the speaker's `Invisible` effect is on.
        let speaker_invisible =
            self.effects
                .active(conn, crate::effects::Effect::Invisible, self.simulation_now);
        let mut packets: HashMap<voice::Channel, Vec<u8>> = HashMap::new();
        for &target in &self.order {
            #[cfg(feature = "profiling")]
            let voice_check =
                sl_profiling::begin(sl_profiling::Scope::new("voice_recipient_check", "voice"));
            if target == conn
                || target == HOST_CONNECTION
                || !server.is_ready(target)
                || !verified(target)
            {
                continue;
            }
            let Some(listener) = self.roles.get(&target) else {
                continue;
            };
            let Some(role) = VoiceRole::for_role(listener.role) else {
                continue;
            };
            // `StandardScpVoiceModule.CheckProximity` of SCP-079 measures from its camera.
            let listener_fpc = crate::roles::is_fpc(listener.role);
            // `observer.GetCurrentZone() == FacilityZone.Surface` picks the visibility range.
            let listener_on_surface = speaker_fpc
                && listener_fpc
                && self.rooms.zone_at(listener.position, self.physics.as_ref())
                    == crate::zones::zone::SURFACE;
            let proximity_visible = if listener.role == role::SCP_079 {
                // The drone hears proximity within 110 m of its current camera.
                self.scp079
                    .get(&target)
                    .and_then(|s| self.scp079_cameras.position_of(s.camera))
                    .is_some_and(|camera| {
                        sqr_distance(camera, speaker.position)
                            <= voice::SCP_PROXIMITY_RANGE * voice::SCP_PROXIMITY_RANGE
                    })
            } else {
                voice::proximity_visible(&voice::VisibilityContext {
                    speaker_invisible,
                    // `FpcVisibilityController.IgnoredFlags` of the listener's controller.
                    listener_scp1344: self.effects.active(
                        target,
                        crate::effects::Effect::Scp1344,
                        self.simulation_now,
                    ),
                    speaker_fpc,
                    listener_fpc,
                    speaker: speaker.position,
                    listener: listener.position,
                    listener_on_surface,
                })
            };
            let ctx = voice::ReceiveContext {
                flags: self.voice.flags(target),
                round_started,
                summary,
                intercom,
                proximity_visible,
                scp1576_receiver: self.scp1576.is_receiver(target),
                speaker_is_spectator,
                overwatch_disabled: self.voice.overwatch_disabled(target),
                overwatch_spatial: self.voice.overwatch_spatial(target),
            };
            let Some(received) = role.receive(sent, &ctx) else {
                continue;
            };
            #[cfg(feature = "profiling")]
            drop(voice_check);
            let packet = packets.entry(received).or_insert_with(|| {
                #[cfg(feature = "profiling")]
                let _packing = sl_profiling::begin(sl_profiling::Scope::new("voice_pack", "voice"));
                frame.pack(received)
            });
            #[cfg(feature = "profiling")]
            let _sending =
                sl_profiling::begin(sl_profiling::Scope::new("voice_send_packed", "voice"));
            server.send_packed(target, packet, RELIABLE, now);
        }
        true
    }

    fn send_radio_positions(
        &self,
        players: &Players,
        server: &mut MirrorServer,
        ready_clients: &[(ConnectionId, String)],
        now: f64,
    ) {
        let Some(inv) = &self.inventories else { return };
        for conn in self
            .voice
            .radio_speakers(now)
            .filter(|c| inv.radio_usable(*c))
        {
            let Some((handle, fpc)) = players.get(conn).zip(self.fpc.get(&conn)) else {
                continue;
            };
            let packet = voice::radio_position(handle.player_id, fpc.position.waypoint);
            for &(target, _) in ready_clients {
                if server.is_ready(target) {
                    server.send_packed(target, &packet, RELIABLE, now);
                }
            }
        }
    }

    pub fn on_usable(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        self.on_usable_with_simulation(conn, payload, server, now, now)
    }

    pub fn on_usable_with_simulation(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        server: &mut MirrorServer,
        now: f64,
        simulation_now: f64,
    ) -> bool {
        let role = self.roles.get(&conn).map_or(role::NONE, |r| r.role);
        // A disguised SCP-3114 carries items but cannot use them (ItemPrimaryAction);
        // the strangled victim cannot either (ItemUsage).
        let blocked = self.scp3114_blocks_primary(conn) || self.scp3114_strangle_victim(conn);
        let usable = crate::roles::is_human(role)
            || (role == crate::scp3114::ROLE && self.scp3114_disguised(conn));
        if !usable {
            return true;
        }
        if blocked {
            // Validate the shape (status byte + serial) so a malformed message disconnects.
            return payload.len() == 3 && payload[0] <= 1;
        }
        let held = self.inventories.as_ref().and_then(|i| i.current(conn));
        if self.has_severed_hands(conn)
            || held.is_some_and(|(_, item)| item == crate::inventory::item::SCP330)
        {
            return payload.len() == 3 && payload[0] <= 1;
        }
        if held.is_some_and(|(_, item)| item == crate::inventory::item::SCP1344) {
            return self.on_visor_use(conn, payload, server, now);
        }
        if held.is_some_and(|(_, item)| item == crate::inventory::item::SCP1576) {
            return match self.scp1576.request(conn, payload, held, now) {
                Ok(None) => true,
                Ok(Some(crate::scp1576::Request::Start(serial))) => {
                    self.broadcast_use(serial, true, server, now);
                    true
                }
                Ok(Some(crate::scp1576::Request::Cooldown(serial, remaining))) => {
                    server.send_packed(
                        conn,
                        &crate::scp1576::cooldown_message(serial, remaining),
                        RELIABLE,
                        now,
                    );
                    true
                }
                Err(_) => false,
            };
        }
        if held.is_some_and(|(_, item)| item == crate::inventory::item::SCP268) {
            return match self.scp268.request(conn, payload, held, now) {
                Ok(None) => true,
                Ok(Some(crate::scp268::Request::Start(serial))) => {
                    self.broadcast_use(serial, true, server, now);
                    true
                }
                Ok(Some(crate::scp268::Request::Cancel(serial))) => {
                    self.broadcast_use(serial, false, server, now);
                    true
                }
                Ok(Some(crate::scp268::Request::Cooldown(serial, remaining))) => {
                    if conn != HOST_CONNECTION && server.is_ready(conn) {
                        server.send_packed(
                            conn,
                            &crate::scp268::cooldown_message(serial, remaining),
                            RELIABLE,
                            now,
                        );
                    }
                    true
                }
                Err(_) => false,
            };
        }
        let speed_mult = held.map_or(1.0, |(_, item)| {
            crate::scp1853::usable_speed_multiplier(
                self.effects.intensity(conn, Status::Scp1853),
                item,
            )
        });
        let transition = match self.medicines.request_with_clocks(
            conn,
            payload,
            held,
            speed_mult,
            now,
            simulation_now,
        ) {
            Ok(t) => t,
            Err(_) => return false,
        };
        if let Some((serial, start)) = transition {
            if let Some(inv) = &mut self.inventories {
                inv.use_lock(serial, start.then_some(false));
            }
            self.broadcast_use(serial, start, server, now);
        }
        true
    }

    fn broadcast_use(&self, serial: u16, start: bool, server: &mut MirrorServer, now: f64) {
        let message = crate::medicines::status_message(serial, start);
        for &conn in &self.order {
            if conn != HOST_CONNECTION {
                server.send_packed(conn, &message, RELIABLE, now);
            }
        }
    }

    fn update_medicines(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        simulation_now: f64,
        simulation_dt: f32,
    ) {
        let held = self
            .roles
            .iter()
            .filter(|(_, r)| crate::roles::is_human(r.role))
            .filter(|(c, _)| !self.scp953_grappled(**c))
            .filter_map(|(&c, _)| Some((c, self.inventories.as_ref()?.current(c)?)))
            .collect();
        // AhpStat.Update: processes decay (or wait out their sustain) every frame.
        let decaying: Vec<ConnectionId> = self
            .health
            .iter()
            .filter(|(_, h)| h.ahp.is_active())
            .map(|(&c, _)| c)
            .collect();
        for c in decaying {
            if let Some(h) = self.health.get_mut(&c) {
                h.ahp.update(simulation_dt);
                if h.ahp.synced() != h.ahp.sent {
                    self.send_health(c, players, server, now);
                }
            }
        }
        let effects = &self.effects;
        let events =
            self.medicines
                .advance_with_speeds(&held, now, simulation_now, |conn, item| {
                    Some(f64::from(crate::scp1853::usable_speed_multiplier(
                        effects.intensity(conn, Status::Scp1853),
                        item,
                    )))
                });
        for event in events {
            use crate::medicines::Event;
            let heal = match event {
                Event::Activated(c, s, item) => {
                    if let Some(inv) = &mut self.inventories {
                        inv.use_lock(s, Some(true));
                    }
                    self.effects.use_medicine(c, item, now, players, world);
                    if Self::cola_effect(item).is_some() {
                        self.activate_cola(c, item, players, world);
                    } else if item == crate::inventory::item::ADRENALINE {
                        // `Adrenaline.OnEffectsActivated`: after `UseMedicalItem`, the
                        // amnestic cloud's vision overlay is disabled.
                        self.effects
                            .disable(c, Status::AmnesiaVision, players, world);
                        // `Adrenaline.OnEffectsActivated`: Invigorated uses addDuration: true.
                        self.effects.extend_state(
                            c,
                            Status::Invigorated,
                            1,
                            8.0,
                            simulation_now,
                            players,
                            world,
                        );
                        // Sent with the next movement update.
                        if let Some(m) = self.motors.get_mut(&c) {
                            m.set_stamina(1.0);
                        }
                    } else if item == crate::inventory::item::SCP1853 {
                        self.on_scp1853_used(c, simulation_now, players, world);
                    } else if item == crate::inventory::item::SCP021J {
                        self.on_scp021_j(c, players, world, server, now);
                    }
                    let (instant, ahp) = self
                        .medicines
                        .configs
                        .get(&item)
                        .map_or((0.0, 0.0), |c| (c.instant_heal, c.ahp));
                    if ahp > 0.0
                        && let Some(h) = self.health.get_mut(&c)
                    {
                        h.ahp.add(ahp);
                        self.send_health(c, players, server, now);
                    }
                    (instant > 0.0).then_some((c, instant))
                }
                Event::Heal(c, hp) => Some((c, hp)),
                Event::Consume(c, s) => {
                    if self
                        .inventories
                        .as_ref()
                        .and_then(|inv| inv.item_by_serial(c, s))
                        .is_some_and(crate::scp244::is_jar)
                    {
                        if let Some(inv) = self.inventories.as_mut() {
                            inv.use_lock(s, None);
                        }
                        self.drop_jar(c, s, true, players, world, server, now);
                    } else if let Some(inv) = &mut self.inventories {
                        inv.consume(c, s, players, world, server, now);
                    }
                    None
                }
                Event::Cancel(_, s) => {
                    if let Some(inv) = &mut self.inventories {
                        inv.use_lock(s, None);
                    }
                    self.broadcast_use(s, false, server, now);
                    None
                }
            };
            if let Some((c, hp)) = heal
                && let Some(h) = self.health.get_mut(&c)
            {
                h.health = (h.health + hp).min(h.max_health);
                self.send_health(c, players, server, now);
            }
        }
    }

    /// One `Scp1576Item` event: the effect at the end of the use, or the stop with its
    /// cooldown message.
    #[allow(clippy::too_many_arguments)]
    fn apply_scp1576_event(
        &mut self,
        event: crate::scp1576::Event,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        simulation_now: f64,
    ) {
        match event {
            crate::scp1576::Event::Transmitting(conn) => {
                // `ServerOnUsingCompleted`: `Effect.ServerSetState(1, 32f)`.
                self.effects.set_state(
                    conn,
                    Status::Scp1576,
                    1,
                    crate::scp1576::EFFECT_DURATION,
                    simulation_now,
                    players,
                    world,
                );
            }
            crate::scp1576::Event::Stop(conn, serial) => {
                // `Scp1576Item.ServerStopTransmitting`.
                self.effects.disable(conn, Status::Scp1576, players, world);
                self.scp1576.start_cooldown(serial, now);
                self.broadcast_use(serial, false, server, now);
                if conn != HOST_CONNECTION && server.is_ready(conn) {
                    server.send_packed(
                        conn,
                        &crate::scp1576::cooldown_message(serial, crate::scp1576::USE_COOLDOWN),
                        RELIABLE,
                        now,
                    );
                }
            }
            crate::scp1576::Event::WarningStart(_) => {
                self.send_spectator_warning(false, server, now);
            }
            crate::scp1576::Event::WarningStop => {
                self.send_spectator_warning(true, server, now);
            }
        }
    }

    /// `Scp1576SpectatorWarningHandler.SendMessage`: the warning is only for clients whose
    /// current role is `SpectatorRole`, not for the headset owner or other living players.
    fn send_spectator_warning(&self, is_stop: bool, server: &mut MirrorServer, now: f64) {
        let message = crate::scp1576::spectator_warning_message(is_stop);
        for &conn in &self.order {
            if conn != HOST_CONNECTION
                && server.is_ready(conn)
                && self
                    .roles
                    .get(&conn)
                    .is_some_and(|r| r.role == role::SPECTATOR)
            {
                server.send_packed(conn, &message, RELIABLE, now);
            }
        }
    }

    /// `Scp1576Item.OnHolstered` when a held headset leaves the hands (drop, holster, removal):
    /// the server runs `ServerStopTransmitting` before the item is destroyed or deselected, so
    /// the cancel reaches the owner ahead of the inventory refresh that removes the instance.
    /// The official client's `OnHolstered` calls the server-only `ServerStopTransmitting` with no
    /// `NetworkServer.active` guard, so a `TargetRefreshItems` that destroys a still transmitting
    /// instance would throw on the client. Nothing happens unless this serial is held and in use.
    pub(crate) fn holster_scp1576(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let held = self
            .inventories
            .as_ref()
            .and_then(|inv| inv.current(conn))
            .is_some_and(|(s, t)| s == serial && t == crate::inventory::item::SCP1576);
        if held {
            self.reset_scp1576(conn, players, world, server, now);
        }
    }

    /// `Scp1576Item.OnHolstered` when the item leaves the hands for good (role change, death):
    /// the running use stops with its cooldown message.
    fn reset_scp1576(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if let Some(event) = self.scp1576.reset(conn) {
            self.apply_scp1576_event(event, players, world, server, now, self.simulation_now);
        }
    }

    /// `Scp1576Item.Update` (`UsableItemsController.Update` plus `EquipUpdate`), the effect's
    /// intensity and `Scp1576Item.RevalidateReceivers`, every frame.
    fn update_scp1576(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        simulation_now: f64,
    ) {
        let held: HashMap<ConnectionId, (u16, i32)> = self
            .order
            .iter()
            .filter_map(|&c| Some((c, self.inventories.as_ref()?.current(c)?)))
            .collect();
        for event in self.scp1576.advance(&held, now) {
            self.apply_scp1576_event(event, players, world, server, now, simulation_now);
        }
        // `Scp1576.OnEffectUpdate`: the intensity is the truncated TimeLeft.
        self.effects
            .follow_remaining_time(Status::Scp1576, simulation_now, players, world);
        let mut hubs = Vec::with_capacity(self.order.len());
        for &conn in &self.order {
            let Some(role) = self.roles.get(&conn) else {
                continue;
            };
            hubs.push(crate::scp1576::Hub {
                conn,
                alive: role.is_alive(),
                fpc: crate::roles::is_fpc(role.role),
                position: role.position,
                transmitting: self.effects.active(conn, Status::Scp1576, simulation_now),
            });
        }
        self.scp1576.revalidate(&hubs);
    }

    /// `server_tickrate`: positions go out at this rate, between 10 and 60 per second.
    pub fn set_tickrate(&mut self, tickrate: u32) {
        self.runtime.set_send_rate(tickrate);
    }

    /// Enables or disables the local diagnostic role trace. Off by default.
    pub fn set_role_trace(&mut self, on: bool) {
        self.role_trace.set_enabled(on);
    }

    /// Whether the local diagnostic role trace is enabled.
    pub fn role_trace_enabled(&self) -> bool {
        self.role_trace.enabled()
    }

    /// Clears the buffered role trace events.
    pub fn clear_role_trace(&mut self) {
        self.role_trace.clear();
    }

    /// Formatted role trace lines, optionally filtered by source/reason/role name.
    pub fn role_trace_lines(&self, filter: &str) -> Vec<String> {
        self.role_trace.lines(filter)
    }

    /// Attaches a diagnostic note to the next recorded role change. Consumed by that change.
    pub fn note_next_role_change(&mut self, note: &'static str) {
        self.trace_note = note;
    }

    /// The CASSIE clip database (`CassieTtsAnnouncer`'s `_clipDatabase`), from cassie.json.
    pub fn set_cassie_database(&mut self, database: crate::cassie::Database) {
        self.cassie.set_database(database);
    }

    /// `CassieTtsAnnouncer.TryGetDatabase`, for `cassiewords`.
    pub fn cassie_database(&self) -> Option<&crate::cassie::Database> {
        self.cassie.database()
    }

    /// `CassieAnnouncement.AddToQueue`.
    pub fn cassie_enqueue(&mut self, announcement: crate::cassie::Announcement) {
        self.cassie.enqueue(announcement);
    }

    /// The number of announcements waiting in `CassieAnnouncementDispatcher`'s queue.
    pub fn cassie_pending(&self) -> usize {
        self.cassie.pending()
    }

    /// `CassieAnnouncementDispatcher.ClearAll`: the empty payload silences the clients; the
    /// caller broadcasts the returned packet to every ready connection.
    pub fn cassie_clear(&mut self) -> Vec<u8> {
        self.cassie.clear_all()
    }

    /// `CassieAnnouncementDispatcher.UpdateQueue`: plays the next announcement when its turn
    /// comes and sends the payload to every authenticated client (`SendToAuthenticated`).
    fn update_cassie(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        ready_clients: &[(ConnectionId, String)],
        now: f64,
    ) -> Vec<Log> {
        let mut logs = Vec::new();
        let detonated = self.warhead.as_ref().is_some_and(|w| w.detonated());
        if let Some(payload) = self.cassie.update(now, detonated, &mut rand::thread_rng()) {
            let packet = payload.packet();
            for &(conn, _) in ready_clients {
                server.send_packed(conn, &packet, RELIABLE, now);
            }
        }
        let finished = self.cassie.take_finished();
        if finished.is_empty() {
            return logs;
        }
        // `CassieWaveAnnouncement` / `CassieScpTerminationAnnouncement` completion reaches
        // every held SCP-127 through the same outbox as the other voice RPCs.
        let owners: Vec<(u16, ConnectionId)> =
            self.inventories.as_ref().map_or_else(Vec::new, |inv| {
                inv.firearms
                    .scp127_serials()
                    .into_iter()
                    .filter_map(|serial| inv.owner_of(serial).map(|owner| (serial, owner)))
                    .collect()
            });
        for event in finished {
            if matches!(event, crate::cassie::Finished::Recontain) {
                logs.extend(self.on_recontainment_countdown_finished(players, world, server, now));
                continue;
            }
            for (serial, owner) in &owners {
                let ctx = self.firearm_owner_context(*owner, now);
                let (effects, item_type) = {
                    let Some(inv) = &mut self.inventories else {
                        break;
                    };
                    let effects = match event {
                        crate::cassie::Finished::Wave(faction) => inv.firearms.on_cassie_finished(
                            *serial,
                            crate::firearms::CassieFinished::Wave(faction),
                            &ctx,
                            now,
                        ),
                        crate::cassie::Finished::Termination(role) => {
                            inv.firearms.on_cassie_finished(
                                *serial,
                                crate::firearms::CassieFinished::Termination(role),
                                &ctx,
                                now,
                            )
                        }
                        crate::cassie::Finished::Recontain => {
                            unreachable!("handled before the SCP-127 owners")
                        }
                    };
                    (effects, crate::inventory::item::GUN_SCP127)
                };
                if let Some(inv) = &mut self.inventories {
                    inv.push_effects(*owner, *serial, item_type, effects);
                }
            }
        }
        logs
    }

    /// The message id of `ScpSpawnPreferences.SpawnPreferences`.
    pub fn preferences_id(&self) -> u16 {
        self.network.preferences_id
    }

    /// `ScpSpawnPreferences.OnMessageReceived`.
    pub fn on_preferences(&mut self, conn: ConnectionId, payload: &[u8]) -> bool {
        match Preferences::read(payload) {
            Some(p) => {
                self.preferences.insert(conn, p);
                true
            }
            None => false,
        }
    }

    /// The message id of a player's own movement.
    pub fn fpc_from_client_id(&self) -> u16 {
        self.network.fpc_from_client_id
    }

    /// The server's copy of a player's movement sync state, for inspection and tests.
    pub fn fpc_state(&self, conn: ConnectionId) -> Option<crate::fpc::FpcState> {
        self.fpc.get(&conn).copied()
    }

    /// `FpcFromClientMessage.ProcessMessage`: the player's own movement. With a motor the
    /// requested state and position wait for `update_movement`; the rotation applies now.
    pub fn on_fpc_from_client(&mut self, conn: ConnectionId, payload: &[u8]) -> bool {
        self.on_fpc_from_client_at(conn, payload, None)
    }

    /// Also records owner-thread dispatch time when explicit per-player packet tracing is enabled.
    pub fn on_fpc_from_client_at(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        now: Option<f64>,
    ) -> bool {
        let Some(state) = self.fpc.get_mut(&conn) else {
            return true;
        };
        let Ok(mut data) = SyncData::read(&mut NetworkReader::new(payload)) else {
            return false;
        };
        if let Some(motor) = self.motors.get_mut(&conn) {
            if let Some(raw) = data.position {
                let previous = motor.received().unwrap_or(state.position).waypoint;
                let mut next = raw;
                if self.waypoints.is_movable(raw.waypoint) {
                    let pos = self.waypoints.world(&raw);
                    if self.waypoints.cabin_contains(raw.waypoint, pos) == Some(false) {
                        // This last step is on the floor, not attached to the lift.
                        // Store its world point in its actual frame before the lift leaves.
                        next = self.waypoints.relative(pos);
                        data.position = Some(next);
                    }
                }
                let basis = if data.rotation.is_some() {
                    raw.waypoint
                } else {
                    previous
                };
                if basis != next.waypoint
                    && (self.waypoints.is_movable(basis)
                        || self.waypoints.is_movable(next.waypoint))
                {
                    let (h, v) = data.rotation.unwrap_or((state.rot_h, state.rot_v));
                    let yaw = self
                        .waypoints
                        .world_yaw(basis, f32::from(h) / 65535.0 * 360.0);
                    data.rotation = Some((
                        crate::roles::sync_horizontal(
                            self.waypoints.relative_yaw(next.waypoint, yaw),
                        ),
                        v,
                    ));
                }
            }
            if movement::motor_packet_trace(conn) {
                let ordinal = motor.next_trace_packet();
                eprintln!(
                    "motor packet trace conn={conn} dispatch_now={now:?} receive_ordinal={ordinal} wire_sequence=unavailable movement={} jump={} position={:?} rotation={:?}",
                    data.movement_state, data.custom, data.position, data.rotation
                );
            }
            motor.receive(data.movement_state, data.position, data.custom);
            if let Some((h, v)) = data.rotation {
                state.rot_h = h;
                state.rot_v = v;
            }
            return true;
        }
        data.apply(state);
        if data.position.is_some() {
            let world = self.waypoints.world(&state.position);
            if let Some(r) = self.roles.get_mut(&conn) {
                r.position = world;
            }
            self.record_position(conn, world, self.last_update.unwrap_or(0.0));
        }
        true
    }

    pub(crate) fn record_position(&mut self, conn: ConnectionId, position: Vec3, now: f64) {
        let waypoint = self.waypoints.relative(position).waypoint;
        let movable = self.waypoints.is_movable(waypoint).then_some(waypoint);
        let h = self.history.entry(conn).or_default();
        let sample = PositionSample {
            time: now,
            position,
            waypoint: movable,
        };
        // Several accepted poses may share the same server update time.
        if let Some(last) = h.back_mut().filter(|last| last.time == now) {
            *last = sample;
            return;
        }
        h.push_back(sample);
        while h
            .front()
            .is_some_and(|sample| sample.time < now - HISTORY_SECONDS)
            && h.len() > 2
        {
            h.pop_front();
        }
    }

    /// `FpcBacktracker`: where a player has been over the last `seconds`.
    pub(crate) fn recent_bounds(
        &self,
        conn: ConnectionId,
        position: Vec3,
        seconds: f64,
        now: f64,
    ) -> Bounds {
        let mut b = Bounds::point(position);
        if let Some(h) = self.history.get(&conn) {
            for sample in h {
                if sample.time >= now - seconds {
                    b.encapsulate(sample.position);
                }
            }
        }
        b
    }

    /// The velocity from the last two positions.
    pub(crate) fn velocity(&self, conn: ConnectionId) -> Vec3 {
        let Some(h) = self.history.get(&conn) else {
            return [0.0; 3];
        };
        let n = h.len();
        if n < 2 {
            return [0.0; 3];
        }
        let (first, last) = (h[n - 2], h[n - 1]);
        let dt = (last.time - first.time) as f32;
        if dt <= 0.0 || dt > 0.5 {
            return [0.0; 3];
        }
        scale(sub(last.position, first.position), 1.0 / dt)
    }

    /// `FpcMotor.Velocity` is updated on every server frame, including stationary frames.
    /// Position history stores only movement, so an older sample must not give a stationary
    /// corpse the velocity from an earlier frame.
    fn ragdoll_velocity(&self, conn: ConnectionId) -> Vec3 {
        let last_sample = self.history.get(&conn).and_then(|history| history.back());
        match (last_sample, self.last_update) {
            (Some(sample), Some(last_frame)) if sample.time >= last_frame => self.velocity(conn),
            _ => [0.0; 3],
        }
    }

    fn sampled_velocity(&self, conn: ConnectionId, now: f64) -> Vec3 {
        // Average several FPC position deltas. A stopped player stops sending position changes.
        const SAMPLE_WINDOW: f64 = 0.1;
        let Some(history) = self.history.get(&conn) else {
            return [0.0; 3];
        };
        let Some(&last) = history.back() else {
            return [0.0; 3];
        };
        if now - last.time > SAMPLE_WINDOW {
            return [0.0; 3];
        }
        let Some(&first) = history
            .iter()
            .rev()
            .take_while(|sample| last.time - sample.time <= SAMPLE_WINDOW)
            .last()
        else {
            return [0.0; 3];
        };
        let dt = (last.time - first.time) as f32;
        if dt > 0.0 {
            scale(sub(last.position, first.position), 1.0 / dt)
        } else {
            [0.0; 3]
        }
    }

    pub fn on_disconnected(&mut self, conn: ConnectionId, net_id: Option<u32>) {
        self.scp953_snapshot_receivers.remove(&conn);
        self.lifecycle
            .record(crate::resources::LifecycleEvent::PlayerDisconnected);
        self.dummy_followers
            .retain(|dummy, target| *dummy != conn && *target != conn);
        self.forget_dummy_keys(conn);
        self.facility.forget(conn);
        // `ReferenceHub.OnPlayerRemoved` of the hidden set and the obfuscation permission.
        self.spectating.forget_hidden(conn);
        self.gameplay_data.remove(&conn);
        if let Some(net_id) = net_id {
            self.spectating.on_disconnected(conn, net_id);
        }
        self.disarming.forget(conn);
        self.searches.forget(conn);
        self.admin_toys.forget(conn);
        self.display_canvases.forget_connection(conn);
        self.sss_forget(conn);
        self.reset_candy(conn);
        self.cold.remove(&conn);
        self.forget_visor(conn);
        if let Some(net_id) = net_id {
            self.scp1344_synced.remove(&net_id);
        }
        self.medicines.reset(conn);
        self.scp1576.reset(conn);
        self.scp268.reset(conn);
        self.effects.forget(conn);
        self.pocket_dimension.forget(conn);
        self.hume_shield.forget(conn);
        self.shields.forget(conn);
        self.scp1853.reset(conn);
        self.friendly_fire.forget(conn);
        self.player_meta.forget(conn, net_id);
        self.rooms.forget(conn);
        self.grenades.held.remove(&conn);
        self.voice.on_disconnected(conn);
        if let Some(inv) = &mut self.inventories {
            inv.on_disconnected(conn);
        }
        // `ReferenceHub.OnBeforePlayerDestroyed`: every SCP-127 forgets this friend.
        if let Some(net_id) = net_id
            && let Some(inv) = &mut self.inventories
        {
            inv.firearms.scp127_clear_player(net_id);
        }
        if let Some(p) = &self.scp173_params {
            let now = self.last_update.unwrap_or(0.0);
            for (owner, s) in &mut self.scp173 {
                for a in s.on_player_removed(p, conn, now) {
                    self.pending_actions.push((*owner, a));
                }
            }
        }
        self.scp173.remove(&conn);
        // `ReferenceHub.OnPlayerRemoved`: the sense sets, the resurrection counter and the
        // corpse ownership of the leaving player.
        for s in self.scp049.values_mut() {
            s.on_player_removed(conn);
        }
        for s in self.scp096.values_mut() {
            s.on_player_removed(conn);
        }
        self.scp049.remove(&conn);
        self.scp0492.remove(&conn);
        self.scp096.remove(&conn);
        self.scp096_shield_blocked.remove(&conn);
        self.scp106.remove(&conn);
        self.scp953_queue_gone_disconnect(conn, net_id);
        self.scp953.remove(&conn);
        self.detach_scp939_cloud(conn);
        for state in self.scp939.values_mut() {
            state.mimicry.forget(conn);
            if let Some(cloud) = &mut state.cloud {
                cloud.forget_player(conn);
            }
        }
        for (_, cloud) in &mut self.detached_scp939_clouds {
            cloud.forget_player(conn);
        }
        self.resurrections.remove(&conn);
        self.cardiac_attacker.remove(&conn);
        self.corroding_attacker.remove(&conn);
        self.scp1509_save_at.remove(&conn);
        self.zombie_health.remove(&conn);
        for record in self.ragdoll_records.values_mut() {
            if record.owner == Some(conn) {
                record.owner = None;
            }
        }
        self.scp079_on_disconnected(conn);
        self.scp079_player_ids.remove(&conn);
        self.scp079_net_ids.remove(&conn);
        // SCP-3114 strangle holds on the leaving player end with the TargetKilled RPC;
        // queue the actions for the next update (on_disconnected has no world/server).
        if let Some(p) = self.scp3114_params.clone() {
            let now = self.last_update.unwrap_or(0.0);
            let owners: Vec<ConnectionId> = self.scp3114.keys().copied().collect();
            for owner in owners {
                if let Some(mut state) = self.scp3114.remove(&owner) {
                    let mut out = Vec::new();
                    state.on_player_removed(&p, &self.context(now), conn, now, &mut out);
                    self.scp3114.insert(owner, state);
                    for action in out {
                        self.pending_scp3114_actions.push((owner, action));
                    }
                }
            }
        }
        self.scp3114.remove(&conn);
        self.scp3114_history.forget(conn);
        self.scp953_queue_gone_disconnect(conn, net_id);
        self.scp953.remove(&conn);
        self.scp1507.remove(&conn);
        self.pending_actions.retain(|(c, _)| *c != conn);
        self.pending_scp049_actions.retain(|(c, _)| *c != conn);
        self.scp079_pending_signal_loss.retain(|(c, _)| *c != conn);
        self.motor_trace_last.remove(&conn);
        for damaged in self.scp018_damaged.values_mut() {
            damaged.remove(&conn);
        }
        self.scp018_damaged.retain(|_, damaged| !damaged.is_empty());
        self.pending_scp3114_actions.retain(|(c, _)| *c != conn);
        self.history.remove(&conn);
        self.hitbox_motion.remove(&conn);
        self.x_screen_edges.remove(&conn);
        self.nicknames.remove(&conn);
        self.scales.remove(&conn);
        self.admin_flags.remove(&conn);
        self.mute_flags.remove(&conn);
        self.remove_intercom_override(conn);
        self.noclip_permitted.remove(&conn);
        self.health.remove(&conn);
        self.pending_firearm_sync.retain(|c| *c != conn);
        self.fpc.remove(&conn);
        self.motors.remove(&conn);
        self.gravities.remove(&conn);
        self.sent.remove(&conn);
        self.clear_sent_position(conn);
        self.roles.remove(&conn);
        self.role_started_at.remove(&conn);
        self.pit_contacts.remove(&conn);
        self.previous_wave.remove(&conn);
        self.scp_damage_steps.remove(&conn);
        self.preferences.remove(&conn);
        self.pending_stats.retain(|c| *c != conn);
        self.order.retain(|c| *c != conn);
        self.pending_pack.retain(|c| *c != conn);
        self.reserve_last_sent.remove(&conn);
    }

    /// `ForceRoundStart` (the `forcestart` command).
    pub fn force_start(&mut self, world: &mut World, now: f64) -> bool {
        match self.round.force_start() {
            Some(RoundEvent::Timer(t)) => {
                self.set_timer(world, t, now);
                true
            }
            _ => false,
        }
    }

    fn set_timer(&mut self, world: &mut World, value: i16, now: f64) {
        let Some((net_id, template)) = &self.round_start else {
            return;
        };
        let template = template.clone();
        if let Some(object) = world.get_mut(*net_id) {
            let _ = set_sync_var(
                &self.schema,
                &template,
                object,
                ROUND_START,
                "Timer",
                json!(value),
            );
        }
        // 15.0 `RoundStart.StartTimer`: the countdown start timestamp at Timer=-1.
        if value == -1
            && let Some(object) = world.get_mut(*net_id)
        {
            let _ = set_sync_var(
                &self.schema,
                &template,
                object,
                ROUND_START,
                "RoundStartTimestamp",
                json!(now),
            );
        }
    }

    /// A player became a ready client (authenticated, or joined in offline mode):
    /// `RoleAssigner.CheckLateJoin`.
    pub fn on_ready_client(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Option<Log> {
        self.send_locker_late_join(conn, server, now);
        self.send_scp953_late_join(conn, players, server, now);
        // 15.0 `SendElapsedTime` on player added.
        if self.decontamination.is_some() {
            let elapsed = self
                .decontamination
                .as_ref()
                .and_then(|d| d.elapsed(now))
                .unwrap_or(0.0) as f32;
            let msg = pack(
                message_id("LightContainmentZoneDecontamination.DecontaminationElapsedMessage"),
                &elapsed.to_le_bytes(),
            );
            server.send_packed(conn, &msg, RELIABLE, now);
        }
        self.send_wave_state(conn, server, None, now);
        // `SpectatableVisibilityManager.OnPlayerAdded`: the hidden players this client missed.
        self.send_hidden_spectatables(conn, players, server, now);
        // `FpcGravityController.OnPlayerAdded`: every gravity changed so far.
        self.send_gravities(conn, players, server, now);
        // SCP-079's `OnPlayerAdded` handlers: the new client gets the current state.
        self.scp079_send_initial(conn, players, server, now);
        // `Scp3114Identity.OnPlayerAdded`: the identity of every SCP-3114 so far.
        self.send_scp3114_identities(conn, players, server, now);
        // `FpcScaleController.OnPlayerAdded`: every FPC player's scale.
        self.send_scales(conn, players, server, now);
        self.started_at?;
        if self.roles.get(&conn).is_some_and(PlayerRole::is_alive) {
            return None;
        }
        let started = self.started_at?;
        let duplicate_dummy =
            players.is_dummy(conn) && std::mem::replace(&mut self.dummy_spawned_this_round, true);
        // Late joiners within late_join_time get the next human role; nobody does by default.
        let r = if !duplicate_dummy
            && self.summary.as_ref().is_none_or(|s| s.end.playing())
            && now - started <= self.config.late_join_time
        {
            role::CLASS_D
        } else {
            role::SPECTATOR
        };
        let reason = if duplicate_dummy {
            "late_join_duplicate_dummy"
        } else if r == role::CLASS_D {
            "late_join_class_d"
        } else {
            "late_join_spectator"
        };
        self.set_role_with_context(
            conn,
            r,
            players,
            world,
            server,
            now,
            &mut rand::thread_rng(),
            "on_player_added",
            reason,
        );
        if r != role::SPECTATOR {
            self.record_round_spawn(conn);
        }
        Some(format!("connection {conn} joined late: role {r}"))
    }

    /// Attach the Facility's `RoundSummary` scene identity.
    pub fn set_round_summary(&mut self, net_id: u32, template: ObjectTemplate, now: f64) {
        self.summary = Some(RoundSummary {
            net_id,
            template,
            end: RoundEnd::new(now),
        });
    }

    /// Set the native static `RoundSummary.RoundLock` flag; it does not cancel an active ending.
    pub fn set_round_locked(&mut self, locked: bool) -> bool {
        let Some(summary) = &mut self.summary else {
            return false;
        };
        summary.end.set_locked(locked);
        true
    }

    /// `RoundSummary.CancelRoundEnding` (separate from the static `RoundLock` flag).
    pub fn cancel_round_ending(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let Some(summary) = &mut self.summary else {
            return false;
        };
        if !summary.end.cancel_round_ending() {
            return false;
        }
        if let Some(component_index) = summary.template.behaviour_index(round_end::COMPONENT) {
            for signature in [round_end::HIDE, round_end::UNDIM] {
                world.send_rpc(
                    server,
                    RemoteCall {
                        net_id: summary.net_id,
                        component_index: component_index as u8,
                        function_hash: function_hash(signature),
                        payload: Vec::new(),
                    },
                    true,
                    RELIABLE,
                    now,
                );
            }
        }
        true
    }

    /// Set `RoundSummary.ExtraTargets`, the native extra living faction target count.
    pub fn set_extra_round_targets(&mut self, count: i32, world: &mut World) -> bool {
        let Some(summary) = &mut self.summary else {
            return false;
        };
        summary.end.set_extra_targets(count);
        if let Some(object) = world.get_mut(summary.net_id) {
            let _ = set_sync_var(
                &self.schema,
                &summary.template,
                object,
                round_end::COMPONENT,
                "_extraTargets",
                json!(summary.end.extra_targets()),
            );
        }
        true
    }

    pub fn take_restart_request(&mut self) -> bool {
        std::mem::take(&mut self.restart_requested)
    }

    /// Round role history and SCP tickets belong to the server, not to the Facility scene.
    pub fn carry_role_history(&mut self, previous: &mut Self) {
        self.assigner = std::mem::take(&mut previous.assigner);
    }

    fn record_round_spawn(&mut self, conn: ConnectionId) {
        let team = self.team_of(conn) as u8;
        if let Some(summary) = &mut self.summary {
            summary.end.starting.add_start_role(team);
        }
    }

    fn sync_round_target_count(&self, world: &mut World) {
        let Some(summary) = &self.summary else {
            return;
        };
        let mut class_list = ClassList::default();
        for (&conn, state) in &self.roles {
            class_list.add(state.role, self.team_of(conn) as u8);
        }
        if let Some(object) = world.get_mut(summary.net_id) {
            let _ = set_sync_var(
                &self.schema,
                &summary.template,
                object,
                round_end::COMPONENT,
                "_targetCount",
                json!(class_list.targets()),
            );
        }
    }

    fn update_escapes(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        ready_clients: &[(ConnectionId, String)],
        now: f64,
    ) -> Vec<Log> {
        if self.summary.as_ref().is_some_and(|s| !s.end.playing()) {
            return Vec::new();
        }
        let mut logs = Vec::new();
        for &(conn, _) in ready_clients {
            let Some((state, started)) = self.roles.get(&conn).zip(self.role_started_at.get(&conn))
            else {
                continue;
            };
            let alive_time = now - started;
            let Some(scenario) = Scenario::for_player(state.role, state.position, alive_time)
                .and_then(|s| {
                    s.restrained(
                        self.is_disarmed(conn),
                        self.config.cuffed_escape_changes_team,
                    )
                })
            else {
                continue;
            };
            server.send_packed(conn, &scenario.message(alive_time), RELIABLE, now);
            if let Some(summary) = &mut self.summary {
                match scenario {
                    Scenario::ClassD => summary.end.escaped_class_ds += 1,
                    Scenario::Scientist => summary.end.escaped_scientists += 1,
                    Scenario::CuffedClassD | Scenario::CuffedScientist => {}
                }
            }
            let role = scenario.new_role();
            // EscapeObjective: the footprint reports negative time; the wave timer advances positively.
            let (wave, time) = match scenario {
                Scenario::ClassD => (Wave::Chaos, -20.0),
                Scenario::Scientist => (Wave::Ntf, -30.0),
                Scenario::CuffedClassD => (Wave::Ntf, -10.0),
                Scenario::CuffedScientist => (Wave::Chaos, -20.0),
            };
            self.waves.reward(wave, -time, 5.0);
            if let Some(actor) = self.objective_hub(conn) {
                self.send_objective(
                    crate::objectives::Completion::Escape {
                        actor: crate::objectives::HubFootprint::new(actor.nickname, role),
                        influence: 5.0,
                        time: time as f32,
                    },
                    server,
                    now,
                );
            }
            self.change_role(
                conn,
                role,
                players,
                world,
                server,
                now,
                &mut rand::thread_rng(),
                self.config.keep_items_after_escaping,
            );
            logs.push(format!(
                "connection {conn} escaped as {scenario:?}, now {}",
                role_name(role)
            ));
        }
        logs
    }

    /// Queue a primary wave from the server console, with the normal animation and token cost.
    pub fn force_wave(&mut self, wave: Wave) -> bool {
        self.summary.as_ref().is_none_or(|s| s.end.playing()) && self.waves.request(wave)
    }

    /// `WaveTimer.IsForcefullyPaused`, including the immediate authenticated-client update.
    pub fn set_wave_force_paused(
        &mut self,
        wave: Wave,
        paused: bool,
        server: &mut MirrorServer,
        now: f64,
    ) {
        self.waves.set_force_paused(wave, paused);
        let packet = self.waves.force_pause_packet(wave);
        for &conn in &self.order {
            if conn != HOST_CONNECTION && server.is_ready(conn) {
                server.send_packed(conn, &packet, RELIABLE, now);
            }
        }
    }

    pub fn wave_force_paused(&self, wave: Wave) -> bool {
        self.waves.force_paused(wave)
    }

    /// `NetworkServer.SendToReady` for a wave or influence update.
    fn broadcast_wave_update(&self, server: &mut MirrorServer, now: f64, packet: &[u8]) {
        for &conn in &self.order {
            if conn != HOST_CONNECTION && server.is_ready(conn) {
                server.send_packed(conn, packet, RELIABLE, now);
            }
        }
    }

    /// `WaveSetCommand.SetTimer`: `WaveTimer.AddTime` for signed input, `SetTime` otherwise.
    pub fn set_wave_timer(
        &mut self,
        wave: Wave,
        seconds: f64,
        relative: bool,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if relative {
            self.waves.add_time(wave, seconds);
        } else {
            self.waves.set_timer(wave, seconds);
        }
        let packet = self.waves.timer_update(wave);
        self.broadcast_wave_update(server, now, &packet);
    }

    /// `WaveSetCommand.SetTokens`, including the relative form and the 0..=int.MaxValue clamp.
    pub fn set_wave_tokens(
        &mut self,
        wave: Wave,
        tokens: i32,
        relative: bool,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let value = if relative {
            self.waves.tokens(wave).saturating_add(tokens)
        } else {
            tokens
        };
        self.waves.set_tokens(wave, value);
        let packet = self.waves.tokens_update(wave);
        self.broadcast_wave_update(server, now, &packet);
    }

    /// `WaveSetCommand.SetPause`: `WaveTimer.Pause(duration)` on the selected wave only.
    pub fn set_wave_pause(
        &mut self,
        wave: Wave,
        seconds: f64,
        server: &mut MirrorServer,
        now: f64,
    ) {
        self.waves.pause(wave, now, seconds);
        let packet = self.waves.pause_update(wave, now);
        self.broadcast_wave_update(server, now, &packet);
    }

    /// `WaveSetCommand.PlayAnimation`: the trigger update without a server-side animation.
    /// The same `UpdateMessageFlags.Trigger` is the only client-side command observed to start the
    /// OH-58D's `Play` transition; the link is documented in `docs/qa-physics-round2.md`.
    pub fn trigger_wave_animation(&mut self, wave: Wave, server: &mut MirrorServer, now: f64) {
        if let Some(chopper) = self.chopper.as_mut() {
            chopper.play();
        }
        let packet = self.waves.trigger_update(wave);
        self.broadcast_wave_update(server, now, &packet);
    }

    /// `WaveSetCommand.SetInfluence`: `FactionInfluenceManager.Set` for the target faction.
    pub fn set_wave_influence(
        &mut self,
        wave: Wave,
        influence: f32,
        relative: bool,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let value = if relative {
            self.waves.influence(wave) + influence
        } else {
            influence
        };
        self.waves.set_influence(wave, value.clamp(0.0, f32::MAX));
        let packet = self.waves.influence_update(wave);
        self.broadcast_wave_update(server, now, &packet);
    }

    /// `SpawnableWaveBase.CreateDebugString`, with `WaveTimer.IsPaused`'s deadman branch.
    pub fn wave_debug(&self, wave: Wave, now: f64) -> respawn::WaveDebug {
        let base_paused =
            self.waves.pause_time_left(wave, now) > 0.0 || self.waves.tokens(wave) <= 0;
        self.waves.debug(
            wave,
            self.order.len(),
            now,
            base_paused || self.wave_deadman_paused(),
        )
    }

    fn wave_deadman_paused(&self) -> bool {
        self.deadman.sequence_active() && !self.warhead.as_ref().is_some_and(|w| w.detonated())
    }

    fn send_wave_state(
        &self,
        conn: ConnectionId,
        server: &mut MirrorServer,
        event: Option<respawn::Event>,
        now: f64,
    ) {
        for wave in Wave::ALL {
            for packet in self.waves.packets(wave, event, now) {
                server.send_packed(conn, &packet, RELIABLE, now);
            }
        }
    }

    /// `WaveSpawner.SpawnWave` and its post-spawn bookkeeping, shared by timed and forced
    /// spawns. The caller sends the wave updates.
    #[allow(clippy::too_many_arguments)]
    fn spawn_wave_now(
        &mut self,
        wave: Wave,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        ready_clients: &[(ConnectionId, String)],
        now: f64,
    ) -> usize {
        let mut rng = rand::thread_rng();
        let mut ranked: Vec<_> = ready_clients
            .iter()
            .filter_map(|(c, _)| {
                self.roles
                    .get(c)
                    .is_some_and(|r| r.role == role::SPECTATOR)
                    .then_some(*c)
            })
            .map(|c| {
                // WaveSpawner.CalculatePriority: 15 seconds per point, 3 for prior faction.
                let active = self.role_started_at.get(&c).map_or(0.0, |t| now - t);
                let same_team = if self.previous_wave.get(&c) == Some(&wave.primary()) {
                    3.0
                } else {
                    0.0
                };
                (c, active / 15.0 + same_team + rng.gen_range(0.0..0.25))
            })
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        ranked.truncate(self.waves.capacity(wave, self.order.len()));
        ranked.shuffle(&mut rng);
        let count = ranked.len();
        if count > 0
            && wave.primary() == Wave::Ntf
            && let Some(packet) = self.unit_names.add(&mut rng)
        {
            for &conn in &self.order {
                if server.is_ready(conn) {
                    server.send_packed(conn, &packet, RELIABLE, now);
                }
            }
        }
        self.active_wave = Some(wave);
        for ((conn, _), role) in ranked.into_iter().zip(wave.roles(count)) {
            self.set_role_with_context(
                conn,
                role,
                players,
                world,
                server,
                now,
                &mut rng,
                "wave",
                wave.as_str(),
            );
        }
        self.active_wave = None;
        if count > 0 {
            let scps = self
                .roles
                .values()
                .filter(|r| {
                    self.spawnpoints.team(r.role as i32) == Some(team::SCPS as i32)
                        && r.role != role::SCP_049_2
                })
                .count();
            let callsign = self.unit_names.current_name();
            // WaveAnnouncementBase.PlayAnnouncement: the wave announcement is queued
            // (default priority 0, glitch scale 1), not sent at once.
            let payload =
                crate::announcements::wave_payload(wave, callsign.as_deref(), scps, count);
            use crate::firearms::scp127_voice::faction;
            let faction = if wave.primary() == Wave::Ntf {
                faction::FOUNDATION_STAFF
            } else {
                faction::FOUNDATION_ENEMY
            };
            self.cassie_enqueue(
                crate::cassie::Announcement::new(payload, 0.0, 1.0).with_wave_faction(faction),
            );
        }
        let remaining = ready_clients
            .iter()
            .filter(|(c, _)| self.roles.get(c).is_some_and(|r| r.role == role::SPECTATOR))
            .count();
        self.waves
            .complete_spawn_with_spectators(wave, count, remaining);
        count
    }

    /// `WaveManager.Spawn`: immediate spawn without animation, token or enable checks.
    #[allow(clippy::too_many_arguments)]
    pub fn force_spawn_wave(
        &mut self,
        wave: Wave,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        ready_clients: &[(ConnectionId, String)],
        now: f64,
    ) -> usize {
        let count = self.spawn_wave_now(wave, players, world, server, ready_clients, now);
        let event = Some(respawn::Event::Spawn(wave));
        for &(conn, _) in ready_clients {
            if server.is_ready(conn) {
                self.send_wave_state(conn, server, event, now);
            }
        }
        count
    }

    fn update_waves(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        ready_clients: &[(ConnectionId, String)],
        now: f64,
    ) -> Option<Log> {
        if self.summary.as_ref().is_some_and(|s| !s.end.playing()) {
            return None;
        }
        let spectators: Vec<_> = ready_clients
            .iter()
            .filter_map(|(c, _)| {
                self.roles
                    .get(c)
                    .is_some_and(|r| r.role == role::SPECTATOR)
                    .then_some(*c)
            })
            .collect();
        let event = self.waves.advance_with_deadman_pause(
            now,
            !spectators.is_empty(),
            self.wave_deadman_paused(),
        );
        let log = match event {
            Some(respawn::Event::Trigger(wave)) => {
                self.deadman.on_wave_spawned(wave.is_mini());
                Some(format!("{wave:?} reinforcement wave incoming"))
            }
            Some(respawn::Event::Spawn(wave)) => {
                let count = self.spawn_wave_now(wave, players, world, server, ready_clients, now);
                Some(format!(
                    "{wave:?} reinforcement wave spawned {count} players"
                ))
            }
            None => None,
        };
        if self.waves.take_dirty() || event.is_some() {
            for &(c, _) in ready_clients {
                self.send_wave_state(c, server, event, now);
            }
        }
        log
    }

    fn update_round_end(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Option<Log> {
        let due = self.summary.as_mut()?.end.check_due(now);
        let mut log = None;
        if due {
            let mut finish = ClassList::default();
            for (&conn, state) in &self.roles {
                finish.add(state.role, self.team_of(conn) as u8);
            }
            finish.set_warhead_kills(
                self.warhead
                    .as_ref()
                    .and_then(crate::warhead::Warhead::kills)
                    .unwrap_or(-1),
            );
            let summary = self.summary.as_mut()?;
            if let Some(object) = world.get_mut(summary.net_id) {
                for (name, value) in [
                    ("_targetCount", finish.targets()),
                    ("_extraTargets", summary.end.extra_targets()),
                ] {
                    let _ = set_sync_var(
                        &self.schema,
                        &summary.template,
                        object,
                        round_end::COMPONENT,
                        name,
                        json!(value),
                    );
                }
            }
            let connections = self.order.len() - 1; // the host is not a player
            if let Some(started_at) = self.started_at
                && (self.config.end_round_on_one_player || connections >= 2)
                && let Some(winner) = summary.end.try_finish(
                    finish,
                    started_at,
                    self.config.auto_round_restart_time,
                    now,
                )
            {
                self.lifecycle
                    .record(crate::resources::LifecycleEvent::RoundEnded);
                log = Some(format!("round finished: {winner:?}"));
            }
        }
        let summary = self.summary.as_mut()?;
        let (signature, payload) = match summary.end.advance(now) {
            Some(round_end::Action::Show(summary)) => (round_end::SHOW, summary.payload()),
            Some(round_end::Action::Dim) => (round_end::DIM, Vec::new()),
            Some(round_end::Action::Restart) => {
                self.restart_requested = true;
                self.note_round_restart_requested();
                return log;
            }
            None => return log,
        };
        if let Some(component_index) = summary.template.behaviour_index(round_end::COMPONENT) {
            world.send_rpc(
                server,
                RemoteCall {
                    net_id: summary.net_id,
                    component_index: component_index as u8,
                    function_hash: function_hash(signature),
                    payload,
                },
                true,
                RELIABLE,
                now,
            );
        }
        log
    }

    /// `TickingEffectBase.OnEffectUpdate`: every effect whose tick is due, dispatched to the
    /// code that owns it.
    fn update_effect_ticks(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        simulation_now: f64,
    ) {
        let mut effect_ticks = std::mem::take(&mut self.runtime.effect_ticks_scratch);
        effect_ticks.clear();
        self.effects
            .take_ticks_into(simulation_now, &mut effect_ticks);
        for &(conn, effect, ticks) in &effect_ticks {
            match effect {
                Status::PocketCorroding => {
                    if !self.pocket_dimension.is_captive(conn) {
                        self.effects
                            .disable(conn, Status::PocketCorroding, players, world);
                    }
                }
                Status::BarbedWire => {
                    // `BarbedWire.OnTick`: a tenth of the max health, Bleeding translation.
                    let Some(max) = self.health.get(&conn).map(|h| h.max_health) else {
                        continue;
                    };
                    let handler = DamageHandler::universal(max / 10.0, translation::BLEEDING);
                    self.deal_damage(conn, handler, None, players, world, server, now);
                }
                Status::Decontaminating => {
                    // Decontaminating.OnTick: a tenth of the max health, 5 more every tick.
                    let Some(max) = self.health.get(&conn).map(|h| h.max_health) else {
                        continue;
                    };
                    let damage = max / 10.0 + 5.0 * ticks as f32;
                    let handler = DamageHandler::universal(damage, translation::DECONTAMINATION);
                    self.deal_damage(conn, handler, None, players, world, server, now);
                }
                Status::Scp207 | Status::AntiScp207 => {
                    self.cola_tick(conn, effect, players, world, server, now);
                }
                Status::Asphyxiated => {
                    // `Asphyxiated.OnTick`: 5% stamina per tick; at zero, 2 damage scaled by
                    // RainbowTaste with the Asphyxiated translation.
                    let stamina = self.motors.get_mut(&conn).map_or(0.0, |motor| {
                        let value = (motor.stamina() - 0.05).clamp(0.0, 1.0);
                        motor.set_stamina(value);
                        value
                    });
                    if stamina <= 0.0 {
                        let rainbow = Status::rainbow_multiplier(
                            self.effects.intensity(conn, Status::RainbowTaste),
                        );
                        let handler =
                            DamageHandler::universal(2.0 * rainbow, translation::ASPHYXIATED);
                        self.deal_damage(conn, handler, None, players, world, server, now);
                    }
                }
                Status::Hemorrhage => {
                    // `Hemorrhage.OnEffectUpdate` samples the FPC movement state; `OnTick`
                    // deals 1 damage while sprinting, scaled by RainbowTaste.
                    if self
                        .fpc
                        .get(&conn)
                        .is_some_and(|f| f.movement_state == crate::motor::state::SPRINTING)
                    {
                        let rainbow = Status::rainbow_multiplier(
                            self.effects.intensity(conn, Status::RainbowTaste),
                        );
                        let handler = DamageHandler::universal(rainbow, translation::BLEEDING);
                        self.deal_damage(conn, handler, None, players, world, server, now);
                    }
                }
                Status::Spicy => self.spicy_tick(conn, players, world, server, now),
                Status::Prismatic => {
                    // `Prismatic.OnTick`: heal 5 while the effect is active.
                    self.add_health(conn, 5.0, 1.0, players, server, now);
                }
                Status::Poisoned => {
                    self.on_poisoned_tick(conn, ticks, players, world, server, now);
                }
                Status::SeveredHands => self.severed_hands_tick(conn, players, world, server, now),
                Status::SeveredEyes => self.severed_eyes_tick(conn, players, world, server, now),
                Status::CardiacArrest => {
                    // `CardiacArrest.ServerUpdate`: 8 damage from the attacker that forced it.
                    let Some(attacker) = self.cardiac_attacker.get(&conn).cloned() else {
                        continue;
                    };
                    let attacker_conn = self
                        .order
                        .iter()
                        .copied()
                        .find(|&c| players.get(c).is_some_and(|p| p.net_id == attacker.net_id));
                    let handler = DamageHandler::scp049(
                        attacker,
                        8.0,
                        crate::damage::scp049_attack::CARDIAC_ARREST,
                    );
                    self.deal_damage(conn, handler, attacker_conn, players, world, server, now);
                }
                Status::Corroding => {
                    // `Corroding.OnTick` skips the damage when `Vitality.CheckPlayer` passes.
                    if self
                        .effects
                        .active(conn, Status::Vitality, self.simulation_now)
                    {
                        continue;
                    }
                    // `Corroding.OnTick`: 2.1 damage from the attacker that corroded the victim.
                    let Some(attacker) = self.corroding_attacker.get(&conn).cloned() else {
                        continue;
                    };
                    let attacker_conn = self
                        .order
                        .iter()
                        .copied()
                        .find(|&c| players.get(c).is_some_and(|p| p.net_id == attacker.net_id));
                    let handler = DamageHandler {
                        damage: 2.1,
                        ..DamageHandler::scp_kill(attacker, translation::POCKET_DECAY)
                    };
                    self.deal_damage(conn, handler, attacker_conn, players, world, server, now);
                }
                Status::SlowMetabolism => {
                    // `SlowMetabolism.OnTick`: 2 at <= 0.3 stamina, 1 above it. The assignment
                    // is direct, so an active Vitality cannot block the raise.
                    let low_stamina = self
                        .motors
                        .get(&conn)
                        .is_none_or(|motor| motor.stamina() <= 0.3);
                    self.effects.set_intensity_direct(
                        conn,
                        Status::SlowMetabolism,
                        if low_stamina { 2 } else { 1 },
                        players,
                        world,
                    );
                }
                Status::Bleeding => {
                    // `Bleeding.OnTick`: `damagePerTick` scaled by RainbowTaste, halved and
                    // clamped for the next tick.
                    let rainbow = self.effects.intensity(conn, Status::RainbowTaste);
                    let damage =
                        self.effects.bleed_damage(conn) * Status::rainbow_multiplier(rainbow);
                    let handler = DamageHandler::universal(damage, translation::BLEEDING);
                    self.deal_damage(conn, handler, None, players, world, server, now);
                    self.send_effect_pulse(conn, Status::Bleeding, players, world, server, now);
                    self.effects.halve_bleed_damage(conn);
                }
                _ => {}
            }
        }
        self.runtime.effect_ticks_scratch = effect_ticks;
    }

    /// The frame update: role packs for players who just started, and the lobby.
    /// `ready_clients` are the eligible players with their user ids, in join order.
    pub fn update(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        ready_clients: &[(ConnectionId, String)],
        now: f64,
    ) -> Vec<Log> {
        let dt = self
            .last_update
            .map_or(0.0, |previous| (now - previous).max(0.0));
        self.update_with_simulation(players, world, server, ready_clients, now, now, dt)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_with_simulation(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        ready_clients: &[(ConnectionId, String)],
        now: f64,
        simulation_now: f64,
        simulation_dt: f64,
    ) -> Vec<Log> {
        self.update_with_doors(
            players,
            world,
            server,
            ready_clients,
            None,
            now,
            simulation_now,
            simulation_dt,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_with_doors(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        ready_clients: &[(ConnectionId, String)],
        doors: Option<&Doors>,
        now: f64,
        simulation_now: f64,
        simulation_dt: f64,
    ) -> Vec<Log> {
        self.update_with_doors_and_los(
            players,
            world,
            server,
            ready_clients,
            doors,
            None,
            now,
            simulation_now,
            simulation_dt,
        )
    }

    /// Updates gameplay with an optional synchronous line-of-sight batch executor.
    #[allow(clippy::too_many_arguments)]
    pub fn update_with_doors_and_los(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        ready_clients: &[(ConnectionId, String)],
        doors: Option<&Doors>,
        mut los: Option<&mut dyn LineOfSightBatch>,
        now: f64,
        simulation_now: f64,
        simulation_dt: f64,
    ) -> Vec<Log> {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::GAMEPLAY);
        self.simulation_now = simulation_now;
        self.runtime.physics_events.clear();
        let fixed_step = self
            .physics
            .as_ref()
            .and_then(PhysicsWorld::dynamics)
            .map_or(
                crate::grenades::PHYSICS_STEP,
                sl_physics::dynamics::Dynamics::fixed_step,
            );
        self.waypoints
            .sample_toy_history(simulation_now, fixed_step);
        let mut logs = Vec::new();
        #[cfg(feature = "profiling")]
        let join_span = sl_profiling::begin(sl_profiling::scopes::GAMEPLAY_JOIN);
        // Dummies have a PlayerHub but no Mirror recipient. Their server-side setup has
        // already run; these two queues only prepare messages for the addressed client.
        for conn in std::mem::take(&mut self.pending_pack) {
            if !server.has_connection(conn) {
                continue;
            }
            self.sync_deadman_to(conn, server, now);
            self.send_role_pack(conn, players, server, now);
            self.send_mimic_points(conn, players, server, now);
        }
        for conn in std::mem::take(&mut self.pending_firearm_sync) {
            if !server.has_connection(conn) {
                continue;
            }
            self.send_firearm_sync(conn, server, now);
            server.send_packed(conn, &self.disarming.snapshot(players), RELIABLE, now);
            if let Some(inv) = &self.inventories {
                for message in inv.radio_snapshots(players) {
                    server.send_packed(conn, &message, RELIABLE, now);
                }
                for (_, message) in inv.armor_snapshots(players) {
                    server.send_packed(conn, &message, RELIABLE, now);
                }
            }
        }
        #[cfg(feature = "profiling")]
        drop(join_span);
        self.facility
            .update(&self.schema, world, simulation_dt as f32);
        self.update_intercom(world, server, now);
        self.update_workstations(world, now);
        self.update_disarming(players, world, server, now);
        self.update_generators(world, server, now, simulation_dt as f32);
        // The interaction blocker can change after the search promise was sent.
        for &conn in &self.order {
            if (self.searches.active_id(conn).is_some()
                || self.admin_toys.active_id(conn).is_some())
                && self.blocks_item_search(conn)
            {
                self.searches.cancel(conn, world, server, now);
                self.admin_toys.cancel(conn, world, server, now);
            }
        }
        if let Some(inv) = &mut self.inventories {
            self.searches.update(
                &self.roles,
                inv,
                players,
                world,
                server,
                now,
                &self.waypoints,
            );
        }
        self.admin_toys.update(&self.roles, world, server, now);
        self.sss_update(players, world, server, now, simulation_dt as f32);
        for net_id in self.searches.take_collected_pickups() {
            self.lockers.forget_pickup_in_world(world, net_id);
        }
        for (conn, item_type) in self.searches.take_objective_pickups() {
            self.record_scp_pickup_objective(conn, item_type, server, now);
        }
        // `StatusEffectBase.Update` first decrements `TimeLeft` and disables the effect when it
        // reaches zero, then calls `OnEffectUpdate`. An expired marshmallow therefore does not
        // request a holster; `IntensityChanged(1, 255)` only fires for a still-timed effect.
        self.effects.advance(simulation_now, players, world);
        self.effects
            .update_marshmallow_turnbacks(simulation_now, players, world);
        for conn in self.effects.take_marshmallow_holsters() {
            self.request_marshmallow_holster(conn);
        }
        // `Exhausted.Enabled` caps the stamina stat once, on the 0 -> nonzero transition.
        for conn in self.effects.take_exhausted_clamps() {
            if let Some(motor) = self.motors.get_mut(&conn) {
                let stamina = motor.stamina().min(0.5);
                motor.set_stamina(stamina);
            }
        }
        logs.extend(self.update_decontamination(players, world, server, now, simulation_now));
        self.update_effect_ticks(players, world, server, now, simulation_now);
        logs.extend(self.update_warhead(players, world, server, now));
        self.update_medicines(
            players,
            world,
            server,
            now,
            simulation_now,
            simulation_dt as f32,
        );
        self.update_scp1576(players, world, server, now, simulation_now);
        self.update_scp268(players, world, server, now);
        self.update_candy(players, world, server, now, doors);
        self.update_holiday_effects(players, world, server, now, simulation_dt);
        self.update_visor(players, world, server, now);
        self.update_cold(players, world, server, doors, now, simulation_dt as f32);
        self.update_dummy_keys(players, now);
        self.update_dummy_role_keys(players, world, server, now);
        #[cfg(feature = "profiling")]
        let context_span = sl_profiling::begin(sl_profiling::scopes::FIREARM_CONTEXT);
        self.rebuild_firearm_context_scratch(now);
        #[cfg(feature = "profiling")]
        drop(context_span);
        let contexts = &self.runtime.firearm_context_scratch;
        if let Some(inv) = &mut self.inventories {
            inv.expire_single_use_keycards(simulation_dt as f32, players, world, server, now);
            inv.update_with_contexts(now, self.voice.radio_speakers(now), |c| {
                contexts.get(&c).copied().unwrap_or_default()
            });
        }
        self.update_cola(players, world, server, now, simulation_now);
        self.update_scp1853(
            players,
            world,
            simulation_now,
            simulation_dt as f32,
            los.as_mut()
                .map(|executor| &mut **executor as &mut dyn LineOfSightBatch),
        );
        logs.extend(self.update_microhid(players, world, server, now, simulation_dt as f32));
        logs.extend(self.update_jailbird(players, world, server, now, simulation_dt as f32));
        logs.extend(self.update_marshmallow(players, world, server, now, simulation_dt as f32));
        logs.extend(self.update_scp1509(players, world, server, now, simulation_dt as f32));
        self.update_human_hume_shields(players, server, simulation_now, now, simulation_dt as f32);
        self.update_scp_hume_shields(players, server, now, simulation_dt as f32);
        // Scp106PocketItemManager.Update and PocketDimensionTeleport.OnTriggerEnter /
        // PocketCorroding.OnTick.
        self.update_pocket_item_lifecycle(world, server, now);
        self.update_pocket_dimension(players, world, server, now, doors);
        let wall_dt = self
            .last_update
            .map_or(0.0, |previous| (now - previous).max(0.0));
        let simulation_scale = if wall_dt > 0.0 {
            (simulation_dt / wall_dt).clamp(0.0, 1.0) as f32
        } else {
            1.0
        };
        // Publish this frame's moving colliders to both physics worlds before running pickup
        // contacts, projectile casts, or motors. Door animation has already advanced in the map.
        if let Some(doors) = doors {
            self.sync_door_physics(world, doors);
        }
        self.lockers.update(simulation_dt as f32);
        // Animator state is now current. Move locker-owned pickups in that same frame, before
        // contacts and the normal PickupStandardPhysics publication pass.
        let locker_transports = self.update_locker_waypoints(server, now);
        for (id, before, after, finished) in locker_transports {
            self.searches.adopt_locker_pickups(
                id,
                before,
                world,
                self.physics
                    .as_mut()
                    .and_then(PhysicsWorld::dynamics_mut)
                    .as_deref(),
            );
            self.searches.transport_locker_pickups(
                id,
                before,
                after,
                world,
                self.physics.as_mut().and_then(PhysicsWorld::dynamics_mut),
            );
            if finished {
                self.searches.adopt_locker_pickups(
                    id,
                    after,
                    world,
                    self.physics
                        .as_mut()
                        .and_then(PhysicsWorld::dynamics_mut)
                        .as_deref(),
                );
                self.searches.revalidate_locker_pickups(
                    id,
                    after,
                    world,
                    self.physics.as_mut().and_then(PhysicsWorld::dynamics_mut),
                );
            }
        }
        self.sync_locker_physics();
        self.sync_chopper_physics(simulation_dt.max(0.0) as f32);
        #[cfg(feature = "profiling")]
        let pickup_span = sl_profiling::begin(sl_profiling::scopes::PICKUP_DYNAMICS);
        self.update_pickup_dynamics(world, server, now, simulation_dt);
        self.simulate_scp953(simulation_dt);
        self.publish_scp939_pickup_ripples(players, server);
        #[cfg(feature = "profiling")]
        drop(pickup_span);
        #[cfg(feature = "profiling")]
        let projectile_span = sl_profiling::begin(sl_profiling::scopes::PROJECTILES);
        self.update_grenades_prepared(
            players,
            world,
            server,
            now,
            simulation_scale,
            los.as_mut()
                .map(|executor| &mut **executor as &mut dyn GameplayPreparation),
        );
        #[cfg(feature = "profiling")]
        drop(projectile_span);
        for conn in std::mem::take(&mut self.pending_stats) {
            self.send_stats(conn, players, server, now);
        }
        let dt = self.last_update.map_or(0.0, |t| (now - t).max(0.0)) as f32;
        // `FpcMotor` moves with `Time.deltaTime`, not wall time. `IdleMode` scales Unity time
        // to 0.01x, so wall time here would run the motor, gravity and stamina 100x too fast
        // and let the server fall behind (or ahead of) the client after an idle period.
        let motor_dt = simulation_dt.max(0.0) as f32;
        // `PlayerFollower.Update` uses the same scaled `Time.deltaTime` as the motor.
        self.update_dummy_followers(server, motor_dt, now);
        self.update_movement_with_preparation(
            players,
            world,
            server,
            motor_dt,
            now,
            los.as_mut()
                .map(|executor| &mut **executor as &mut dyn GameplayPreparation),
        );
        self.publish_scp939_footstep_ripples(players, server);
        self.update_hitbox_motion(
            now,
            los.as_mut()
                .map(|executor| &mut **executor as &mut dyn LineOfSightBatch),
        );
        logs.extend(self.process_firearms(players, world, server, now));
        // SCP-3114's subroutines run every frame (the strangle damage is per-frame).
        logs.extend(self.update_scp3114(players, world, server, now, dt));
        logs.extend(self.update_scp1507(players, world, server, now, dt));
        self.process_tape_requests(now);
        if let Some(l) = self.update_flamingo_spawner(players, world, server, now, dt) {
            logs.push(l);
        }
        logs.extend(self.update_seasonal_objects(players, world, server, now, dt));
        let tick = self.distribute_positions(players, server, ready_clients, now, los);
        for (owner, a) in std::mem::take(&mut self.pending_actions) {
            logs.extend(self.run_action(owner, a, players, world, server, now));
        }
        for (owner, a) in std::mem::take(&mut self.pending_scp3114_actions) {
            logs.extend(self.run_scp3114_action(owner, a, players, world, server, now));
        }
        for net_id in std::mem::take(&mut self.pending_scp3114_ragdoll_removals) {
            self.scp3114_on_ragdoll_removed(net_id, players, world, server, now);
        }
        if tick {
            self.send_radio_positions(players, server, ready_clients, now);
            logs.extend(self.update_abilities(players, world, server, now));
            logs.extend(self.update_scp0492(players, world, server, now, dt));
            logs.extend(self.update_scp096(players, world, server, now, dt));
            logs.extend(self.update_scp106(players, world, server, doors, now, dt));
            logs.extend(self.update_scp939(players, world, server, now, dt));
            logs.extend(self.update_scp953(players, world, server, now, dt));
            logs.extend(self.update_tantrums(players, world, server, now, dt));
            logs.extend(self.update_escapes(players, world, server, ready_clients, now));
        }
        self.update_detached_scp939_clouds(players, world, server, now);
        logs.extend(self.update_scp079(players, world, server, doors, now, simulation_dt as f32));
        // `TeslaGateController.FixedUpdate` reads the roles' current positions and special
        // states (SCP-079's camera, SCP-106's sinkhole), which are refreshed above.
        self.update_tesla(players, world, server, now, simulation_dt as f32);
        for event in self.round.update(now, ready_clients.len()) {
            match event {
                RoundEvent::Timer(t) => self.set_timer(world, t, now),
                RoundEvent::Started => {
                    logs.extend(self.start_round(players, world, server, ready_clients, now))
                }
            }
        }
        logs.extend(self.update_round_end(world, server, now));
        logs.extend(self.update_waves(players, world, server, ready_clients, now));
        logs.extend(self.update_deadman(players, world, server, now, simulation_dt));
        logs.extend(self.update_cassie(players, world, server, ready_clients, now));
        logs
    }

    /// `FpcServerPositionDistributor.LateUpdate`: every verified player gets the movement of
    /// every other first person player, as a delta from what it got last time.
    fn distribute_positions(
        &mut self,
        players: &Players,
        server: &mut MirrorServer,
        ready_clients: &[(ConnectionId, String)],
        now: f64,
        preparation: Option<&mut dyn LineOfSightBatch>,
    ) -> bool {
        let dt = self.last_update.map_or(0.0, |t| now - t);
        self.last_update = Some(now);
        self.runtime.send_cooldown += dt;
        if self.runtime.send_cooldown < self.runtime.send_rate {
            return false;
        }
        self.runtime.send_cooldown -= self.runtime.send_rate;
        if ready_clients.is_empty() {
            return true;
        }
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::FPC_DISTRIBUTION);
        let targets = &mut self.runtime.position_targets;
        targets.clear();
        targets.extend(self.order.iter().copied().filter_map(|conn| {
            if conn == HOST_CONNECTION {
                return None;
            }
            Some((conn, players.get(conn)?.player_id, *self.fpc.get(&conn)?))
        }));
        if let Some(preparation) = preparation.filter(|executor| {
            // A bounded staging area. Larger games use the same immediate owner path.
            ready_clients.len() <= 128
                && targets.len() <= 128
                && executor.parallel_positions(ready_clients.len(), targets.len())
        }) {
            let packets = &mut self.runtime.position_batches;
            packets.resize_with(ready_clients.len(), crate::fpc::PositionPacket::new);
            for (ordinal, ((receiver, _), packet)) in
                ready_clients.iter().zip(packets.iter_mut()).enumerate()
            {
                Self::prepare_position_packet(
                    &mut self.sent,
                    *receiver,
                    targets,
                    packet.reset(self.network.fpc_position_id, ordinal),
                );
            }
            preparation.encode_positions(packets);
            if packets
                .iter()
                .enumerate()
                .any(|(ordinal, packet)| ordinal != packet.ordinal())
            {
                packets.sort_unstable_by_key(crate::fpc::PositionPacket::ordinal);
            }
            for ((receiver, _), packet) in ready_clients.iter().zip(packets) {
                server.send_packed(*receiver, packet.bytes(), RELIABLE, now);
            }
        } else {
            for &(receiver, _) in ready_clients {
                let packet = &mut self.runtime.position_packet;
                Self::prepare_position_packet(
                    &mut self.sent,
                    receiver,
                    targets,
                    packet.reset(self.network.fpc_position_id, 0),
                );
                server.send_packed(receiver, packet.bytes(), RELIABLE, now);
            }
        }
        true
    }

    fn prepare_position_packet(
        sent: &mut PositionHistory,
        receiver: ConnectionId,
        targets: &[(ConnectionId, i32, FpcState)],
        entries: &mut Vec<(i32, SyncData)>,
    ) {
        let history = sent.entry(receiver).or_default();
        // Reserve new target entries together when a recipient first sees a large roster.
        // HashMap::reserve counts from len, and the receiver is never inserted.
        if history.capacity() < targets.len() {
            let additional = targets
                .iter()
                .filter(|(target, _, _)| *target != receiver && !history.contains_key(target))
                .count();
            history.reserve(additional);
        }
        for &(target, player_id, state) in targets {
            if target != receiver {
                let previous = history.insert(target, state).unwrap_or_default();
                entries.push((player_id, SyncData::delta(&previous, &state)));
            }
        }
    }

    fn clear_sent_position(&mut self, conn: ConnectionId) {
        for history in self.sent.values_mut() {
            history.remove(&conn);
        }
    }

    fn start_round(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        ready_clients: &[(ConnectionId, String)],
        now: f64,
    ) -> Vec<Log> {
        let mut logs = vec!["the round has started".to_owned()];
        self.started_at = Some(now);
        self.searches.reset_objectives();
        self.scp3114_initial_ragdolls_done = false;
        // `Scp3114History.SpawnObject` clears the static list on a new round.
        self.scp3114_history = Default::default();
        self.flamingo_spawner = scp1507::FlamingoSpawner::default();
        self.flamingo_revival.clear();
        self.start_decontamination(world, now);
        self.waves.begin(now);
        // NetworkRoundStarted = true and RpcRoundStarted on the host's CharacterClassManager.
        if let Some(host) = players.host() {
            if let Some(object) = world.get_mut(host.net_id) {
                let _ = players
                    .factory
                    .set(object, CLASS_MANAGER, "RoundStarted", json!(true));
            }
            if let Some(component) = players.factory.component_index(CLASS_MANAGER) {
                let call = RemoteCall {
                    net_id: host.net_id,
                    component_index: component,
                    function_hash: function_hash(RPC_ROUND_STARTED),
                    payload: Vec::new(),
                };
                world.send_rpc(server, call, true, RELIABLE, now);
            }
        }
        // RoleAssigner.OnRoundStarted, for players without a living role.
        let eligible: Vec<&(ConnectionId, String)> = ready_clients
            .iter()
            .filter(|(c, _)| !self.roles.get(c).is_some_and(PlayerRole::is_alive))
            .collect();
        let users: Vec<(String, Option<Preferences>)> = eligible
            .iter()
            .map(|(c, u)| (u.clone(), self.preferences.get(c).cloned()))
            .collect();
        let mut rng = rand::thread_rng();
        let assignment = self.assigner.assign(
            &users,
            &self.config.team_queue,
            self.config.allow_scp_overflow,
            self.config.active_holiday,
            &mut rng,
        );
        for scp in &assignment.unserved_scps {
            logs.push(format!(
                "{} was picked but is not ported yet; its player spawns as a human",
                role_name(*scp)
            ));
        }
        self.scps_overflowing = assignment.scps_overflowing;
        self.scp_shield_overflow_bonus = assignment.scp_shield_overflow_bonus;
        for (index, r) in assignment.roles {
            let conn = eligible[index].0;
            self.set_role_with_context(
                conn,
                r,
                players,
                world,
                server,
                now,
                &mut rng,
                "round_start",
                "role_assigner",
            );
            self.record_round_spawn(conn);
            logs.push(format!("connection {conn} spawned as role {r}"));
        }
        self.dummy_spawned_this_round = players
            .dummies()
            .iter()
            .any(|conn| self.roles.get(conn).is_some_and(PlayerRole::is_alive));
        logs
    }

    /// `ServerSetRole`: the spawnpoint, then `SendNewRoleInfo` to every remote player.
    ///
    /// Compatibility wrapper for tests; production call sites pass a `role_trace` context.
    #[allow(clippy::too_many_arguments)]
    pub fn set_role(
        &mut self,
        conn: ConnectionId,
        r: i8,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        rng: &mut impl Rng,
    ) {
        self.set_role_with_context(conn, r, players, world, server, now, rng, "test", "direct");
    }

    /// `ServerSetRole` with an explicit source and reason for the local `role_trace`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn set_role_with_context(
        &mut self,
        conn: ConnectionId,
        r: i8,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        rng: &mut impl Rng,
        source: &'static str,
        reason: &'static str,
    ) {
        self.change_role_inner(
            conn,
            r,
            players,
            world,
            server,
            now,
            rng,
            false,
            crate::roles::spawn_flags::ALL,
            source,
            reason,
        );
    }

    /// `ServerSetRole` with explicit `RoleSpawnFlags` (the `(byte)RoleSpawnFlags` value,
    /// e.g. `RoleSpawnFlags.None` for `Scp1509Item` resurrection).
    ///
    /// Compatibility wrapper for tests; production call sites pass a `role_trace` context.
    #[doc(hidden)]
    #[allow(dead_code, clippy::too_many_arguments)]
    pub fn set_role_with_flags(
        &mut self,
        conn: ConnectionId,
        r: i8,
        spawn_flags: u8,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        rng: &mut impl Rng,
    ) {
        self.set_role_with_flags_and_context(
            conn,
            r,
            spawn_flags,
            players,
            world,
            server,
            now,
            rng,
            "test",
            "direct",
        );
    }

    /// `ServerSetRole` with flags and an explicit `role_trace` context.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn set_role_with_flags_and_context(
        &mut self,
        conn: ConnectionId,
        r: i8,
        spawn_flags: u8,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        rng: &mut impl Rng,
        source: &'static str,
        reason: &'static str,
    ) {
        self.change_role_inner(
            conn,
            r,
            players,
            world,
            server,
            now,
            rng,
            false,
            spawn_flags,
            source,
            reason,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn change_role(
        &mut self,
        conn: ConnectionId,
        r: i8,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        rng: &mut impl Rng,
        keep_escaped_items: bool,
    ) {
        self.change_role_inner(
            conn,
            r,
            players,
            world,
            server,
            now,
            rng,
            keep_escaped_items,
            crate::roles::spawn_flags::ALL,
            "escape",
            "scenario",
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn change_role_inner(
        &mut self,
        conn: ConnectionId,
        r: i8,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        rng: &mut impl Rng,
        keep_escaped_items: bool,
        spawn_flags: u8,
        source: &'static str,
        reason: &'static str,
    ) {
        // `RoleSpawnpointManager.SetPosition` / `InventoryItemProvider.RoleChanged`:
        // each named bit gates exactly one effect, independently of the others.
        let use_spawnpoint = spawn_flags & crate::roles::spawn_flags::USE_SPAWNPOINT != 0;
        let assign_inventory = spawn_flags & crate::roles::spawn_flags::ASSIGN_INVENTORY != 0;
        self.lifecycle
            .record(crate::resources::LifecycleEvent::RoleChanged);
        // A role change replaces the player's authoritative state; work prepared
        // against the previous role must be rejected at commit.
        self.player_meta.touch(conn);
        self.facility.forget(conn);
        self.forget_dummy_keys(conn);
        self.disarming.release(conn);
        self.searches.cancel(conn, world, server, now);
        self.admin_toys.cancel(conn, world, server, now);
        self.sss_on_role_changed(conn);
        self.reset_candy(conn);
        self.reset_visor(conn, server, now);
        self.reset_cold(conn, players, server, now);
        self.reset_medicine(conn, players, world, server, now);
        self.reset_scp1576(conn, players, world, server, now);
        self.reset_scp268(conn, players, world, server, now);
        self.reset_throw(conn, players, world, server, now);
        // `BecomingFlamingo.OnRoleChanged` calls the base only for an `Scp1507Role`, so the
        // effect survives becoming a flamingo but is cleared on every other role change.
        let keep = crate::roles::is_flamingo(r).then_some(Status::BecomingFlamingo);
        self.effects.reset(conn, players, world, keep);
        self.pit_contacts.remove(&conn);
        self.pocket_dimension.forget(conn);
        self.rooms.forget(conn);
        self.sugar_high.remove(&conn);
        self.scp1509_save_at.remove(&conn);
        self.hume_shield.reset(conn);
        self.shields.forget(conn);
        self.scp1853.reset(conn);
        // PlayerRoleManager.OnRoleChanged: a strangle hold on this player ends.
        if let Some(p) = self.scp3114_params.clone() {
            let now = self.last_update.unwrap_or(0.0);
            let owners: Vec<ConnectionId> = self.scp3114.keys().copied().collect();
            for owner in owners {
                if let Some(mut state) = self.scp3114.remove(&owner) {
                    if state.target.is_some_and(|t| t.victim == conn) {
                        let mut out = Vec::new();
                        state.on_player_removed(&p, &self.context(now), conn, now, &mut out);
                        for action in out {
                            self.pending_scp3114_actions.push((owner, action));
                        }
                    }
                    self.scp3114.insert(owner, state);
                }
            }
        }
        if r == role::SPECTATOR
            && let Some(wave) = Wave::for_team(self.team_of(conn) as u8)
        {
            self.previous_wave.insert(conn, wave);
        } else {
            self.previous_wave.remove(&conn);
        }
        self.scp_damage_steps.remove(&conn);
        let prev = self.role_with_live_yaw(conn);
        let prev_role = prev.role;
        // `FirstPersonMovementModule.OnRoleDisabled` shuts down the old role's Noclip;
        // the separate permission to toggle it remains until explicitly revoked.
        if self.fpc.contains_key(&conn) {
            self.set_admin_flag(conn, admin::admin_flag::NOCLIP, false, players, server, now);
        }
        // Record before the role map is replaced: the trace needs the old role and whether that
        // old role was a spectator waiting for a wave. No tokens, IPs or Steam ids are stored.
        let handle = players.get(conn);
        let ready = server.is_ready(conn);
        self.role_trace.record(crate::role_trace::Event {
            at: now,
            id: crate::role_trace::LocalId {
                net_id: handle.map(|h| h.net_id),
                player_id: handle.map(|h| h.player_id),
                conn,
            },
            old_role: prev_role,
            new_role: r,
            source,
            reason,
            wave: self.active_wave,
            previous_wave: self.previous_wave.get(&conn).copied(),
            active_time: self.role_started_at.get(&conn).map_or(0.0, |t| now - t),
            client_ready: ready,
            round_started: self.round.started(),
            respawn_queue: crate::role_trace::in_respawn_queue(prev_role, ready),
            spawn_reason: prev.spawn_reason,
            note: std::mem::replace(&mut self.trace_note, "none"),
        });
        // `Scp049ResurrectAbility.Init` / `Scp049SenseAbility.OnRoleChanged` on every role change.
        self.on_scp049_role_changed(conn, prev_role, r);
        // `Scp1509RespawnEligibility.OnServerRoleSet`: remember the role for faction preference.
        if let Some(inv) = &mut self.inventories {
            inv.scp1509s.record_role(conn, r);
        }
        let mut state = PlayerRole {
            role: r,
            unit_name_id: self.unit_names.current_id(),
            spawn_flags,
            ..prev
        };
        // RoleSpawnpointManager asks the handler before testing UseSpawnpoint.
        // SCP-953 therefore chooses its start disguise even when it must stay put.
        let scp953_spawn_disguise = if r == role::SCP_953 {
            self.scp953_params.as_ref().and_then(|p| {
                let defaults = p.default_disguises();
                defaults.choose(rng).copied()
            })
        } else {
            None
        };
        let spawn_role = scp953_spawn_disguise
            .and_then(|i| {
                self.scp953_params
                    .as_ref()
                    .and_then(|p| p.disguise(i))
                    .map(|d| d.target_role as i8)
            })
            .unwrap_or(r);
        if use_spawnpoint
            && let Some((position, yaw)) = self.spawnpoints.get(spawn_role as i32, rng)
        {
            state.position = position;
            state.yaw = yaw;
        }
        if r == role::SCP_079 {
            // Scp079Role.SpawnObject: the hub parks far above the facility.
            state.position = [0.0, 6000.0, 0.0];
            state.yaw = 0.0;
        }
        self.roles.insert(conn, state);
        self.sync_card_owner(conn);
        self.sync_round_target_count(world);
        let became_spectator = matches!(r, role::SPECTATOR | role::OVERWATCH);
        self.spectating.on_role_changed(conn, became_spectator);
        // `SyncedStatMessages.OnRoleChanged`: the observer needs a full snapshot of every living
        // player's visible stats before it picks a target. `OverwatchRole` is a `SpectatorRole`.
        if became_spectator && conn != HOST_CONNECTION {
            self.send_all_stats_to_spectator(conn, players, server, now);
        }
        if let Some(target) = players.get(conn) {
            self.spectating
                .on_target_role_changed(target.net_id, state.is_alive());
        }
        self.voice.on_role_changed(conn);
        self.role_started_at.insert(conn, now);
        // `PlayerRoleManager.CurrentRole`: `SpawnProtected.TryGiveProtection`.
        if self.config.spawn_protect.protects(self.team_of(conn)) {
            let duration = self.config.spawn_protect.duration;
            self.effects.enable(
                conn,
                crate::effects::Effect::SpawnProtected,
                duration,
                now,
                players,
                world,
            );
        }
        // Subroutines are reset with the old role and spawned with the new one.
        self.scp173.remove(&conn);
        if r == scp173::ROLE && self.scp173_params.is_some() {
            self.scp173.insert(conn, Scp173::spawn(now));
        }
        self.scp049.remove(&conn);
        if r == role::SCP_049 && self.scp049_params.is_some() {
            self.scp049.insert(conn, crate::scp049::Scp049::spawn());
        }
        self.scp0492.remove(&conn);
        if r == role::SCP_049_2
            && let Some(p) = &self.scp0492_params
        {
            self.scp0492.insert(conn, crate::scp0492::Scp0492::spawn(p));
        }
        self.scp096.remove(&conn);
        self.scp096_shield_blocked.remove(&conn);
        if r == role::SCP_096 && self.scp096_params.is_some() {
            self.scp096.insert(conn, crate::scp096::Scp096::spawn());
        }
        self.scp106.remove(&conn);
        if r == role::SCP_106
            && let Some(p) = &self.scp106_params
        {
            let position = self.roles.get(&conn).map_or([0.0; 3], |s| s.position);
            self.scp106
                .insert(conn, crate::scp106::Scp106::spawn(p, position));
        }
        self.detach_scp939_cloud(conn);
        if r == role::SCP_939 && self.scp939_params.is_some() {
            self.scp939.insert(conn, crate::scp939::Scp939::spawn(now));
        }
        // `ZombieRole.SpawnObject`: the synced max health and the confirmation box.
        self.zombie_health.remove(&conn);
        if r == role::SCP_049_2 {
            let special = self
                .scp049
                .values()
                .any(|s| s.special_zombies.contains(&conn));
            let count = self.resurrections.get(&conn).copied().unwrap_or(0);
            let base = self
                .spawnpoints
                .stats(i32::from(role::SCP_049_2))
                .map_or(400.0, |s| s.max_health);
            let max = crate::scp049::zombie_max_health(base, special, count);
            self.zombie_health.insert(conn, (max, count < 1));
            // RegisterPlayerResurrection.
            *self.resurrections.entry(conn).or_default() += 1;
        }
        self.scp079_on_role_changed(conn, r, players, world, server, now);
        self.scp3114.remove(&conn);
        self.scp3114_history.forget(conn);
        if r == crate::scp3114::ROLE
            && let Some(p) = &self.scp3114_params
        {
            self.scp3114
                .insert(conn, crate::scp3114::Scp3114::spawn(p, now));
            // `Scp3114History.SpawnObject`: a new instance this round.
            self.scp3114_history.spawn(
                conn,
                self.nicknames.get(&conn).cloned().unwrap_or_default(),
                now,
            );
        }
        self.scp953_queue_gone(conn, players);
        self.scp953.remove(&conn);
        if r == role::SCP_953
            && let Some(p) = &self.scp953_params
        {
            let mut state953 =
                crate::scp953::Scp953::spawn(now, scp953_spawn_disguise.unwrap_or(p.reveal_index));
            state953.init_unlocks(p);
            self.scp953.insert(conn, state953);
        }
        self.scp1507.remove(&conn);
        if crate::roles::is_flamingo(r) && self.scp1507_params.is_some() {
            let revived = state.spawn_reason == crate::roles::change_reason::REVIVED;
            self.scp1507
                .insert(conn, crate::scp1507::Scp1507::spawn(revived));
        }
        self.history.remove(&conn);
        self.hitbox_motion.remove(&conn);
        if state.is_alive() {
            self.record_position(conn, state.position, now);
        }
        let death_screen = self.player_meta.death_screens.remove(&conn);
        match self.spawn_health(&state) {
            Some(mut h) => {
                // `ZombieRole.SpawnObject` sets HsCurrent = 0; the shield regenerates only near
                // an active Doctor's Call (`ZombieShieldController`).
                if state.role == role::SCP_049_2 {
                    h.hume_shield = 0.0;
                    if let Some(&(max, _)) = self.zombie_health.get(&conn) {
                        h.max_health = f32::from(max);
                        h.health = f32::from(max);
                    }
                }
                self.health.insert(conn, h);
            }
            None => {
                self.health.remove(&conn);
            }
        }
        // The movement module of the new role, at the spawnpoint; what others were sent about the
        // old one is forgotten (ResetPlayer). SCP-079 has no first person body: its hub parks
        // at y 6000 (Scp079Role.SpawnObject) and the client renders through its camera.
        self.clear_sent_position(conn);
        if state.is_alive() && crate::roles::is_fpc(r) {
            let relative = self.waypoints.relative(state.position);
            // `RoleSpawnpointManager.SetPosition` applies the spawnpoint's position
            // and horizontal rotation only with `UseSpawnpoint`; the fresh movement
            // module's vertical starts at 0 (`FpcMouseLook` constructor). Without
            // the flag the player stays put, so the previously synced pitch is
            // preserved into the new module (the next FPC sync carries it onward).
            let rot_v = if use_spawnpoint {
                // CurrentVertical 0: InverseLerp(-88, 88, 0) * 65535, rounded.
                32768
            } else {
                self.fpc.get(&conn).map_or(32768, |f| f.rot_v)
            };
            let fpc = FpcState {
                position: relative,
                rot_h: crate::roles::sync_horizontal(
                    self.waypoints.relative_yaw(relative.waypoint, state.yaw),
                ),
                rot_v,
                ..Default::default()
            };
            self.fpc.insert(conn, fpc);
            let mut motor = movement::Motor::new(r, &self.config.stamina, now);
            // The spawn point rests on the floor: start grounded instead of free-falling.
            if let Some(physics) = self.physics.as_ref()
                && let Some(stats) = self.spawnpoints.stats(r as i32)
                && let Some(mask) = physics
                    .layers()
                    .index("Player")
                    .map(|l| physics.layers().colliding_with(l))
            {
                let half = (stats.height / 2.0 - stats.radius).max(0.0);
                let origin = [
                    state.position[0],
                    state.position[1] - half + stats.step_offset,
                    state.position[2],
                ];
                let reach = stats.step_offset + stats.skin_width + 0.1;
                let solid = sl_physics::Filter::solid(mask);
                let grounded = physics
                    .sphere_cast(origin, stats.radius, [0.0, -1.0, 0.0], reach, solid)
                    .is_some();
                motor.probe_ground(grounded);
            }
            if r == role::SCP_953 {
                motor.set_stamina_use_rate(self.config.stamina.use_rate);
            }
            self.motors.insert(conn, motor);
        } else {
            self.fpc.remove(&conn);
            self.motors.remove(&conn);
        }
        let Some(target) = players.get(conn) else {
            return;
        };
        for &receiver in &self.order {
            if receiver == HOST_CONNECTION {
                continue;
            }
            let mut w = NetworkWriter::new();
            write_role_sync_with_screen(
                &mut w,
                target.net_id,
                &state,
                receiver == conn,
                self.gameplay_data(receiver),
                &self.waypoints,
                self.zombie_health.get(&conn).copied(),
                death_screen.as_deref(),
            );
            server.send_packed(
                receiver,
                &pack(self.network.role_sync_id, w.as_bytes()),
                RELIABLE,
                now,
            );
        }
        if r == role::SPECTATOR {
            self.send_wave_state(conn, server, None, now);
        }
        // InventoryItemProvider.RoleChanged: the new role's loadout.
        let dropped = if keep_escaped_items {
            self.drop_items_at(conn, state.position, players, world, server, now)
        } else {
            Vec::new()
        };
        if assign_inventory && let Some(inventories) = &mut self.inventories {
            inventories.grant_loadout_with_reserve(
                conn,
                r,
                players,
                world,
                server,
                now,
                keep_escaped_items,
            );
            for net_id in dropped {
                self.searches.reclaim_after_escape(
                    conn,
                    net_id,
                    inventories,
                    players,
                    world,
                    server,
                    now,
                );
            }
        }
        // SCP-953 spawns disguised: grant the disguise role's loadout on top of the
        // (empty) SCP loadout and broadcast the disguise. The disguise sync always
        // runs, but its inventory effects honor `RoleSpawnFlags.AssignInventory`:
        // without it the player's items and reserve ammo stay exactly as they were.
        if r == role::SCP_953
            && let Some(p) = self.scp953_params.clone()
            && let Some(mut s) = self.scp953.remove(&conn)
            && s.spawn_loadout_pending
        {
            s.spawn_loadout_pending = false;
            let index = s.disguise;
            let mut out = Vec::new();
            s.apply_disguise_resolved(
                &p,
                index,
                crate::scp953::disguise_request::NORMAL,
                None,
                true,
                now,
                &mut out,
            );
            self.scp953.insert(conn, s);
            for a in out {
                let inventory_effect = matches!(
                    a,
                    crate::scp953::Action::GrantLoadout(_)
                        | crate::scp953::Action::DropSelfInventory
                );
                if inventory_effect && !assign_inventory {
                    continue;
                }
                self.run_scp953_action(conn, a, players, world, server, now);
            }
        }
        // Without `RoleSpawnFlags.AssignInventory`, `InventoryItemProvider.RoleChanged` returns
        // before touching either the items or the reserve ammo: they stay exactly as they were.
        // `ReserveAmmoSync.PlayerRoleManager.OnServerRoleSet`: a non-alive role gets the reserve
        // ammo of every firearm the alive players carry.
        if !state.is_alive() {
            self.send_reserve_ammo_to(conn, players, server, now);
        }
        // PlayerStats: ClassChanged marks every synced stat dirty; the next update sends them
        // (who may receive them is decided then, once every role of the round is set).
        if !self.pending_stats.contains(&conn) {
            self.pending_stats.push(conn);
        }
        // PocketCorroding.OnRoleChanged: an FPC role already in Pocket is enabled
        // at intensity 106 without moving it back to the chamber entrance.
        if crate::roles::is_fpc(r)
            && self
                .rooms
                .room_at(state.position, self.physics.as_ref())
                .and_then(|room| self.rooms.room_name(room))
                == Some(crate::zones::room_name::POCKET)
        {
            self.pocket_dimension
                .capture(conn, state.position, self.simulation_now);
            self.rooms
                .track(conn, state.position, self.physics.as_ref());
            self.effects.set_state(
                conn,
                Status::PocketCorroding,
                106,
                0.0,
                self.simulation_now,
                players,
                world,
            );
        }
        // Scp3114InitialRagdollSpawner.OnServerRoleSet: the first SCP-3114 of the round
        // spawns the two starting ragdolls in its containment chamber.
        if r == crate::scp3114::ROLE {
            self.spawn_scp3114_initial_ragdolls(conn, players, world, server, now);
        }
    }

    fn reset_medicine(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if let Some(serial) = self.medicines.reset(conn) {
            if let Some(inv) = &mut self.inventories
                && inv.take_use_lock(serial)
            {
                // Once the effects activate, Consumable.OnRemoved destroys its pickup.
                inv.consume(conn, serial, players, world, server, now);
            }
            self.broadcast_use(serial, false, server, now);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn drop_items_at(
        &mut self,
        conn: ConnectionId,
        position: Vec3,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<u32> {
        self.release_primed_grenade(conn, players, world, server, now);
        self.reset_throw(conn, players, world, server, now);
        // `ServerDropEverything` destroys each held instance (`OnHolstered`); stop a transmitting
        // headset before its refresh goes out, as on a single drop.
        if let Some((serial, _)) = self.inventories.as_ref().and_then(|inv| inv.current(conn)) {
            self.holster_scp1576(conn, serial, players, world, server, now);
        }
        if !position.iter().all(|v| v.is_finite()) {
            return Vec::new();
        }
        let Some(inv) = &self.inventories else {
            return Vec::new();
        };
        // `ServerDropEverything` calls the same `ServerDropItem` as an ordinary non-throw.
        let mut state = self.roles.get(&conn).copied();
        if let Some(state) = &mut state {
            state.position = position;
        }
        let drops: Vec<_> = inv
            .items(conn)
            .into_iter()
            .map(|(serial, _)| {
                let motion = state
                    .as_ref()
                    .and_then(|state| self.drop_motion(conn, serial, state, false));
                (serial, motion)
            })
            .collect();
        let Some(inv) = &mut self.inventories else {
            return Vec::new();
        };
        drops
            .into_iter()
            .filter_map(|(serial, motion)| {
                self.searches.drop_item_with_motion(
                    conn,
                    serial,
                    position,
                    motion,
                    inv,
                    players,
                    world,
                    server,
                    now,
                    &self.waypoints,
                )
            })
            .collect()
    }

    /// `SubroutineMessage.ServerApplyTrigger`: an ability command from the role's owner. An error
    /// is a message that does not deserialize (Mirror disconnects for it).
    pub fn on_subroutine(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Result<Vec<Log>, ReadError> {
        let trace = scp_trace();
        let msg = match SubroutineMessage::read(&mut NetworkReader::new(payload)) {
            Ok(msg) => msg,
            Err(e) => {
                if trace {
                    eprintln!(
                        "SCP trace conn={conn} role={:?} net_id={:?}: SubroutineMessage read failed ({e:?}), {} bytes, disconnecting",
                        self.roles.get(&conn).map(|r| r.role),
                        players.get(conn).map(|h| h.net_id),
                        payload.len(),
                    );
                }
                return Err(e);
            }
        };
        let Some(state) = self.roles.get(&conn).copied() else {
            return Ok(Vec::new());
        };
        if trace {
            eprintln!(
                "SCP trace conn={conn} role={} net_id={:?} index={} payload={} bytes",
                state.role,
                players.get(conn).map(|h| h.net_id),
                msg.index,
                msg.payload.len(),
            );
        }
        if msg.index == 0 || state.role != msg.role {
            return Ok(Vec::new());
        }
        // `Grappled` blocks all interactions for the victim.
        if self.scp953_grappled(conn) {
            return Ok(Vec::new());
        }
        if state.role == crate::scp3114::ROLE {
            return self.on_scp3114_subroutine(
                conn,
                msg.index,
                &msg.payload,
                players,
                world,
                server,
                now,
            );
        }
        if crate::roles::is_flamingo(state.role) {
            return self.on_scp1507_subroutine(
                conn,
                msg.index,
                &msg.payload,
                players,
                world,
                server,
                now,
            );
        }
        if state.role == role::SCP_079 {
            return self.on_subroutine_079(conn, &msg, players, world, server, now);
        }
        let result = if state.role == role::SCP_049 {
            self.on_scp049_subroutine(conn, &msg, players, world, server, now)
        } else if state.role == role::SCP_049_2 {
            self.on_scp0492_subroutine(conn, &msg, players, world, server, now)
        } else if state.role == role::SCP_096 {
            self.on_scp096_subroutine(conn, &msg, players, world, server, now)
        } else if state.role == role::SCP_106 {
            self.on_scp106_subroutine(conn, &msg, players, world, server, now)
        } else if state.role == role::SCP_939 {
            self.on_scp939_subroutine(conn, &msg, players, world, server, now)
        } else if state.role == role::SCP_953 {
            self.on_scp953_subroutine(conn, &msg, players, world, server, now)
        } else if state.role == role::DRIVABLE_CHAOS_CAR {
            self.on_chaoscar_subroutine(conn, &msg, players, server, now)
        } else {
            let (Some(p), Some(mut s)) = (self.scp173_params.clone(), self.scp173.remove(&conn))
            else {
                return Ok(Vec::new());
            };
            let me = self.me(conn, players, now);
            let viewers = self.viewers(conn, players, now);
            let result = s.on_command(
                &p,
                &self.context(now),
                msg.index,
                &msg.payload,
                &me,
                &viewers,
            );
            self.scp173.insert(conn, s);
            let mut logs = Vec::new();
            match result {
                Ok(actions) => {
                    for a in actions {
                        logs.extend(self.run_action(conn, a, players, world, server, now));
                    }
                    Ok(logs)
                }
                Err(e) => Err(e),
            }
        };
        if trace && let Err(e) = &result {
            eprintln!(
                "SCP trace conn={conn} role={} index={} payload={} bytes: read failed ({e:?}), disconnecting",
                state.role,
                msg.index,
                msg.payload.len(),
            );
        }
        result
    }

    /// `ChaosCarSynchronizer.ServerProcessCmd`: validate the frame and rebroadcast
    /// it unchanged to every observer (`ServerSendRpc(toAll: true)`).
    fn on_chaoscar_subroutine(
        &mut self,
        conn: ConnectionId,
        msg: &SubroutineMessage,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) -> Result<Vec<Log>, ReadError> {
        let Some(p) = self.chaoscar_params else {
            return Ok(Vec::new());
        };
        let payload = if msg.index == p.synchronizer {
            crate::chaoscar::validate_frame(&msg.payload)?;
            msg.payload.clone()
        } else if msg.index == p.settings {
            crate::chaoscar::settings_rpc(&msg.payload)?
        } else {
            return Ok(Vec::new());
        };
        self.send_subroutine(
            conn,
            msg.index,
            payload,
            &Recipients::All,
            players,
            server,
            now,
        );
        Ok(Vec::new())
    }

    /// The SCP-079 branch of `SubroutineMessage.ServerApplyTrigger`.
    fn on_subroutine_079(
        &mut self,
        conn: ConnectionId,
        msg: &SubroutineMessage,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Result<Vec<Log>, ReadError> {
        let Some(p) = self.scp079_params.clone() else {
            return Ok(Vec::new());
        };
        let Some(mut s) = self.scp079.remove(&conn) else {
            return Ok(Vec::new());
        };
        let result = self.scp079_command(&p, &mut s, conn, msg, players, world, server, now);
        self.scp079.insert(conn, s);
        let mut logs = Vec::new();
        for a in result? {
            logs.extend(self.run_scp079_action(conn, a, players, world, server, now));
        }
        Ok(logs)
    }

    pub(crate) fn position_of(&self, conn: ConnectionId) -> Vec3 {
        self.roles.get(&conn).map_or([0.0; 3], |r| r.position)
    }

    fn me(&self, conn: ConnectionId, players: &Players, now: f64) -> Me {
        let position = self.position_of(conn);
        Me {
            player_id: players.get(conn).map_or(0, |h| h.player_id),
            position,
            recent: self.recent_bounds(conn, position, OWNER_BACKTRACKING, now),
        }
    }

    /// Every other player as abilities see them (`ReferenceHub.AllHubs` without the host).
    pub(crate) fn viewers(&self, except: ConnectionId, players: &Players, now: f64) -> Vec<Viewer> {
        let mut out = Vec::new();
        for &conn in &self.order {
            if conn == HOST_CONNECTION || conn == except {
                continue;
            }
            let (Some(state), Some(handle)) = (self.roles.get(&conn), players.get(conn)) else {
                continue;
            };
            let fpc = self.fpc.get(&conn);
            // Team.Dead for the non-playing roles.
            let team = if state.is_alive() {
                self.spawnpoints.team(state.role as i32).unwrap_or(6)
            } else {
                5
            };
            let stats = self.spawnpoints.stats(state.role as i32);
            let (radius, height) = stats.map_or((0.36, 1.8), |s| (s.radius, s.height));
            // FpcScaleController: the hub's localScale scales the CharacterController too.
            let scale = self.scale(conn);
            let radius = radius * scale[0].max(scale[2]);
            let height = height * scale[1];
            out.push(Viewer {
                conn,
                player_id: handle.player_id,
                team,
                fpc: fpc.is_some(),
                position: state.position,
                camera: self.camera(conn, state),
                x_screen_edge: self
                    .x_screen_edges
                    .get(&conn)
                    .copied()
                    .unwrap_or(DEFAULT_X_SCREEN_EDGE),
                recent: self.recent_bounds(conn, state.position, TARGET_BACKTRACKING, now),
                radius,
                height,
            });
        }
        out
    }

    // Movement stores look samples in FpcState, not in the role's spawn snapshot.
    fn role_with_live_yaw(&self, conn: ConnectionId) -> PlayerRole {
        let mut role = self.roles.get(&conn).copied().unwrap_or_default();
        role.yaw = self.view_yaw(conn, role.yaw);
        role
    }

    /// The player's look yaw in world space. `FpcMouseLook.GetSyncValues` encodes the
    /// horizontal angle relative to the waypoint the player stands in, and
    /// `FpcMouseLook.UpdateRotation` turns it back with `WaypointBase.GetWorldRotation`. Inside
    /// a rotated elevator chamber the synced value is therefore not a world yaw on its own.
    pub fn view_yaw(&self, conn: ConnectionId, fallback: f32) -> f32 {
        self.fpc.get(&conn).map_or(fallback, |f| {
            // `FpcMouseLook.UpdateRotation`: a synced yaw is relative to
            // `Motor.ReceivedPosition.WaypointId`, not to the pose the server accepted. At a wall
            // or in a corner the sweep can hold the old waypoint while the client has already
            // moved into the next one; using the accepted pose rotates the camera/hitboxes into
            // the wrong frame for as long as the look keeps coming in.
            let waypoint = self
                .motors
                .get(&conn)
                .and_then(|m| m.received())
                .map_or(f.position.waypoint, |r| r.waypoint);
            self.waypoints
                .world_yaw(waypoint, f.rot_h as f32 / 65535.0 * 360.0)
        })
    }

    pub(crate) fn camera(&self, conn: ConnectionId, state: &PlayerRole) -> Camera {
        let height = self.camera_height(conn, state.role);
        let (yaw, pitch) = self.fpc.get(&conn).map_or((state.yaw, 0.0), |f| {
            (
                self.view_yaw(conn, state.yaw),
                -88.0 + 176.0 * (f.rot_v as f32 / 65535.0),
            )
        });
        Camera {
            position: add(state.position, [0.0, height, 0.0]),
            yaw,
            pitch,
        }
    }

    /// Every SCP-173's and SCP-049's frame update.
    fn update_abilities(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        let mut logs = Vec::new();
        logs.extend(self.update_scp049(players, world, server, now));
        let Some(p) = self.scp173_params.clone() else {
            return logs;
        };
        let owners: Vec<ConnectionId> = self.scp173.keys().copied().collect();
        for conn in owners {
            let me = self.me(conn, players, now);
            let viewers = self.viewers(conn, players, now);
            let Some(mut s) = self.scp173.remove(&conn) else {
                continue;
            };
            let before = s.current_observers();
            let actions = s.update(&p, &self.context(now), &me, &viewers);
            let after = s.current_observers();
            self.scp173.insert(conn, s);
            if before != after {
                logs.push(format!("SCP-173 (connection {conn}) has {after} observers"));
            }
            for a in actions {
                logs.extend(self.run_action(conn, a, players, world, server, now));
            }
        }
        logs
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn send_subroutine(
        &self,
        owner: ConnectionId,
        index: u8,
        payload: Vec<u8>,
        to: &Recipients,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let (Some(handle), Some(state)) = (players.get(owner), self.roles.get(&owner)) else {
            return;
        };
        let msg = SubroutineMessage {
            index,
            target: handle.player_id,
            role: state.role,
            payload,
        };
        let mut w = NetworkWriter::new();
        msg.write(&mut w);
        let packed = pack(self.network.subroutine_id, w.as_bytes());
        for &receiver in &self.order {
            if receiver == HOST_CONNECTION {
                continue;
            }
            let send = match to {
                Recipients::All => true,
                Recipients::Only(list) => list.contains(&receiver),
                Recipients::Near { position, distance } => {
                    !self.fpc.contains_key(&receiver)
                        || sqr_distance(self.position_of(receiver), *position)
                            <= distance * distance
                }
            };
            if send {
                server.send_packed(receiver, &packed, RELIABLE, now);
            }
        }
    }

    fn run_action(
        &mut self,
        owner: ConnectionId,
        action: Action,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        match action {
            Action::Rpc { index, payload, to } => {
                self.send_subroutine(owner, index, payload, &to, players, server, now);
                Vec::new()
            }
            Action::Teleport(position) => {
                self.teleport(owner, position, server, now);
                vec![format!("SCP-173 (connection {owner}) teleported")]
            }
            Action::Hitmarker => {
                let mut w = NetworkWriter::new();
                write_hitmarker(&mut w, 1.0);
                server.send_packed(
                    owner,
                    &pack(self.network.hitmarker_id, w.as_bytes()),
                    RELIABLE,
                    now,
                );
                Vec::new()
            }
            Action::Kill(victim) => {
                let Some(attacker) = self.attacker(owner, players) else {
                    return Vec::new();
                };
                let kill = DamageHandler::scp_kill(attacker, translation::SCP173);
                // `Scp173TantrumAbility.CheckDeath`: a Stained victim rewards the shield.
                let stained = self
                    .effects
                    .active(victim, Status::Stained, self.simulation_now);
                let victim_role = self.roles.get(&victim).map_or(role::NONE, |r| r.role);
                if self.kill(victim, &kill, players, world, server, now) {
                    if stained && let Some(s) = self.scp173.get(&owner) {
                        let reward = s.stained_kill_reward(victim_role);
                        let max = self
                            .health
                            .get(&owner)
                            .and_then(|h| self.scp_shield_max(role::SCP_173, h));
                        if let (Some(h), Some(max)) = (self.health.get_mut(&owner), max) {
                            h.hume_shield = (h.hume_shield + reward).min(max);
                            self.send_health(owner, players, server, now);
                        }
                    }
                    vec![format!(
                        "connection {victim} was killed by {} (connection {owner})",
                        role_name(kill.attacker_role().unwrap_or(role::NONE))
                    )]
                } else {
                    Vec::new()
                }
            }
            Action::BreakWindowsNear { position, radius } => {
                let attacker_is_scp = self
                    .roles
                    .get(&owner)
                    .is_some_and(|state| is_scp(state.role));
                let broken = self.windows.damage_near(
                    position,
                    radius,
                    attacker_is_scp,
                    Some(owner),
                    &self.schema,
                    world,
                    self.physics.as_mut(),
                );
                vec![format!(
                    "SCP-173 (connection {owner}) broke {broken} window(s) while blinking"
                )]
            }
            Action::Tantrum(position) => {
                self.spawn_tantrum(position, None, tantrum::SOURCE_OFFSET, world, server, now);
                vec![format!("SCP-173 (connection {owner}) left a tantrum")]
            }
        }
    }

    pub(crate) fn attacker(&self, conn: ConnectionId, players: &Players) -> Option<Attacker> {
        let handle = players.get(conn)?;
        Some(Attacker {
            net_id: handle.net_id,
            player_id: handle.player_id,
            nickname: self.nicknames.get(&conn).cloned().unwrap_or_default(),
            role: self.roles.get(&conn)?.role,
            unit_name_id: self.roles.get(&conn)?.unit_name_id,
        })
    }

    /// `PlayerStats.DealDamage` with an instant kill, then `KillPlayer`: the ragdoll, the
    /// inventory dropped as pickups, and the spectator role with the death screen.
    pub fn kill(
        &mut self,
        victim: ConnectionId,
        kill: &DamageHandler,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        self.kill_with_drops(victim, kill, players, world, server, now, true)
    }

    /// `CassieScpTerminationAnnouncement.AnnounceScpTermination`: only an SCP (zombies excluded)
    /// or the last remaining flamingo makes a termination announcement, provided the death
    /// handler supplies a non-empty `CassieDeathAnnouncement`.
    fn announce_scp_termination(&mut self, role: i8, kill: &DamageHandler) {
        let scp = crate::roles::team_of(role) == team::SCPS && role != role::SCP_049_2;
        let flamingo =
            is_flamingo(role) && self.roles.values().filter(|r| is_flamingo(r.role)).count() == 1;
        if !scp && !flamingo {
            return;
        }
        // The native footprint snapshots the unit ID at attack time. Looking at the
        // attacker's current role here would select the wrong wave after a role change.
        if kill.has_cassie_attacker_handler()
            && let Some(attacker) = &kill.attacker
            && crate::roles::team_of(attacker.role) == team::FOUNDATION_FORCES
        {
            let unit = self
                .unit_names
                .name_at(attacker.unit_name_id)
                .unwrap_or_default();
            let translated = respawn::unit_name_for_cassie(&unit);
            let announcement = format!("CONTAINEDSUCCESSFULLY CONTAINMENTUNIT {translated}");
            self.cassie
                .enqueue(crate::cassie::Announcement::scp_termination(
                    role,
                    &announcement,
                    vec![Part {
                        kind: ty::CONTAIN_UNIT,
                        data: vec![unit],
                    }],
                ));
            return;
        }
        if kill.has_cassie_attacker_handler()
            && let Some(attacker) = &kill.attacker
            && crate::roles::team_of(attacker.role) == team::SCPS
        {
            let (number, spaced) = crate::roles::cassie_scp_number(attacker.role);
            let announcement = format!("TERMINATED BY SCP {spaced}");
            self.cassie
                .enqueue(crate::cassie::Announcement::scp_termination(
                    role,
                    &announcement,
                    vec![Part {
                        kind: ty::TERMINATED_BY_SCP,
                        data: vec![number.to_owned()],
                    }],
                ));
            return;
        }
        let Some((announcement, subtitles)) = (match &kill.kind {
            Kind::Marshmallow => Some((
                cassie_death::MARSHMALLOW_ANNOUNCEMENT,
                vec![Part {
                    kind: ty::TERMINATED_BY_MARSHMALLOW_MAN,
                    data: Vec::new(),
                }],
            )),
            Kind::Warhead => Some((
                cassie_death::WARHEAD_ANNOUNCEMENT,
                vec![Part {
                    kind: ty::TERMINATED_BY_WARHEAD,
                    data: Vec::new(),
                }],
            )),
            // `UniversalDamageHandler.CassieDeathAnnouncement` is a server-side field; it is
            // deliberately absent from the handler's wire data.
            Kind::Universal {
                cassie: Some(override_),
                ..
            } => Some((
                override_.announcement,
                vec![Part {
                    kind: override_.subtitle,
                    data: Vec::new(),
                }],
            )),
            Kind::Universal { cassie: None, .. } => Some((
                cassie_death::DEFAULT_ANNOUNCEMENT,
                vec![Part {
                    kind: ty::TERMINATION_CAUSE_UNSPECIFIED,
                    data: Vec::new(),
                }],
            )),
            Kind::Firearm { .. }
            | Kind::CustomReasonFirearm { .. }
            | Kind::Explosion { .. }
            | Kind::Recontained
            | Kind::GrayCandy
            | Kind::MicroHid { .. }
            | Kind::Scp018 { .. }
            | Kind::Disruptor { .. }
            | Kind::Jailbird { .. }
            | Kind::Snowball { .. }
            | Kind::Scp1509 { .. }
            | Kind::Scp939 { .. }
            | Kind::Scp953 { .. }
            | Kind::Scp1507 => kill
                .cassie_human_attacker()
                .map(|(announcement, subtitle)| {
                    (
                        announcement,
                        vec![Part {
                            kind: subtitle,
                            data: Vec::new(),
                        }],
                    )
                })
                .or_else(|| {
                    let needs_default = kill.attacker.as_ref().is_none_or(|attacker| {
                        matches!(
                            crate::roles::team_of(attacker.role),
                            team::DEAD | team::OTHER_ALIVE
                        )
                    });
                    needs_default.then(|| {
                        (
                            cassie_death::DEFAULT_ANNOUNCEMENT,
                            vec![Part {
                                kind: ty::TERMINATION_CAUSE_UNSPECIFIED,
                                data: Vec::new(),
                            }],
                        )
                    })
                }),
            _ => None,
        }) else {
            return;
        };
        self.cassie
            .enqueue(crate::cassie::Announcement::scp_termination(
                role,
                announcement,
                subtitles,
            ));
    }

    /// `IDeathRagdollModifier` and `IDeathInventoryModifier` can suppress drops.
    #[allow(clippy::too_many_arguments)]
    fn kill_with_drops(
        &mut self,
        victim: ConnectionId,
        kill: &DamageHandler,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        leave_drops: bool,
    ) -> bool {
        let (Some(state), Some(handle)) = (self.roles.get(&victim).copied(), players.get(victim))
        else {
            return false;
        };
        if !state.is_alive() {
            return false;
        }
        // `PlayerStats.OnAnyPlayerDied` fires before the ragdoll, the drops and the role reset;
        // the role must still be the victim's SCP role when CASSIE reads it.
        self.announce_scp_termination(state.role, kill);
        let attacker_conn = kill.attacker.as_ref().and_then(|att| {
            self.order
                .iter()
                .copied()
                .find(|&c| players.get(c).is_some_and(|p| p.net_id == att.net_id))
        });
        // `PlayerStats.OnAnyPlayerDied` fires before the ragdoll and the drops.
        self.mimicry_on_death(victim, kill, players, server, now);
        self.pocket_dimension.decayed(victim);
        self.queue_friendly_fire_death(victim, kill, attacker_conn);
        // `HidStoppedReward.OnAnyPlayerDied`: dying while holding a wound-up Micro-HID.
        let hid_readiness = self.inventories.as_ref().and_then(|inv| {
            let (serial, item_type) = inv.current(victim)?;
            if item_type != crate::inventory::item::MICRO_HID {
                return None;
            }
            inv.microhids.get(serial).map(|instance| instance.windup)
        });
        if let Some(readiness) = hid_readiness {
            // `HidStoppedReward.OnAnyPlayerDied` ignores the Micro-HID damage cooldown.
            self.scp079_hid_stopped(victim, readiness, now, false);
        }
        let victim_ctx = self.firearm_owner_context(victim, now);
        if let Some(inv) = &mut self.inventories {
            for (serial, item_type) in inv.items(victim) {
                if inv.firearms.is_firearm(item_type) {
                    let effects = inv.firearms.on_owner_dying(serial, &victim_ctx, now);
                    inv.push_effects(victim, serial, item_type, effects);
                }
            }
        }
        // `Scp127TierManagerModule.OnAnyPlayerDied` scans every instance, not just the
        // victim's equipped weapons: a gun passed to another player still holds their record.
        if let Some(inv) = &mut self.inventories {
            for (serial, item_type, effect) in inv.firearms.scp127_on_player_died(victim_ctx.net_id)
            {
                inv.push_effects(victim, serial, item_type, vec![effect]);
            }
        }
        if let Some(att_conn) = attacker_conn.filter(|&c| c != victim) {
            let att_ctx = self.firearm_owner_context(att_conn, now);
            if let Some(inv) = &mut self.inventories
                && let Some((serial, item_type)) = inv.current(att_conn)
                && inv.firearms.is_firearm(item_type)
            {
                let effects = inv
                    .firearms
                    .on_target_killed(serial, &att_ctx, state.role, now);
                inv.push_effects(att_conn, serial, item_type, effects);
            }
        }
        self.on_scp1509_kill(victim, attacker_conn, kill, players, world, server, now);
        self.scp079_on_death(victim, kill, players, world, server, now);
        if let Some(wave) = Wave::for_team(self.team_of(victim) as u8) {
            self.waves.on_death(wave);
        }
        self.record_kill_objective(victim, kill, world, server, now);
        if kill
            .attacker_role()
            .and_then(|r| self.spawnpoints.team(r as i32))
            == Some(team::SCPS as i32)
            && let Some(summary) = &mut self.summary
        {
            summary.end.scp_kills += 1;
        }
        let dead = DeadPlayer {
            conn: victim,
            player_id: handle.player_id,
            role: state.role,
            nickname: self.nicknames.get(&victim).cloned().unwrap_or_default(),
            position: state.position,
            // The ragdoll is spawned from the camera the client saw, so it uses the same
            // `FpcMouseLook` waypoint frame as hit registration, not the accepted pose's.
            yaw: self.view_yaw(victim, state.yaw),
            velocity: kill
                .scp939_velocity(state.position, &self.waypoints)
                .unwrap_or_else(|| self.ragdoll_velocity(victim)),
        };
        if leave_drops {
            // Scp3114Disguise._prevUnitIds and Scp3114Ragdoll.Network_disguiseRole.
            let unit_name_id = state.unit_name_id;
            let disguise_role = if state.role == crate::scp3114::ROLE {
                Some(
                    self.scp3114_death_disguise_role(victim)
                        .unwrap_or(role::NONE),
                )
            } else {
                None
            };
            if let Some(net_id) = self.ragdolls.spawn_with_unit_name(
                world,
                server,
                &self.waypoints,
                &dead,
                kill,
                now,
                unit_name_id,
                disguise_role,
            ) {
                self.ragdolls_alive.push((net_id, now));
                self.scp953_grapple_ragdoll_created(victim, handle.net_id, net_id, server, now);
                // `RagdollManager.AllRagdolls` with the data the corpse abilities read.
                self.ragdoll_records.insert(
                    net_id,
                    crate::damage::RagdollRecord {
                        net_id,
                        owner: Some(victim),
                        owner_player_id: handle.player_id,
                        role: state.role,
                        position: state.position,
                        creation_time: now,
                        attacker_handler: kill.attacker.is_some(),
                        // `Scp049ResurrectAbility.Init`: a zombie becoming a spectator is a
                        // dead zombie its doctor may revive again.
                        dead_zombie: state.role == role::SCP_049_2,
                        consumed: false,
                    },
                );
            }
        }
        // `Scp049DamageHandler.ApplyDamage`: every SCP-049's sense processes the kill.
        if matches!(kill.kind, Kind::Scp049 { .. }) {
            self.on_scp049_kill(victim, players, world, server, now);
        }
        self.reset_medicine(victim, players, world, server, now);
        self.reset_scp1576(victim, players, world, server, now);
        self.reset_candy(victim);
        self.reset_visor(victim, server, now);
        if leave_drops
            && let Some(inv) = &mut self.inventories
            && state.position.iter().all(|v| v.is_finite())
        {
            let position = add(state.position, [0.0, 0.25, 0.0]);
            for (item, amount) in inv.ammo_entries(victim) {
                self.searches.drop_ammo_all(
                    victim,
                    item,
                    amount,
                    position,
                    inv,
                    players,
                    world,
                    server,
                    now,
                    &self.waypoints,
                );
            }
        }
        if leave_drops {
            self.drop_items_at(victim, state.position, players, world, server, now);
        }
        let mut screen = NetworkWriter::new();
        kill.write_death_screen(&mut screen, dead.velocity);
        self.player_meta
            .death_screens
            .insert(victim, screen.into_bytes());
        self.set_role_with_context(
            victim,
            role::SPECTATOR,
            players,
            world,
            server,
            now,
            &mut rand::thread_rng(),
            "damage",
            "death",
        );
        // `Traumatized.OnAnyPlayerDied`: when the last SCP-106 dies, everyone who escaped the
        // Pocket Dimension loses the trauma effect.
        if state.role == role::SCP_106
            && !self
                .roles
                .values()
                .any(|r| r.is_alive() && r.role == role::SCP_106)
        {
            for conn in self.order.iter().copied() {
                self.effects
                    .disable(conn, Status::Traumatized, players, world);
            }
        }
        true
    }

    fn record_kill_objective(
        &mut self,
        victim: ConnectionId,
        handler: &DamageHandler,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(attacker) = &handler.attacker else {
            return;
        };
        if world.get(attacker.net_id).and_then(|o| o.owner()).is_none() {
            return;
        }
        let Some(attacker_team) = self.spawnpoints.team(attacker.role as i32) else {
            return;
        };
        let Some(wave) = Wave::for_team(attacker_team as u8) else {
            return;
        };
        let victim_team = self.team_of(victim);
        if !is_enemy(attacker_team, victim_team) {
            return;
        }
        // HumanKillObjective.IsValidEnemy and reward constants.
        let reward = match victim_team as u8 {
            team::SCPS if self.roles[&victim].role == role::SCP_049_2 => (5.0, 0.0),
            team::SCPS => (10.0, 15.0),
            team::FOUNDATION_FORCES | team::CHAOS_INSURGENCY => (4.0, 1.0),
            team::SCIENTISTS | team::CLASS_D
                if self
                    .inventories
                    .as_ref()
                    .is_some_and(|i| i.holds_weapon(victim)) =>
            {
                (4.0, 1.0)
            }
            _ => return,
        };
        self.waves.reward(wave, reward.0, reward.1);
        let Some(victim_role) = self.roles.get(&victim).map(|r| r.role) else {
            return;
        };
        self.send_objective(
            crate::objectives::Completion::Kill {
                actor: crate::objectives::HubFootprint::new(
                    attacker.nickname.clone(),
                    attacker.role,
                ),
                victim: crate::objectives::HubFootprint::new(
                    self.nicknames
                        .get(&victim)
                        .cloned()
                        .unwrap_or_else(|| "???".into()),
                    victim_role,
                ),
                influence: reward.1,
                time: -reward.0 as f32,
            },
            server,
            now,
        );
    }

    fn record_damage_objective(
        &mut self,
        victim: ConnectionId,
        handler: &DamageHandler,
        stats: &Health,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if self.team_of(victim) != team::SCPS as i32 || self.roles[&victim].role == role::SCP_049_2
        {
            return;
        }
        let Some(wave) = handler
            .attacker_role()
            .and_then(|r| self.spawnpoints.team(r as i32))
            .and_then(|t| Wave::for_team(t as u8))
        else {
            return;
        };
        // HumanDamageObjective: new 10% HP-loss thresholds grant 2 seconds and 1 influence each.
        let step = ((1.0 - stats.health / stats.max_health) * 10.0).floor() as i32;
        let recorded = self.scp_damage_steps.entry(victim).or_default();
        if step > *recorded && step < 10 {
            let gained = step - *recorded;
            *recorded = step;
            self.waves
                .reward(wave, 2.0 * f64::from(gained), gained as f32);
            if let (Some(attacker), Some(victim_role)) = (
                handler.attacker.as_ref(),
                self.roles.get(&victim).map(|r| r.role),
            ) {
                self.send_objective(
                    crate::objectives::Completion::Damage {
                        actor: crate::objectives::HubFootprint::new(
                            attacker.nickname.clone(),
                            attacker.role,
                        ),
                        victim: crate::objectives::HubFootprint::new(
                            self.nicknames
                                .get(&victim)
                                .cloned()
                                .unwrap_or_else(|| "???".into()),
                            victim_role,
                        ),
                        influence: gained as f32,
                        time: -2.0 * gained as f32,
                    },
                    server,
                    now,
                );
            }
        }
    }

    /// `IHealthbarRole.MaxHealth` (SCPs get 10% more when overflowing) and the full hume shield
    /// of a role, for living roles.
    fn spawn_health(&self, state: &PlayerRole) -> Option<Health> {
        if !state.is_alive() {
            return None;
        }
        let stats = self.spawnpoints.stats(state.role as i32)?;
        let mut max = stats.max_health;
        if is_scp(state.role) && self.scps_overflowing {
            max *= 1.1;
        }
        Some(Health {
            health: max,
            max_health: max,
            hume_shield: stats.hume_shield.unwrap_or(0.0),
            ..Default::default()
        })
    }

    /// `IHealthbarRole.MaxHealth` of the player's current role (`SetMaxHealthCommand`).
    pub fn role_max_health(&self, conn: ConnectionId) -> Option<f32> {
        let state = self.roles.get(&conn)?;
        // `ZombieRole.MaxHealth` is the synced value.
        if state.role == role::SCP_049_2 {
            return self
                .zombie_health
                .get(&conn)
                .map(|&(max, _)| f32::from(max));
        }
        self.spawn_health(state).map(|h| h.max_health)
    }

    /// `CharacterClassManager.RoundStarted`.
    pub fn round_started(&self) -> bool {
        self.started_at.is_some()
    }

    /// `RoundSummary.SummaryActive`.
    pub fn round_summary_active(&self) -> bool {
        self.summary.as_ref().is_some_and(|s| s.end.showing())
    }

    /// `PlayerRolesUtils.GetTeam`: the dead for players without a living role.
    pub fn team_of(&self, conn: ConnectionId) -> i32 {
        match self.roles.get(&conn) {
            Some(r) if r.is_alive() => self
                .spawnpoints
                .team(r.role as i32)
                .unwrap_or(team::OTHER_ALIVE as i32),
            _ => team::DEAD as i32,
        }
    }

    /// `FriendlyFireHandler.IsFriendlyFire` + `OnAnyDamaged`/`OnAnyDied`: a friendly hit or kill
    /// queues the detector action for the main loop (`admin::detector`).
    fn check_friendly_fire(
        &mut self,
        victim: ConnectionId,
        handler: &DamageHandler,
        attacker_conn: Option<ConnectionId>,
        died: bool,
        damage: f32,
    ) -> Option<crate::friendly_fire::Trigger> {
        if self.friendly_fire.paused() || handler.ignores_friendly_fire_detector() {
            return None;
        }
        let attacker = handler.attacker.as_ref()?;
        let Some(conn) = attacker_conn else {
            // `ExplosionDamageHandler` whose attacker left: only deaths count.
            if !died || !matches!(handler.kind, crate::damage::Kind::Explosion { .. }) {
                return None;
            }
            let identity = self.friendly_fire_identity(None, attacker.net_id);
            return self
                .friendly_fire
                .explosion_after_disconnecting(attacker, identity);
        };
        if conn == victim {
            return None;
        }
        let attacker_team = self.spawnpoints.team(i32::from(attacker.role))?;
        if crate::roles::faction(self.team_of(victim)) != crate::roles::faction(attacker_team) {
            return None;
        }
        let victim_is_class_d = self
            .roles
            .get(&victim)
            .is_some_and(|r| r.role == role::CLASS_D);
        if self.friendly_fire.config().ignore_class_d
            && victim_is_class_d
            && attacker.role == role::CLASS_D
        {
            return None;
        }
        let immunity = self.sss_permission_cache.get(&conn).copied().unwrap_or(0)
            & sl_admin::permissions::perm::FRIENDLY_FIRE_DETECTOR_IMMUNITY
            != 0;
        if immunity {
            return None;
        }
        let now = self.simulation_now;
        let identity = self.friendly_fire_identity(Some(conn), attacker.net_id);
        if died {
            self.friendly_fire
                .register_kill(conn, attacker, identity, now)
        } else {
            self.friendly_fire
                .register_damage(conn, attacker, damage, identity, now)
        }
    }

    /// Queues the detector action a damage event produced.
    fn queue_friendly_fire_damage(
        &mut self,
        victim: ConnectionId,
        handler: &DamageHandler,
        attacker: Option<ConnectionId>,
        damage: f32,
    ) {
        if let Some(trigger) = self.check_friendly_fire(victim, handler, attacker, false, damage) {
            self.friendly_fire_triggers.push(trigger);
        }
    }

    /// Queues the detector action a death event produced.
    fn queue_friendly_fire_death(
        &mut self,
        victim: ConnectionId,
        handler: &DamageHandler,
        attacker: Option<ConnectionId>,
    ) {
        if let Some(trigger) = self.check_friendly_fire(victim, handler, attacker, true, 0.0) {
            self.friendly_fire_triggers.push(trigger);
        }
    }

    /// `ConfigFile.ReloadGameConfigs`: the `ff_detector_*` settings.
    pub fn set_friendly_fire_config(&mut self, config: crate::friendly_fire::Config) {
        self.friendly_fire.set_config(config);
    }

    /// `FriendlyFireConfig.PauseDetector` and the detector counters (for `friendlyfiredetector`).
    pub fn friendly_fire(&self) -> &crate::friendly_fire::FriendlyFire {
        &self.friendly_fire
    }

    pub fn set_friendly_fire_paused(&mut self, paused: bool) {
        self.friendly_fire.set_paused(paused);
    }

    /// The actions the main loop executes (`admin::detector::execute`).
    pub fn take_friendly_fire_triggers(&mut self) -> Vec<crate::friendly_fire::Trigger> {
        std::mem::take(&mut self.friendly_fire_triggers)
    }

    /// `authManager.UserId` and `connectionToClient.address`: what a `Footprint` of this player
    /// carries, kept for the detector's explosion-after-disconnection bans.
    pub fn set_player_identity(&mut self, conn: ConnectionId, user_id: Option<String>, ip: String) {
        // The detector footprint and any prepared identity-dependent work both
        // follow the newest identity for this connection id.
        self.player_meta.touch(conn);
        self.player_meta
            .player_identities
            .insert(conn, (user_id, ip));
    }

    /// The identity the detector's `Footprint` would have captured.
    fn friendly_fire_identity(
        &self,
        conn: Option<ConnectionId>,
        net_id: u32,
    ) -> Option<(Option<String>, String)> {
        if let Some(conn) = conn {
            return self.player_meta.player_identities.get(&conn).cloned();
        }
        self.player_meta.retired_identities.get(&net_id).cloned()
    }

    /// `PlayerStats.DealDamage`: the handler applied to the victim's health; a death runs
    /// `KillPlayer`. Returns what happened and the damage the handler ended up with.
    #[allow(clippy::too_many_arguments)]
    pub fn deal_damage(
        &mut self,
        victim: ConnectionId,
        mut handler: DamageHandler,
        attacker: Option<ConnectionId>,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> (Outcome, f32) {
        // PlayerStats.DealDamage: god mode takes nothing.
        if self.has_admin_flag(victim, admin::admin_flag::GOD_MODE) {
            return (Outcome::Nothing, 0.0);
        }
        let Some(mut stats) = self.health.get(&victim).cloned() else {
            return (Outcome::Nothing, 0.0);
        };
        // `PitDeath.GetDamageModifier` cancels ordinary fall damage while pending.
        if matches!(
            handler.kind,
            Kind::Universal {
                translation: translation::FALLDOWN,
                ..
            }
        ) && self
            .effects
            .active(victim, Status::PitDeath, self.simulation_now)
        {
            return (Outcome::Nothing, 0.0);
        }
        // `StandardDamageHandler.ApplyDamage` applies PitDeath's kill before effect modifiers.
        let pit_kill = handler.damage == crate::damage::KILL
            && matches!(
                handler.kind,
                Kind::Universal {
                    translation: translation::CRUSHED,
                    ..
                }
            );
        let role = self.roles.get(&victim).map_or(-1, |r| r.role);
        // `AttackerDamageHandler.ProcessDamage`/`DisableSpawnProtect` and
        // `SpawnProtected.GetDamageModifier`: a protected player takes nothing from anybody
        // but themselves (`prevent_all` covers non-player sources), and a protected shooter
        // deals no damage either while `spawn_protect_can_shoot` is set.
        if self.config.spawn_protect.enabled && !pit_kill {
            let protected_shooter = self.config.spawn_protect.can_shoot
                && attacker.is_some_and(|a| a != victim && self.spawn_protected(a));
            let protected_victim = self.spawn_protected(victim)
                && match attacker {
                    Some(a) if a != victim => true,
                    None if self.config.spawn_protect.prevent_all => true,
                    _ => false,
                };
            if protected_shooter {
                // `AttackerDamageHandler.DisableSpawnProtect` zeroes the damage before the
                // victim's damage modifiers run, so no `SpawnProtected` pulse is sent.
                return (Outcome::Nothing, 0.0);
            }
            if protected_victim {
                // `SpawnProtected.CancelDamage` sends a pulse to the protected victim and their
                // spectators exactly when it cancels the damage.
                self.send_effect_pulse(
                    victim,
                    crate::effects::Effect::SpawnProtected,
                    players,
                    world,
                    server,
                    now,
                );
                return (Outcome::Nothing, 0.0);
            }
        }
        // IDamageHandlerProcessingRole (Scp3114DamageProcessor) runs before ApplyDamage.
        self.scp3114_process_damage(victim, &mut handler);
        self.scp953_process_damage(victim, &mut handler, now);
        let grenade = matches!(handler.kind, Kind::Explosion { .. });
        // `StandardDamageHandler.ProcessDamage` runs after the firearm's hitbox choice and
        // armor, multiplying by every enabled `IDamageModifierEffect`.
        let hitbox = handler.hitbox(crate::roles::is_human(role));
        let rainbow =
            Status::rainbow_multiplier(self.effects.intensity(victim, Status::RainbowTaste));
        let mut damage_multiplier = 1.0;
        // `Metal.GetDamageModifier`: 0.2 for ordinary damage, 0.05 for fall damage (below
        // 35 it deals nothing and the area hit is not triggered), and no reduction at all for a
        // -1 handler. The fall branch also pipes nearby players with `GrayCandyDamageHandler`.
        let mut metal_fall = None;
        if self
            .effects
            .active(victim, Status::Metal, self.simulation_now)
        {
            if matches!(
                handler.kind,
                Kind::Universal {
                    translation: translation::FALLDOWN,
                    ..
                }
            ) {
                if handler.damage < 35.0 {
                    damage_multiplier = 0.0;
                } else {
                    metal_fall = Some(handler.damage);
                    damage_multiplier *= 0.05;
                }
            } else if handler.damage != crate::damage::KILL {
                damage_multiplier *= 0.2;
            }
        }
        for effect in crate::effects::ALL {
            if !self.effects.active(victim, effect, self.simulation_now) {
                continue;
            }
            damage_multiplier *= effect.damage_multiplier(
                self.effects.intensity(victim, effect),
                hitbox == Hitbox::Body,
                rainbow,
            );
        }
        let info = Victim {
            role,
            is_attacker: if grenade {
                players.get(victim).is_some_and(|p| {
                    handler
                        .attacker
                        .as_ref()
                        .is_some_and(|a| a.net_id == p.net_id)
                })
            } else {
                attacker == Some(victim)
            },
            enemy: if grenade {
                handler
                    .attacker_role()
                    .and_then(|r| self.spawnpoints.team(r as i32))
                    .is_none_or(|t| is_enemy(t, self.team_of(victim)))
            } else {
                attacker.is_none_or(|a| is_enemy(self.team_of(a), self.team_of(victim)))
            },
            role_armor: self.spawnpoints.stats(role as i32).and_then(|s| s.armor),
            body_armor: if is_scp(role) {
                None
            } else {
                self.inventories.as_ref().and_then(|i| i.body_armor(victim))
            },
            damage_multiplier,
        };
        // `Scp1509Resurrected.GetDamageModifier`: a `StandardDamageHandler` with -1 damage is
        // always applied, everything else takes nothing during the 3 s window that starts
        // when the resurrection effect is enabled (not when it is later disabled).
        if handler.damage != crate::damage::KILL
            && self
                .effects
                .active(victim, Status::Scp1509Resurrected, self.simulation_now)
            && self.scp1509_save_at.get(&victim).is_some_and(|&saved| {
                self.simulation_now <= saved + crate::scp1509::DAMAGE_IMMUNITY_TIME
            })
        {
            return (Outcome::Nothing, 0.0);
        }
        // `Prismatic.GetDamageModifier`: the rainbow candy's death save and its 0.25 s damage /
        // 2 s tesla immunity windows. The effect disables itself when it saves the player.
        match self.prismatic_modifier(victim, &handler, &mut stats, players, world, server, now) {
            scp330::PrismaticModifier::Normal => {}
            scp330::PrismaticModifier::Immune => {
                return (Outcome::Nothing, 0.0);
            }
            scp330::PrismaticModifier::Saved => {
                self.health.insert(victim, stats);
                self.send_health(victim, players, server, now);
                return (Outcome::Nothing, 0.0);
            }
        }
        // A single canonical hook; adapters must not apply the damage themselves.
        let mut event = sl_plugin_api::BeforeDamage::new(victim, attacker, handler.damage);
        server.plugin_events().dispatch(&mut event);
        if sl_plugin_api::Cancellable::is_cancelled(&event) {
            return (Outcome::Nothing, 0.0);
        }
        handler.damage = event.damage();
        // `AntiScp207.GetDamageModifier`: the cola's death save and its immunity windows.
        match self.anti_scp207_modifier(
            victim, &handler, &mut stats, &info, players, world, server, now,
        ) {
            cola::AntiScp207Modifier::Normal => {}
            cola::AntiScp207Modifier::Immune => {
                return (Outcome::Nothing, 0.0);
            }
            cola::AntiScp207Modifier::Saved => {
                self.health.insert(victim, stats);
                self.send_health(victim, players, server, now);
                return (Outcome::Nothing, 0.0);
            }
        }
        let outcome = apply_damage(&mut handler, &mut stats, &info, self.config.ff_multiplier());
        let previous_shield = self
            .health
            .get(&victim)
            .map_or(0.0, |health| health.hume_shield);
        self.send_scp_shield_break(
            victim,
            previous_shield,
            stats.hume_shield,
            players,
            server,
            now,
        );
        if outcome != Outcome::Nothing {
            self.mimicry_on_damage(victim, attacker, &handler, now);
        }
        match outcome {
            Outcome::Nothing => {}
            Outcome::Damaged {
                health: health_dealt,
                hume_shield: hume_dealt,
            } => {
                self.queue_friendly_fire_damage(victim, &handler, attacker, handler.damage);
                if handler.attacker.is_some() {
                    self.record_damage_objective(victim, &handler, &stats, server, now);
                }
                self.hume_shield.on_damaged(victim, self.simulation_now);
                if let Some(shield) = self.spawnpoints.shield(role).filter(|s| s.dynamic()) {
                    self.shields
                        .scp_shield_regen_at
                        .insert(victim, now + f64::from(shield.regeneration_cooldown));
                }
                self.on_scp1853_damaged(
                    victim,
                    attacker,
                    &handler,
                    health_dealt,
                    self.simulation_now,
                );
                // `Scp096TargetsTracker.AddTargetOnDamage`: the attacker becomes a target.
                if role == role::SCP_096 && handler.attacker.is_some() {
                    self.on_scp096_damaged(victim, attacker, players, world, server, now);
                }
                if role == role::SCP_953 {
                    let standard = !matches!(handler.kind, Kind::Universal { .. });
                    self.on_scp953_damaged(
                        victim,
                        attacker,
                        health_dealt + hume_dealt,
                        standard,
                        players,
                        world,
                        server,
                        now,
                    );
                }
                // `Scp939DamagedEffect.OnDamaged`.
                if role == role::SCP_939 && handler.attacker.is_some() {
                    self.on_scp939_damaged(
                        victim,
                        attacker,
                        health_dealt + hume_dealt,
                        health_dealt,
                        hume_dealt,
                        players,
                        world,
                        server,
                        now,
                    );
                }
                self.scp079_on_damaged(victim, attacker, &handler, health_dealt, now);
                // Scp3114Strangle.OnThisPlayerDamaged: a held attacker taking damage
                // interrupts its strangle (after the immunity window).
                self.scp3114_on_damaged(victim, players, world, server, now);
                if let Some(att_conn) = attacker.filter(|&c| c != victim) {
                    let att_ctx = self.firearm_owner_context(att_conn, now);
                    if let Some(inv) = &mut self.inventories
                        && let Some((serial, item_type)) = inv.current(att_conn)
                        && inv.firearms.is_firearm(item_type)
                    {
                        let effects = inv.firearms.on_target_damaged(
                            serial,
                            &att_ctx,
                            role,
                            health_dealt,
                            hume_dealt,
                            now,
                        );
                        inv.push_effects(att_conn, serial, item_type, effects);
                    }
                }
                self.health.insert(victim, stats);
                self.send_health(victim, players, server, now);
            }
            Outcome::Death => {
                self.on_scp953_victim_died(victim, attacker, players, world, server, now);
                if role == role::SCP_953 {
                    self.scp953_queue_gone(victim, players);
                }
                // `PlayerStats.DealDamage` raises `OnAnyPlayerDamaged` before `OnAnyPlayerDied`.
                self.queue_friendly_fire_damage(victim, &handler, attacker, handler.damage);
                self.health.insert(victim, stats);
                self.kill(victim, &handler, players, world, server, now);
            }
        }
        if let Some(fall_damage) = metal_fall {
            self.metal_fall_area(victim, fall_damage, players, world, server, now);
        }
        (outcome, handler.damage)
    }

    /// `HealthStat`, `AhpStat` and `HumeShieldStat` current values to the owner and spectators.
    pub(crate) fn send_health(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(target) = players.get(conn) else {
            return;
        };
        let Some(h) = self.health.get_mut(&conn) else {
            return;
        };
        h.ahp.sent = h.ahp.synced();
        let h = h.clone();
        let ushort = |v: f32| (v.ceil().clamp(0.0, 65535.0) as u16).to_le_bytes().to_vec();
        for (sync_id, value) in [(0u8, h.health), (1u8, h.ahp.value()), (4u8, h.hume_shield)] {
            let stat = StatValues {
                sync_id,
                mode: SyncMode::PrivateAndSpectators,
                current: ushort(value),
                max: Vec::new(),
            };
            self.send_current_stat(conn, target.net_id, &stat, server, now);
        }
    }

    /// `AhpStat.MaxValue` (`sync_id = 1`, `max = true`) when a custom AHP process raises the ceiling.
    #[allow(dead_code)]
    pub(crate) fn send_ahp_max(
        &self,
        conn: ConnectionId,
        max_value: f32,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(target) = players.get(conn) else {
            return;
        };
        let stat = StatValues {
            sync_id: 1,
            mode: SyncMode::PrivateAndSpectators,
            current: Vec::new(),
            max: (max_value.ceil().clamp(0.0, 65535.0) as u16)
                .to_le_bytes()
                .to_vec(),
        };
        self.send_stat(conn, target.net_id, &stat, true, server, now);
    }

    /// `Scp127HumeModule.ServerUpdateSessions` / `Scp1509Item` + `HumeShieldStat.Update` for human roles.
    fn update_human_hume_shields(
        &mut self,
        players: &Players,
        server: &mut MirrorServer,
        simulation_now: f64,
        now: f64,
        dt: f32,
    ) {
        let humans: Vec<ConnectionId> = self
            .roles
            .iter()
            .filter(|(_, r)| crate::roles::is_human(r.role) && r.is_alive())
            .map(|(&c, _)| c)
            .collect();
        for conn in humans {
            let equipped = self
                .inventories
                .as_ref()
                .and_then(|inv| inv.hume_provider(conn));
            if equipped.is_none() && !self.hume_shield.is_active(conn) {
                continue;
            }
            let (max_stat, cur_changed) = {
                let Some(stats) = self.health.get_mut(&conn) else {
                    continue;
                };
                let prev_ceil = stats.hume_shield.ceil().clamp(0.0, 65535.0) as u16;
                let max_stat = self
                    .hume_shield
                    .update(conn, stats, equipped, dt, simulation_now);
                let new_ceil = stats.hume_shield.ceil().clamp(0.0, 65535.0) as u16;
                let cur_changed = (prev_ceil != new_ceil).then(|| StatValues {
                    sync_id: crate::hume_shield::SYNC_ID_HUME_SHIELD,
                    mode: SyncMode::PrivateAndSpectators,
                    current: new_ceil.to_le_bytes().to_vec(),
                    max: Vec::new(),
                });
                (max_stat, cur_changed)
            };
            let Some(target) = players.get(conn) else {
                continue;
            };
            if let Some(stat) = max_stat {
                self.send_stat(conn, target.net_id, &stat, true, server, now);
            }
            if let Some(stat) = cur_changed {
                self.send_current_stat(conn, target.net_id, &stat, server, now);
            }
        }
    }

    pub(crate) fn scp_shield_max(&self, role: i8, health: &Health) -> Option<f32> {
        let shield = self.spawnpoints.shield(role).filter(|s| s.dynamic())?;
        if role == crate::roles::role::SCP_049_2 {
            // `ZombieShieldController.HsMax` is always `MaxShield`.
            return Some(crate::hume_shield::ZOMBIE_MAX_SHIELD);
        }
        let fraction = if health.max_health == 0.0 {
            0.0
        } else {
            health.health / health.max_health
        };
        shield
            .shield_over_health(fraction)
            .map(|max| max * (1.0 + self.scp_shield_overflow_bonus))
    }

    /// PercentageHumeShieldController uses a percentage of the current cap, after the damage
    /// cooldown and while unblocked. SCP-106 and zombies have separate ability gates.
    fn update_scp_hume_shields(
        &mut self,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
        dt: f32,
    ) {
        for (&conn, role) in &self.roles {
            let Some(shield) = self.spawnpoints.shield(role.role).filter(|s| s.dynamic()) else {
                continue;
            };
            let Some(max) = self
                .health
                .get(&conn)
                .and_then(|health| self.scp_shield_max(role.role, health))
            else {
                continue;
            };
            let Some(target) = players.get(conn) else {
                continue;
            };
            if self.shields.scp_shield_sent_max.insert(conn, max) != Some(max)
                && !self.pending_stats.contains(&conn)
            {
                let stat = StatValues {
                    sync_id: crate::hume_shield::SYNC_ID_HUME_SHIELD,
                    mode: SyncMode::PrivateAndSpectators,
                    current: Vec::new(),
                    max: max.to_le_bytes().to_vec(),
                };
                self.send_stat(conn, target.net_id, &stat, true, server, now);
            }
            // `ZombieShieldController.HsRegeneration`: only near an SCP-049 whose Doctor's Call
            // marker is shown (`MaxActivateDistanceSqr = 100`), at the flat RegenerationRate.
            if role.role == role::SCP_049_2 {
                let zombie_pos = role.position;
                let near_call = self.scp049.iter().any(|(&doctor, s)| {
                    s.call_marker_shown(now)
                        && self
                            .roles
                            .get(&doctor)
                            .is_some_and(|d| sqr_distance(d.position, zombie_pos) <= 100.0)
                });
                if !near_call
                    || now
                        <= self
                            .shields
                            .scp_shield_regen_at
                            .get(&conn)
                            .copied()
                            .unwrap_or(0.0)
                {
                    continue;
                }
                let Some(health) = self.health.get_mut(&conn) else {
                    continue;
                };
                let previous = health.hume_shield;
                if previous < max {
                    health.hume_shield = (previous + shield.regeneration_rate * dt).min(max);
                    self.send_hume_current(conn, previous, players, server, now);
                }
                continue;
            }
            // `Scp106HumeShieldController.HsRegeneration`: RegenerationRate * HsMax, only while
            // stalking and hidden (fully submerged).
            if role.role == role::SCP_106 {
                if !self.scp106_shield_regenerating(conn, now)
                    || now
                        <= self
                            .shields
                            .scp_shield_regen_at
                            .get(&conn)
                            .copied()
                            .unwrap_or(0.0)
                {
                    continue;
                }
                let Some(health) = self.health.get_mut(&conn) else {
                    continue;
                };
                let previous = health.hume_shield;
                if previous < max {
                    health.hume_shield = (previous + shield.regeneration_rate * max * dt).min(max);
                    self.send_hume_current(conn, previous, players, server, now);
                }
                continue;
            }
            if !shield.percentage()
                || (now <= self.shields.scp_shield_regen_at.get(&conn).copied().unwrap_or(0.0)
                    // AnomalousRegeneration.HumeRegenCooldownEnabled = false.
                    && !self.effects.active(
                        conn,
                        crate::effects::Effect::AnomalousRegeneration,
                        self.simulation_now,
                    ))
                || self.cold.get(&conn).is_some_and(|cold| cold.shield.blocked)
                || self.scp096_shield_blocked.contains(&conn)
            {
                continue;
            }
            // `Scp096TryNotToCryAbility`: the regeneration doubles while facing a wall.
            let regen_multiplier = if role.role == role::SCP_096
                && self
                    .scp096
                    .get(&conn)
                    .is_some_and(|s| s.is_trying_not_to_cry())
            {
                2.0
            } else {
                1.0
            };
            let Some(health) = self.health.get_mut(&conn) else {
                continue;
            };
            let previous = health.hume_shield;
            if previous < max {
                health.hume_shield = (previous
                    + max * shield.regeneration_rate * 0.01 * regen_multiplier * dt)
                    .min(max);
                self.send_hume_current(conn, previous, players, server, now);
            }
        }
    }

    fn send_hume_current(
        &self,
        conn: ConnectionId,
        previous: f32,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let (Some(target), Some(health)) = (players.get(conn), self.health.get(&conn)) else {
            return;
        };
        let value = health.hume_shield.ceil();
        if value != previous.ceil() {
            let stat = StatValues {
                sync_id: crate::hume_shield::SYNC_ID_HUME_SHIELD,
                mode: SyncMode::PrivateAndSpectators,
                current: (value.clamp(0.0, 65535.0) as u16).to_le_bytes().to_vec(),
                max: Vec::new(),
            };
            self.send_current_stat(conn, target.net_id, &stat, server, now);
        }
    }

    /// `DynamicHumeShieldController.OnHsValueChanged` sends the role's break sound to ready peers.
    #[allow(clippy::too_many_arguments)]
    fn send_scp_shield_break(
        &self,
        conn: ConnectionId,
        previous: f32,
        current: f32,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if previous <= 0.0 || current > 0.0 {
            return;
        }
        let (Some(role), Some(target)) = (self.roles.get(&conn), players.get(conn)) else {
            return;
        };
        if !is_scp(role.role)
            || !self
                .spawnpoints
                .shield(role.role)
                .is_some_and(|shield| shield.dynamic() && shield.shield_break_sound)
            || (role.role == crate::roles::role::SCP_049_2
                && previous == crate::hume_shield::ZOMBIE_MAX_SHIELD)
        {
            return;
        }
        const MESSAGE: &str =
            "PlayerRoles.PlayableScps.HumeShield.DynamicHumeShieldController+ShieldBreakMessage";
        let mut writer = NetworkWriter::new();
        writer.write_u32(target.net_id);
        let packet = pack(message_id(MESSAGE), writer.as_bytes());
        for &receiver in &self.order {
            if receiver != HOST_CONNECTION && server.is_ready(receiver) {
                server.send_packed(receiver, &packet, RELIABLE, now);
            }
        }
    }

    /// `HealthStat.MaxValue` (`MaxValueDirty`) for `set_max_health`.
    fn send_max_stat(
        &self,
        conn: ConnectionId,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(target) = players.get(conn) else {
            return;
        };
        let Some(h) = self.health.get(&conn) else {
            return;
        };
        let stat = StatValues {
            sync_id: 0,
            mode: SyncMode::PrivateAndSpectators,
            current: Vec::new(),
            max: (h.max_health.ceil().clamp(0.0, 65535.0) as u16)
                .to_le_bytes()
                .to_vec(),
        };
        self.send_stat(conn, target.net_id, &stat, true, server, now);
    }

    pub(crate) fn send_current_stat(
        &self,
        owner: ConnectionId,
        net_id: u32,
        stat: &StatValues,
        server: &mut MirrorServer,
        now: f64,
    ) {
        self.send_stat(owner, net_id, stat, false, server, now);
    }

    pub(crate) fn send_stat(
        &self,
        owner: ConnectionId,
        net_id: u32,
        stat: &StatValues,
        max: bool,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let mut w = NetworkWriter::new();
        write_stat(&mut w, net_id, stat, max);
        let packed = pack(self.network.stat_id, w.as_bytes());
        for &receiver in &self.order {
            let Some(receiver_role) = self.roles.get(&receiver) else {
                continue;
            };
            if receiver != HOST_CONNECTION
                && can_receive(stat.mode, receiver == owner, receiver_role)
            {
                server.send_packed(receiver, &packed, RELIABLE, now);
            }
        }
    }

    /// `SyncedStatBase.Update` after a role change: the stats of the new role, to the owner and
    /// whoever else may see them now.
    fn send_stats(
        &self,
        conn: ConnectionId,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(target) = players.get(conn) else {
            return;
        };
        for stat in self.stat_values_for(conn) {
            for &receiver in &self.order {
                let Some(receiver_role) = self.roles.get(&receiver) else {
                    continue;
                };
                if receiver == HOST_CONNECTION
                    || !can_receive(stat.mode, receiver == conn, receiver_role)
                {
                    continue;
                }
                for max in [false, true] {
                    let mut w = NetworkWriter::new();
                    write_stat(&mut w, target.net_id, &stat, max);
                    server.send_packed(
                        receiver,
                        &pack(self.network.stat_id, w.as_bytes()),
                        RELIABLE,
                        now,
                    );
                }
            }
        }
    }

    /// The values `ClassChanged` and the stat writes produce for a player at this instant. Shared
    /// by the role-change update and the full refresh sent to a new spectator.
    fn stat_values_for(&self, conn: ConnectionId) -> Vec<StatValues> {
        let Some(state) = self.roles.get(&conn).copied() else {
            return Vec::new();
        };
        // `ZombieRole.MaxHealth` is the synced value, not the prefab's (no overflow bonus).
        let health = if state.role == role::SCP_049_2 {
            self.zombie_health.get(&conn).map(|&(max, _)| Health {
                health: f32::from(max),
                max_health: f32::from(max),
                ..Default::default()
            })
        } else {
            self.spawn_health(&state)
        };
        let current_health = self.health.get(&conn);
        let hume_shield = current_health
            .and_then(|health| self.scp_shield_max(state.role, health))
            .or_else(|| {
                self.spawnpoints
                    .stats(state.role as i32)
                    .filter(|_| state.is_alive())
                    .and_then(|s| s.hume_shield)
            })
            .or_else(|| {
                state
                    .is_alive()
                    .then(|| self.hume_shield.synced_max(conn))
                    .flatten()
            })
            // `HumeShieldStat.ClassChanged` writes float.MinValue only for roles that are not
            // `IHumeShieldedRole`. A role with a hume shield controller must never send the
            // sentinel: a missing curve evaluates to 0, so report 0 rather than None.
            .or_else(|| {
                let shielded = self
                    .spawnpoints
                    .shield(state.role)
                    .is_some_and(|s| s.dynamic());
                crate::stats::hume_shield_max(shielded, None)
            });
        let mut stats = class_changed(
            health.map_or(0.0, |h| h.max_health),
            hume_shield,
            self.admin_flags(conn),
        );
        // `Scp939BreathController.SpawnObject` (server): the 939's stamina syncs
        // publicly, unlike the `ClassChanged` default for every other role.
        for stat in &mut stats {
            if stat.sync_id == 2 {
                stat.mode = stamina_mode_for_role(state.role);
            }
        }
        // `SyncedStatMessages.SendAllStats`: the snapshot carries each stat's
        // actual `CurValue`, so a late observer does not see a full stamina byte
        // for a drained player (for SCP-939 that byte is public, see above).
        if let Some(motor) = self.motors.get(&conn) {
            for stat in &mut stats {
                if stat.sync_id == 2 {
                    stat.current = vec![motor.stamina_synced()];
                }
            }
        }
        if let Some(current) = current_health {
            for stat in &mut stats {
                let current_value = match stat.sync_id {
                    0 => Some(current.health),
                    1 => Some(current.ahp.value()),
                    4 => Some(current.hume_shield),
                    _ => None,
                };
                if let Some(value) = current_value {
                    stat.current = (value.ceil().clamp(0.0, 65535.0) as u16)
                        .to_le_bytes()
                        .to_vec();
                }
                if stat.sync_id == 1
                    && let Some(ahp_max) = current.ahp.max_override
                {
                    stat.max = (ahp_max.ceil().clamp(0.0, 65535.0) as u16)
                        .to_le_bytes()
                        .to_vec();
                }
            }
        }
        stats
    }

    /// `SyncedStatMessages.OnRoleChanged`: a new remote spectator receives the current and max
    /// value of every non-private stat of every living player, independently of its target.
    fn send_all_stats_to_spectator(
        &self,
        observer: ConnectionId,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if observer == HOST_CONNECTION {
            return;
        }
        for &owner in &self.order {
            if owner == observer || !self.roles.get(&owner).is_some_and(|state| state.is_alive()) {
                continue;
            }
            let Some(target) = players.get(owner) else {
                continue;
            };
            for stat in self.stat_values_for(owner) {
                if stat.mode == SyncMode::Private {
                    continue;
                }
                for max in [false, true] {
                    let mut w = NetworkWriter::new();
                    write_stat(&mut w, target.net_id, &stat, max);
                    server.send_packed(
                        observer,
                        &pack(self.network.stat_id, w.as_bytes()),
                        RELIABLE,
                        now,
                    );
                }
            }
        }
    }

    /// `PlayerRolesNetUtils.HandleSpawnedPlayer`: every player's role for a new player.
    fn send_role_pack(
        &self,
        conn: ConnectionId,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(receiver) = players.get(conn) else {
            return;
        };
        for message in self.unit_names.messages() {
            server.send_packed(conn, &message, RELIABLE, now);
        }
        let list: Vec<(u32, PlayerRole)> = self
            .order
            .iter()
            .filter_map(|c| Some((players.get(*c)?.net_id, self.role_with_live_yaw(*c))))
            .collect();
        let mut w = NetworkWriter::new();
        let zombie_health: HashMap<u32, (u16, bool)> = self
            .order
            .iter()
            .filter_map(|c| Some((players.get(*c)?.net_id, *self.zombie_health.get(c)?)))
            .collect();
        write_role_pack(
            &mut w,
            &list,
            receiver.net_id,
            self.gameplay_data(conn),
            &self.waypoints,
            &zombie_health,
        );
        server.send_packed(
            conn,
            &pack(self.network.role_pack_id, w.as_bytes()),
            RELIABLE,
            now,
        );
    }
}

#[cfg(test)]
mod view_yaw_tests {
    use super::*;
    use crate::geometry::{yaw_of, yaw_rotation};
    use crate::roles::role;
    use crate::waypoints::RelativePosition;
    use std::sync::Arc;

    /// A client pressed against a wall can cross into a rotated waypoint while the server's
    /// sweep still holds the previous one. `FpcMouseLook` resolves the yaw in the frame of the
    /// *received* position, so the camera and the damage hitboxes must not follow the stale pose.
    #[test]
    fn synced_yaw_uses_the_received_waypoint_not_the_accepted_pose() {
        let mut waypoints = Waypoints::from_net_ids(Vec::new());
        waypoints.set_movable(
            7,
            [0.0, 0.0, 0.0],
            yaw_rotation(90.0),
            [0.0, 0.0, 0.0],
            [10.0, 10.0, 10.0],
        );
        let schema = Arc::new(
            serde_json::from_value(serde_json::json!({
                "messages": [], "behaviours": [], "writers": {}, "generated_writers": {}
            }))
            .unwrap(),
        );
        let roles = crate::spawnpoints::RoleSpawnpoints::new(
            &[],
            &Default::default(),
            &mut rand::thread_rng(),
        );
        let mut session = Session::new(Default::default(), schema, roles, waypoints, None, 20);
        let conn = 1;
        let state = crate::fpc::FpcState {
            position: RelativePosition::NONE,
            rot_h: crate::roles::sync_horizontal(90.0),
            ..Default::default()
        };
        session.fpc.insert(conn, state);
        let mut motor = movement::Motor::new(role::CLASS_D, &Default::default(), 0.0);
        motor.set_dummy_received(RelativePosition {
            waypoint: 7,
            x: 0,
            y: 0,
            z: 0,
            out_of_range: false,
        });
        session.motors.insert(conn, motor);

        let yaw = session.view_yaw(conn, 123.0);
        assert!(
            (yaw - 180.0).abs() < 0.01,
            "yaw {yaw} was resolved in the stale waypoint frame; expected ~180"
        );
        // Without a received packet there is no frame to override the accepted pose.
        session.motors.get_mut(&conn).unwrap().on_server_moved();
        let yaw = session.view_yaw(conn, 123.0);
        assert!(
            (yaw - 90.0).abs() < 0.01,
            "yaw {yaw} lost its waypoint frame"
        );

        // The helper used by the assertion is the same one the production path uses.
        assert!((yaw_of(yaw_rotation(yaw)) - 90.0).abs() < 0.01);
    }

    pub(super) fn test_session() -> Session {
        let waypoints = Waypoints::from_net_ids(Vec::new());
        let schema = Arc::new(
            serde_json::from_value(serde_json::json!({
                "messages": [], "behaviours": [], "writers": {}, "generated_writers": {}
            }))
            .unwrap(),
        );
        let roles = crate::spawnpoints::RoleSpawnpoints::new(
            &[],
            &Default::default(),
            &mut rand::thread_rng(),
        );
        Session::new(Default::default(), schema, roles, waypoints, None, 20)
    }

    #[test]
    fn movement_history_keeps_the_final_position_at_each_time() {
        let mut session = test_session();
        let conn = 1;
        session.record_position(conn, [0.0, 0.0, 0.0], 10.0);
        session.record_position(conn, [0.5, 0.0, 0.0], 10.25);
        session.record_position(conn, [1.0, 0.0, 0.0], 10.25);

        assert_eq!(session.velocity(conn), [4.0, 0.0, 0.0]);
        assert_eq!(session.history[&conn].len(), 2);
    }

    #[test]
    fn late_snapshot_carries_actual_stamina_and_resets_with_the_role() {
        // `SyncedStatMessages.SendAllStats` sends each stat's actual
        // `CurValue`: a late observer must see the drained 939's real byte,
        // publicly; after a role change the mode is the ordinary one again.
        let mut session = test_session();
        let conn = 1;
        session.roles.insert(
            conn,
            PlayerRole {
                role: role::SCP_939,
                ..Default::default()
            },
        );
        let mut motor = movement::Motor::new(role::SCP_939, &Default::default(), 0.0);
        motor.set_stamina(0.5);
        session.motors.insert(conn, motor);
        let stamina = session
            .stat_values_for(conn)
            .into_iter()
            .find(|stat| stat.sync_id == 2)
            .expect("stamina stat");
        assert_eq!(stamina.current, vec![128]);
        assert_eq!(stamina.mode, SyncMode::Public);

        session.roles.get_mut(&conn).unwrap().role = role::CLASS_D;
        let stamina = session
            .stat_values_for(conn)
            .into_iter()
            .find(|stat| stat.sync_id == 2)
            .expect("stamina stat");
        assert_eq!(stamina.mode, SyncMode::PrivateAndSpectators);
    }

    #[test]
    fn stationary_ragdoll_does_not_inherit_stale_movement_velocity() {
        let mut session = test_session();
        let conn = 1;
        session.record_position(conn, [0.0, 0.0, 0.0], 10.0);
        session.record_position(conn, [1.0, 0.0, 0.0], 10.25);
        session.last_update = Some(10.25);
        assert_eq!(session.ragdoll_velocity(conn), [4.0, 0.0, 0.0]);
        session.last_update = Some(10.26);
        assert_eq!(session.ragdoll_velocity(conn), [0.0; 3]);
    }

    #[test]
    fn scp3114_history_mapping_is_forgotten_on_disconnect() {
        let mut session = test_session();
        let conn = 1;
        session.scp3114_history.spawn(conn, "Leaver".into(), 1.0);
        session.scp3114_history.record_status(
            conn,
            Some("Victim".into()),
            Some(role::CLASS_D),
            2.0,
        );
        let before = session
            .scp3114_history
            .print(Some(0), 3.0, |_| String::new());
        assert!(before.contains("Victim"));

        session.on_disconnected(conn, None);
        session
            .scp3114_history
            .record_status(conn, Some("Late".into()), Some(role::CLASS_D), 4.0);
        let after = session
            .scp3114_history
            .print(Some(0), 5.0, |_| String::new());
        assert!(
            !after.contains("Late"),
            "the disconnected SCP-3114 no longer owns a live history entry"
        );
    }

    #[test]
    fn movement_history_omits_self_and_restarts_after_role_change() {
        let mut session = test_session();
        let mut entries = Vec::new();
        let receiver = 10;
        let target = 20;
        let state = FpcState {
            rot_h: 22,
            ..Default::default()
        };
        let targets = [(receiver, 1, FpcState::default()), (target, 2, state)];
        Session::prepare_position_packet(&mut session.sent, receiver, &targets, &mut entries);
        assert_eq!(
            entries,
            [(2, SyncData::delta(&FpcState::default(), &state))]
        );
        entries.clear();
        Session::prepare_position_packet(&mut session.sent, receiver, &targets, &mut entries);
        assert_eq!(entries, [(2, SyncData::delta(&state, &state))]);
        session.clear_sent_position(target);
        entries.clear();
        Session::prepare_position_packet(&mut session.sent, receiver, &targets, &mut entries);
        assert_eq!(entries[0].1.rotation, Some((22, 0)));
    }

    #[test]
    fn position_history_keeps_only_other_players() {
        let mut session = test_session();
        let receiver: sl_net::ConnectionId = 10;
        let targets: Vec<(sl_net::ConnectionId, i32, FpcState)> = (0..32)
            .map(|id| (id as sl_net::ConnectionId, id, FpcState::default()))
            .collect();
        let mut entries = Vec::new();
        Session::prepare_position_packet(&mut session.sent, receiver, &targets, &mut entries);
        let history = &session.sent[&receiver];
        assert_eq!(history.len(), targets.len() - 1);
        assert!(!history.contains_key(&receiver));
    }

    #[test]
    fn firearm_context_scratch_rebuild_drops_disconnected_players() {
        let mut session = test_session();
        let a: sl_net::ConnectionId = 1;
        let b: sl_net::ConnectionId = 2;
        session.order.extend([a, b]);
        session.roles.insert(
            a,
            PlayerRole {
                role: role::CLASS_D,
                ..Default::default()
            },
        );
        session.roles.insert(
            b,
            PlayerRole {
                role: role::SCIENTIST,
                ..Default::default()
            },
        );

        session.rebuild_firearm_context_scratch(1.0);
        assert_eq!(session.runtime.firearm_context_scratch.len(), 2);
        assert_eq!(
            session
                .runtime
                .firearm_context_scratch
                .get(&a)
                .unwrap()
                .role,
            role::CLASS_D
        );
        assert_eq!(
            session
                .runtime
                .firearm_context_scratch
                .get(&b)
                .unwrap()
                .role,
            role::SCIENTIST
        );

        session.order.retain(|&c| c != a);
        session.roles.remove(&a);
        session.rebuild_firearm_context_scratch(2.0);
        assert_eq!(session.runtime.firearm_context_scratch.len(), 1);
        assert!(!session.runtime.firearm_context_scratch.contains_key(&a));
        assert_eq!(
            session
                .runtime
                .firearm_context_scratch
                .get(&b)
                .unwrap()
                .role,
            role::SCIENTIST
        );
    }

    #[test]
    fn firearm_context_scratch_rebuild_refreshes_reused_connection_id() {
        let mut session = test_session();
        let conn: sl_net::ConnectionId = 7;
        session.order.push(conn);
        session.roles.insert(
            conn,
            PlayerRole {
                role: role::CLASS_D,
                ..Default::default()
            },
        );
        session.rebuild_firearm_context_scratch(1.0);
        assert_eq!(
            session
                .runtime
                .firearm_context_scratch
                .get(&conn)
                .unwrap()
                .role,
            role::CLASS_D
        );

        // Simulate connection id reuse with a different role before the next tick rebuild.
        session.roles.insert(
            conn,
            PlayerRole {
                role: role::FACILITY_GUARD,
                ..Default::default()
            },
        );
        session.rebuild_firearm_context_scratch(2.0);
        assert_eq!(
            session
                .runtime
                .firearm_context_scratch
                .get(&conn)
                .unwrap()
                .role,
            role::FACILITY_GUARD
        );
    }

    #[test]
    fn resource_views_mutate_the_same_authoritative_state() {
        let mut session = test_session();
        let conn: sl_net::ConnectionId = 3;
        let generation = session.resource_lifecycle().generation();
        {
            let views = session.resources_mut();
            views.player.roles.insert(
                conn,
                PlayerRole {
                    role: role::CLASS_D,
                    ..Default::default()
                },
            );
            views
                .player
                .identity
                .display_names
                .insert(conn, "changed".into());
            views.network.reserve_last_sent.insert(conn, (8, 12));
            views.runtime.scratch.set_send_rate(128);
            *views.runtime.simulation_now = 42.0;
        }
        assert_eq!(session.roles[&conn].role, role::CLASS_D);
        assert_eq!(session.player_meta.display_names[&conn], "changed");
        assert_eq!(session.reserve_last_sent[&conn], (8, 12));
        assert!((session.runtime.send_rate - 1.0 / 60.0).abs() < f64::EPSILON);
        assert_eq!(session.simulation_now, 42.0);
        assert_eq!(session.resource_lifecycle().generation(), generation);
    }

    #[test]
    fn disconnect_records_the_lifecycle_and_cleans_owned_resources() {
        let mut session = test_session();
        let conn: sl_net::ConnectionId = 4;
        let net_id = 77;
        session.set_player_identity(conn, Some("user-4".into()), "127.0.0.4".into());
        session
            .player_meta
            .display_names
            .insert(conn, "named".into());
        session.shields.scp_shield_regen_at.insert(conn, 9.0);
        session.on_disconnected(conn, Some(net_id));

        let lifecycle = session.resource_lifecycle();
        assert_eq!(
            lifecycle.count(crate::resources::LifecycleEvent::PlayerDisconnected),
            1
        );
        assert_eq!(lifecycle.active(), None);
        assert_eq!(
            session.friendly_fire_identity(None, net_id).unwrap().1,
            "127.0.0.4"
        );
        assert!(!session.player_meta.display_names.contains_key(&conn));
        assert!(!session.shields.scp_shield_regen_at.contains_key(&conn));
    }

    #[test]
    fn shutdown_marks_a_new_generation() {
        let mut session = test_session();
        let generation = session.resource_lifecycle().generation();
        assert!(session.note_shutdown());
        assert_eq!(
            session.resource_lifecycle().generation(),
            generation.saturating_add(1)
        );
        assert_eq!(
            session
                .resource_lifecycle()
                .count(crate::resources::LifecycleEvent::Shutdown),
            1
        );
    }

    #[test]
    fn lifecycle_hooks_are_recorded_without_debug_assertions() {
        let mut session = test_session();
        assert_eq!(
            session
                .resource_lifecycle()
                .count(crate::resources::LifecycleEvent::SessionCreated),
            1,
            "the constructor hook must be authoritative in release builds"
        );
        session.on_disconnected(9, Some(90));
        assert_eq!(
            session
                .resource_lifecycle()
                .count(crate::resources::LifecycleEvent::PlayerDisconnected),
            1
        );
        assert!(session.note_round_restart_requested());
        assert_eq!(
            session
                .resource_lifecycle()
                .count(crate::resources::LifecycleEvent::RoundRestartRequested),
            1
        );
        assert_eq!(
            session
                .resource_lifecycle()
                .count(crate::resources::LifecycleEvent::RoundRestarted),
            0,
            "a request is not a completed restart"
        );
    }

    #[test]
    fn fast_restart_keeps_epochs_but_changes_world_identity() {
        let mut previous = test_session();
        let conn: sl_net::ConnectionId = 5;
        previous.on_player_added(conn);
        let stale_epoch = previous.work_epoch(Some(conn), Some(101), 7);
        assert!(previous.note_round_restart_requested());
        let inherited_epoch = previous.work_epoch(Some(conn), Some(101), 7);

        let mut next = test_session();
        next.carry_resource_lifecycle(&previous);
        assert_eq!(
            next.resource_lifecycle().generation(),
            inherited_epoch.generation
        );
        assert_eq!(
            next.resource_lifecycle().plan_revision(),
            inherited_epoch.plan_revision
        );
        assert!(next.note_round_restarted());
        assert_ne!(next.world_id(), previous.world_id());
        assert_eq!(
            next.resource_lifecycle().generation(),
            inherited_epoch.generation + 1
        );

        let stale = crate::resources::PreparedWork::new(stale_epoch, 0, 1, 42);
        assert_eq!(next.accept_work(stale, inherited_epoch), None);
        let current = next.work_epoch(Some(conn), Some(101), 7);
        assert_eq!(
            next.accept_work(
                crate::resources::PreparedWork::new(current, 1, 1, 7),
                current
            ),
            Some(7)
        );
    }

    #[test]
    fn reconnect_changes_player_epoch_and_rejects_prepared_work() {
        let mut session = test_session();
        let conn: sl_net::ConnectionId = 6;
        session.on_player_added(conn);
        let epoch = session.work_epoch(Some(conn), None, 0);
        session.on_disconnected(conn, Some(606));
        session.on_player_added(conn);
        let after = session.work_epoch(Some(conn), None, 0);
        assert_ne!(epoch.player_epoch, after.player_epoch);
        let stale = crate::resources::PreparedWork::new(epoch, 0, 1, 1);
        assert_eq!(session.accept_work(stale, after), None);
    }

    #[test]
    fn role_change_discards_pending_signal_loss_for_the_old_role() {
        let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let schema_path = data.join("schema/schema.json");
        let identities_path = data.join("world/identities.json");
        if !schema_path.exists() || !identities_path.exists() {
            return;
        }
        let schema = Arc::new(sl_proto::Schema::load(&schema_path).unwrap());
        let templates = sl_proto::Templates::load(&schema, &identities_path).unwrap();
        let factory =
            crate::player::PlayerFactory::new(schema, &templates, Default::default(), 0).unwrap();
        let players = Players::new(factory, "signal loss fixture".into());
        let mut world = World::new();
        let mut server = MirrorServer::new(sl_net::ServerConfig::default());
        let mut session = test_session();
        session
            .scp079_pending_signal_loss
            .extend([(1, 10.0), (2, 10.0)]);

        session.scp079_on_role_changed(1, role::SCP_079, &players, &mut world, &mut server, 10.0);

        assert_eq!(session.scp079_pending_signal_loss, [(2, 10.0)]);
    }

    #[test]
    fn disconnect_clears_every_per_connection_pending_table() {
        let mut session = test_session();
        let conn: sl_net::ConnectionId = 7;
        session.motor_trace_last.insert(conn, (Some(1), 2));
        session.scp018_damaged.entry(900).or_default().insert(conn);
        session
            .pending_scp049_actions
            .push((conn, crate::scp049::Action::Hitmarker));
        session.scp079_pending_signal_loss.push((conn, 12.0));
        session.on_disconnected(conn, Some(707));
        assert!(!session.motor_trace_last.contains_key(&conn));
        assert!(session.scp018_damaged.is_empty());
        assert!(
            session
                .pending_scp049_actions
                .iter()
                .all(|(c, _)| *c != conn)
        );
        assert!(
            session
                .scp079_pending_signal_loss
                .iter()
                .all(|(c, _)| *c != conn)
        );
    }
}

#[cfg(test)]
mod pry_gate_tests {
    use super::*;

    use mirror_proto::component::{ComponentState, SyncVars};
    use sl_net::ServerConfig;
    use sl_proto::schema::Behaviour;
    use sl_proto::templates::{BehaviourTemplate, DoorData};

    fn behaviour(name: &str, base: Option<&str>) -> Behaviour {
        Behaviour {
            name: name.to_owned(),
            base: base.map(str::to_owned),
            is_abstract: false,
            overrides_on_serialize: false,
            overrides_serialize_sync_vars: false,
            sync_vars: Vec::new(),
            sync_objects: Vec::new(),
            remote_calls: Vec::new(),
        }
    }

    fn fixture() -> (Session, World, Doors, MirrorServer, (u32, usize)) {
        let schema = Arc::new(Schema {
            game_version: None,
            messages: Vec::new(),
            behaviours: vec![
                behaviour("Mirror.NetworkBehaviour", None),
                behaviour(
                    "Interactables.Interobjects.BasicDoor",
                    Some("Mirror.NetworkBehaviour"),
                ),
                behaviour(
                    "Interactables.Interobjects.PryableDoor",
                    Some("Interactables.Interobjects.BasicDoor"),
                ),
            ],
            writers: HashMap::new(),
            generated_writers: HashMap::new(),
            status_effects: HashMap::new(),
            central_master_key_pem: None,
            enums: Vec::new(),
        });
        let behaviour = BehaviourTemplate {
            script: "Interactables.Interobjects.PryableDoor".to_owned(),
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
                cooldown: 0.0,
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
                pry_anim_duration: 2.0,
            }),
            blast: None,
            elevator: None,
            airlock: None,
            decontamination: Vec::new(),
        };
        let template = ObjectTemplate {
            scene_id: 0,
            asset_id: 0,
            server_only: false,
            object: "TestDoor".to_owned(),
            local_scale: [1.0; 3],
            local_position: [0.0; 3],
            local_rotation: [0.0, 0.0, 0.0, 1.0],
            net_id_waypoint: false,
            colliders: Vec::new(),
            behaviours: vec![behaviour],
        };
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let id = world.spawn(
            &mut server,
            crate::objects::instantiate(&template),
            None,
            0.0,
        );
        let mut doors = Doors::new(schema.clone());
        doors.add(id, &template, [0.0; 3], [0.0, 0.0, 0.0, 1.0]);
        let roles = crate::spawnpoints::RoleSpawnpoints::new(
            &[],
            &Default::default(),
            &mut rand::thread_rng(),
        );
        let session = Session::new(
            Default::default(),
            schema,
            roles,
            Waypoints::from_net_ids(Vec::new()),
            None,
            20,
        );
        (session, world, doors, server, (id, 0))
    }

    /// The pry command validates against the snapshot refreshed by door physics sync, and the
    /// queued door op starts the door's pry cooldown on the next flush.
    #[test]
    fn pry_gate_snapshot_and_queued_door_op() {
        let (mut session, mut world, mut doors, mut server, key) = fixture();
        session.sync_door_physics(&world, &doors);
        let gate = session.pry_gates[&key];
        assert_eq!(gate.net_id, key.0);
        assert!(gate.can_pry);

        session
            .pending_door_ops
            .push(crate::doors::DoorOp::PryGate { door: key });
        assert_eq!(session.pending_door_ops.len(), 1);

        session.flush_door_ops_with(&mut world, &mut doors, Some(&mut server), None, 1.0);
        assert!(session.pending_door_ops.is_empty());
        assert!(!doors.pryable_gate_at(&world, key).unwrap().can_pry);
    }
}
