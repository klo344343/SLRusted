//! Descriptive gameplay system registry and side-effect-free planning helpers.
//!
//! This module intentionally owns no threads, queues, clocks or game state. It only records the
//! resources, dependencies and rates of the systems that currently live in `Session`, and
//! exposes small computation steps that can be moved to a shared worker pool later. The
//! authoritative application of every result stays in the existing single-threaded owner.

pub mod cooldown;
pub(crate) mod effect_plan;
pub mod stamina;

#[cfg(test)]
mod benchmark;

/// Simulation rate targets. A target rate never implies that the whole server runs at it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TargetRate(pub u16);

/// Slowest useful system: the lobby countdown and other second-based deadlines.
pub const HZ_1: TargetRate = TargetRate(1);
/// The 0.02 s step already used by grenades (`PHYSICS_STEP`).
pub const HZ_50: TargetRate = TargetRate(50);
/// The current gameplay frame and network replication rate.
pub const HZ_60: TargetRate = TargetRate(60);
/// Target for motor/stamina computation when a higher input rate is enabled.
pub const HZ_128: TargetRate = TargetRate(128);
/// Target for input intent collection, not a target for authoritative state mutation.
pub const HZ_255: TargetRate = TargetRate(255);

/// When a system is allowed to run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rate {
    /// Runs with `IdleMode::gameplay_due`; this is 60 Hz in a normal server.
    PerGameplayFrame,
    /// Driven by `Session::send_cooldown`; only network work belongs here.
    ReplicationTick,
    /// An explicit target for this subsystem after the scheduler is integrated; it is not the
    /// current call frequency of the system in `Session`.
    Fixed(TargetRate),
    /// Native lobby countdown: one second per step.
    EverySecond,
    /// The work happens only when an input, lifecycle or state queue is non-empty; the check for
    /// queued work itself still happens on each gameplay frame.
    Event,
}

/// What causes a system to run instead of being polled every frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventSource {
    None,
    ClientCommand,
    TimerDeadline,
    Lifecycle,
    StateChange,
    NetworkSend,
}

/// The lifetime that bounds a system's scratch/derived state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lifecycle {
    Server,
    Round,
    Player,
    NetworkObject,
    Item,
    Effect,
}

/// Where a system sits in the current or proposed schedule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Driven directly by `main.rs`, outside `Session::update_with_doors`.
    Outer,
    PendingSync,
    World,
    Effects,
    Hazards,
    Dynamics,
    Physics,
    Replication,
    Deferred,
    NetworkGated,
    Close,
    /// Not active: a proposed pipeline that still needs differential validation.
    Proposed,
}

/// A resource read or written by gameplay code. Integrators map these to the resources owned by
/// the Resource Architecture crate; this enum deliberately has no storage or locks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GameplayResource {
    Players,
    Roles,
    Health,
    StaminaState,
    Inventory,
    Effects,
    Cooldowns,
    Firearms,
    Grenades,
    Pickups,
    Facility,
    Doors,
    Elevators,
    Lockers,
    Generators,
    Decontamination,
    Warhead,
    Tesla,
    Round,
    Waves,
    RoundEnd,
    Cassie,
    Objectives,
    Voice,
    Sss,
    AdminToys,
    Physics,
    NetworkOutbox,
    /// `Session::last_update`, `send_cooldown` and `sent` deltas; not replicated itself.
    ReplicationState,
    Statistics,
    Spawnpoints,
    DamageIntents,
    AiState,
    Subroutines,
    /// Output buffers of a parallel *computation*; never authoritative state.
    EffectsPlan,
    CooldownPlan,
    StaminaPlan,
    /// Output of the current replication-gated ability pass.
    LegacyAiPlan,
    /// Output of the proposed standalone AI decision pass.
    AiPlan,
    DamagePlan,
    MovementPlan,
    RoundPlan,
    HazardPlan,
    InventoryPlan,
    GrenadePlan,
}

/// One gameplay unit of work as it exists today.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemSpec {
    pub id: SystemId,
    pub phase: Phase,
    pub reads: &'static [GameplayResource],
    pub writes: &'static [GameplayResource],
    /// Buffers written by the computation stage before ordered application.
    pub plan_writes: &'static [GameplayResource],
    pub rate: Rate,
    pub lifecycle: &'static [Lifecycle],
    pub event: EventSource,
    /// Only the computation stage may be parallel; application stays in owner order.
    pub parallel_plan: bool,
}

/// IDs of the systems known to the registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(clippy::enum_variant_names)]
pub enum SystemId {
    PendingJoinSync,
    PendingInventorySync,
    FacilityTimers,
    Intercom,
    Workstations,
    Disarming,
    Generators,
    Searches,
    AdminToys,
    Sss,
    PickupClaims,
    EffectsExpiry,
    EffectSideEffects,
    Decontamination,
    EffectTicks,
    Warhead,
    MedicineTimers,
    InventoryTimers,
    ItemMechanics,
    HumeShields,
    PocketDimension,
    PickupDynamics,
    Grenades,
    Firearms,
    StatsFlush,
    CollisionPrepass,
    Movement,
    HitboxPose,
    PerFrameSubroutines,
    PositionReplication,
    RadioPositionSync,
    DeferredActions,
    NetworkGatedAbilities,
    // Also gated by `send_cooldown`, but absent from the first registry revision.
    Scp0492,
    Scp096,
    Scp106,
    Scp939,
    Tantrums,
    Escapes,
    Scp079,
    Tesla,
    RoundTimer,
    RoundEnd,
    Waves,
    Deadman,
    Cassie,
    MapTransit,
    DoorAnimation,
    // Proposed only; see `PROPOSED_ORDER`.
    CooldownTimers,
    ScpAiDecision,
    DamageSettlement,
    EffectsApply,
}

const NO_RESOURCES: &[GameplayResource] = &[];

#[allow(clippy::too_many_arguments)]
const fn spec(
    id: SystemId,
    phase: Phase,
    reads: &'static [GameplayResource],
    writes: &'static [GameplayResource],
    plan_writes: &'static [GameplayResource],
    rate: Rate,
    lifecycle: &'static [Lifecycle],
    event: EventSource,
    parallel_plan: bool,
) -> SystemSpec {
    SystemSpec {
        id,
        phase,
        reads,
        writes,
        plan_writes,
        rate,
        lifecycle,
        event,
        parallel_plan,
    }
}

/// Metadata for every known system. It is data only: compiling it does not schedule anything.
pub const SYSTEMS: &[SystemSpec] = &[
    spec(
        SystemId::PendingJoinSync,
        Phase::PendingSync,
        &[GameplayResource::Players, GameplayResource::Roles],
        &[GameplayResource::NetworkOutbox],
        NO_RESOURCES,
        Rate::Event,
        &[Lifecycle::Player],
        EventSource::Lifecycle,
        false,
    ),
    spec(
        SystemId::PendingInventorySync,
        Phase::PendingSync,
        &[GameplayResource::Inventory, GameplayResource::Players],
        &[GameplayResource::NetworkOutbox],
        NO_RESOURCES,
        Rate::Event,
        &[Lifecycle::Player, Lifecycle::Item],
        EventSource::Lifecycle,
        false,
    ),
    spec(
        SystemId::FacilityTimers,
        Phase::World,
        &[GameplayResource::Facility],
        &[GameplayResource::Facility],
        NO_RESOURCES,
        Rate::PerGameplayFrame,
        &[Lifecycle::Server],
        EventSource::None,
        false,
    ),
    spec(
        SystemId::Intercom,
        Phase::World,
        &[GameplayResource::Voice, GameplayResource::Players],
        &[GameplayResource::Voice, GameplayResource::NetworkOutbox],
        NO_RESOURCES,
        Rate::PerGameplayFrame,
        &[Lifecycle::Server],
        EventSource::None,
        false,
    ),
    spec(
        SystemId::Workstations,
        Phase::World,
        &[GameplayResource::Players],
        &[GameplayResource::Players, GameplayResource::NetworkOutbox],
        NO_RESOURCES,
        Rate::PerGameplayFrame,
        &[Lifecycle::Player],
        EventSource::None,
        false,
    ),
    spec(
        SystemId::Disarming,
        Phase::World,
        &[GameplayResource::Players, GameplayResource::Roles],
        &[GameplayResource::Players, GameplayResource::NetworkOutbox],
        NO_RESOURCES,
        Rate::PerGameplayFrame,
        &[Lifecycle::Player],
        EventSource::StateChange,
        false,
    ),
    spec(
        SystemId::Generators,
        Phase::World,
        &[GameplayResource::Generators, GameplayResource::Players],
        &[
            GameplayResource::Generators,
            GameplayResource::NetworkOutbox,
        ],
        NO_RESOURCES,
        Rate::Fixed(HZ_60),
        &[Lifecycle::Round, Lifecycle::NetworkObject],
        EventSource::StateChange,
        false,
    ),
    spec(
        SystemId::Searches,
        Phase::World,
        &[
            GameplayResource::Roles,
            GameplayResource::Inventory,
            GameplayResource::Lockers,
        ],
        &[
            GameplayResource::Pickups,
            GameplayResource::Objectives,
            GameplayResource::Inventory,
            GameplayResource::Lockers,
            GameplayResource::NetworkOutbox,
        ],
        NO_RESOURCES,
        Rate::PerGameplayFrame,
        &[Lifecycle::Player, Lifecycle::Item],
        EventSource::StateChange,
        false,
    ),
    spec(
        SystemId::AdminToys,
        Phase::World,
        &[GameplayResource::Roles, GameplayResource::AdminToys],
        &[GameplayResource::AdminToys, GameplayResource::NetworkOutbox],
        NO_RESOURCES,
        Rate::PerGameplayFrame,
        &[Lifecycle::NetworkObject],
        EventSource::StateChange,
        false,
    ),
    spec(
        SystemId::Sss,
        Phase::World,
        &[
            GameplayResource::Players,
            GameplayResource::Health,
            GameplayResource::Sss,
        ],
        &[
            GameplayResource::Sss,
            GameplayResource::Health,
            GameplayResource::NetworkOutbox,
        ],
        NO_RESOURCES,
        Rate::PerGameplayFrame,
        &[Lifecycle::NetworkObject],
        EventSource::None,
        false,
    ),
    spec(
        SystemId::PickupClaims,
        Phase::World,
        &[GameplayResource::Pickups],
        &[GameplayResource::Objectives, GameplayResource::Lockers],
        NO_RESOURCES,
        Rate::Event,
        &[Lifecycle::Item, Lifecycle::Round],
        EventSource::StateChange,
        false,
    ),
    spec(
        SystemId::EffectsExpiry,
        Phase::Effects,
        &[GameplayResource::Effects],
        &[GameplayResource::Effects, GameplayResource::NetworkOutbox],
        &[GameplayResource::EffectsPlan],
        Rate::Fixed(HZ_60),
        &[Lifecycle::Effect, Lifecycle::Player],
        EventSource::TimerDeadline,
        // The scan is pure; removal and SyncVar writes are still applied inline by `Effects`.
        false,
    ),
    spec(
        SystemId::EffectSideEffects,
        Phase::Effects,
        &[GameplayResource::Effects],
        &[GameplayResource::StaminaState, GameplayResource::Inventory],
        NO_RESOURCES,
        Rate::Event,
        &[Lifecycle::Effect, Lifecycle::Player],
        EventSource::StateChange,
        false,
    ),
    spec(
        SystemId::Decontamination,
        Phase::Hazards,
        &[GameplayResource::Decontamination, GameplayResource::Players],
        &[
            GameplayResource::Decontamination,
            GameplayResource::Health,
            GameplayResource::NetworkOutbox,
        ],
        NO_RESOURCES,
        Rate::Fixed(HZ_60),
        &[Lifecycle::Round],
        EventSource::TimerDeadline,
        false,
    ),
    spec(
        SystemId::EffectTicks,
        Phase::Hazards,
        &[
            GameplayResource::Effects,
            GameplayResource::Health,
            GameplayResource::Inventory,
            GameplayResource::Players,
        ],
        &[
            GameplayResource::Health,
            GameplayResource::Effects,
            GameplayResource::Roles,
            GameplayResource::Inventory,
            GameplayResource::NetworkOutbox,
        ],
        NO_RESOURCES,
        Rate::Fixed(HZ_60),
        &[Lifecycle::Effect],
        EventSource::TimerDeadline,
        false,
    ),
    spec(
        SystemId::Warhead,
        Phase::Hazards,
        &[GameplayResource::Warhead, GameplayResource::Players],
        &[
            GameplayResource::Warhead,
            GameplayResource::Health,
            GameplayResource::NetworkOutbox,
        ],
        NO_RESOURCES,
        Rate::Fixed(HZ_60),
        &[Lifecycle::Round],
        EventSource::TimerDeadline,
        false,
    ),
    spec(
        SystemId::MedicineTimers,
        Phase::Hazards,
        &[
            GameplayResource::Inventory,
            GameplayResource::Effects,
            GameplayResource::Players,
        ],
        &[
            GameplayResource::Health,
            GameplayResource::Effects,
            GameplayResource::Inventory,
            GameplayResource::NetworkOutbox,
        ],
        NO_RESOURCES,
        Rate::Fixed(HZ_60),
        &[Lifecycle::Item, Lifecycle::Player],
        EventSource::TimerDeadline,
        false,
    ),
    spec(
        SystemId::InventoryTimers,
        Phase::Hazards,
        &[
            GameplayResource::Inventory,
            GameplayResource::Voice,
            GameplayResource::Roles,
            GameplayResource::Effects,
            GameplayResource::Facility,
        ],
        &[GameplayResource::Inventory, GameplayResource::NetworkOutbox],
        NO_RESOURCES,
        Rate::Fixed(HZ_60),
        &[Lifecycle::Item, Lifecycle::Player],
        EventSource::TimerDeadline,
        // The real update mutates inventory and sends sync messages inline.
        false,
    ),
    spec(
        SystemId::ItemMechanics,
        Phase::Hazards,
        &[
            GameplayResource::Inventory,
            GameplayResource::Roles,
            GameplayResource::Effects,
            GameplayResource::Physics,
        ],
        &[
            GameplayResource::Inventory,
            GameplayResource::Health,
            GameplayResource::Effects,
            GameplayResource::NetworkOutbox,
            GameplayResource::Physics,
        ],
        NO_RESOURCES,
        Rate::Fixed(HZ_60),
        &[Lifecycle::Item],
        EventSource::TimerDeadline,
        false,
    ),
    spec(
        SystemId::HumeShields,
        Phase::Hazards,
        &[
            GameplayResource::Roles,
            GameplayResource::Health,
            GameplayResource::Effects,
        ],
        &[GameplayResource::Health, GameplayResource::NetworkOutbox],
        NO_RESOURCES,
        Rate::Fixed(HZ_60),
        &[Lifecycle::Player],
        EventSource::TimerDeadline,
        false,
    ),
    spec(
        SystemId::PocketDimension,
        Phase::Hazards,
        &[GameplayResource::Roles, GameplayResource::Facility],
        &[
            GameplayResource::Health,
            GameplayResource::Roles,
            GameplayResource::Inventory,
            GameplayResource::Effects,
            GameplayResource::NetworkOutbox,
        ],
        NO_RESOURCES,
        Rate::Fixed(HZ_60),
        &[Lifecycle::Player, Lifecycle::NetworkObject],
        EventSource::StateChange,
        false,
    ),
    spec(
        SystemId::PickupDynamics,
        Phase::Dynamics,
        &[GameplayResource::Pickups, GameplayResource::Physics],
        &[GameplayResource::Pickups, GameplayResource::Physics],
        NO_RESOURCES,
        Rate::Fixed(HZ_50),
        &[Lifecycle::Item],
        EventSource::None,
        false,
    ),
    spec(
        SystemId::Grenades,
        Phase::Dynamics,
        &[GameplayResource::Grenades, GameplayResource::Physics],
        &[
            GameplayResource::Grenades,
            GameplayResource::Health,
            GameplayResource::Effects,
            GameplayResource::Inventory,
            GameplayResource::Physics,
            GameplayResource::NetworkOutbox,
        ],
        NO_RESOURCES,
        Rate::Fixed(HZ_50),
        &[Lifecycle::Item],
        EventSource::TimerDeadline,
        // Detonation calls the damage pipeline and mutates world/physics inline.
        false,
    ),
    spec(
        SystemId::Firearms,
        Phase::Dynamics,
        &[
            GameplayResource::Firearms,
            GameplayResource::Inventory,
            GameplayResource::Roles,
            GameplayResource::Players,
            GameplayResource::Effects,
            GameplayResource::Physics,
        ],
        &[
            GameplayResource::Firearms,
            GameplayResource::DamageIntents,
            GameplayResource::Health,
            GameplayResource::Roles,
            GameplayResource::Inventory,
            GameplayResource::NetworkOutbox,
            GameplayResource::Statistics,
        ],
        NO_RESOURCES,
        // `process_firearms` drains the outbox every gameplay frame; the client command is only
        // the source of the shot.
        Rate::PerGameplayFrame,
        &[Lifecycle::Item, Lifecycle::Player],
        EventSource::ClientCommand,
        false,
    ),
    spec(
        SystemId::StatsFlush,
        Phase::Dynamics,
        &[
            GameplayResource::Players,
            GameplayResource::Roles,
            GameplayResource::Health,
            GameplayResource::Statistics,
        ],
        &[GameplayResource::NetworkOutbox],
        NO_RESOURCES,
        Rate::Event,
        &[Lifecycle::Player],
        EventSource::Lifecycle,
        false,
    ),
    spec(
        SystemId::CollisionPrepass,
        Phase::Physics,
        &[
            GameplayResource::Doors,
            GameplayResource::Lockers,
            GameplayResource::Facility,
        ],
        &[
            GameplayResource::Physics,
            GameplayResource::Doors,
            GameplayResource::Lockers,
        ],
        NO_RESOURCES,
        Rate::PerGameplayFrame,
        &[Lifecycle::NetworkObject],
        EventSource::StateChange,
        false,
    ),
    spec(
        SystemId::Movement,
        Phase::Physics,
        &[
            GameplayResource::Roles,
            GameplayResource::StaminaState,
            GameplayResource::Effects,
            GameplayResource::Inventory,
            GameplayResource::Health,
            GameplayResource::Physics,
        ],
        &[
            GameplayResource::Roles,
            GameplayResource::StaminaState,
            GameplayResource::Inventory,
            GameplayResource::Health,
            GameplayResource::NetworkOutbox,
        ],
        NO_RESOURCES,
        Rate::Fixed(HZ_128),
        &[Lifecycle::Player, Lifecycle::Round],
        EventSource::ClientCommand,
        // The motor updates positions, sends gravity/override packets and may apply fall damage.
        false,
    ),
    spec(
        SystemId::HitboxPose,
        Phase::Physics,
        &[GameplayResource::Roles],
        &[GameplayResource::Roles],
        NO_RESOURCES,
        Rate::PerGameplayFrame,
        &[Lifecycle::Player],
        EventSource::StateChange,
        false,
    ),
    spec(
        SystemId::PerFrameSubroutines,
        Phase::Physics,
        &[
            GameplayResource::Subroutines,
            GameplayResource::Roles,
            GameplayResource::Pickups,
        ],
        &[
            GameplayResource::Subroutines,
            GameplayResource::Health,
            GameplayResource::Pickups,
            GameplayResource::Roles,
            GameplayResource::NetworkOutbox,
        ],
        NO_RESOURCES,
        Rate::PerGameplayFrame,
        &[Lifecycle::Player, Lifecycle::Round],
        EventSource::None,
        false,
    ),
    spec(
        SystemId::PositionReplication,
        Phase::Replication,
        &[
            GameplayResource::Roles,
            GameplayResource::Players,
            GameplayResource::ReplicationState,
        ],
        &[
            GameplayResource::NetworkOutbox,
            GameplayResource::ReplicationState,
        ],
        NO_RESOURCES,
        Rate::ReplicationTick,
        &[Lifecycle::Player],
        EventSource::NetworkSend,
        false,
    ),
    spec(
        SystemId::RadioPositionSync,
        Phase::Replication,
        &[GameplayResource::Voice, GameplayResource::Roles],
        &[GameplayResource::NetworkOutbox],
        NO_RESOURCES,
        Rate::ReplicationTick,
        &[Lifecycle::Player],
        EventSource::NetworkSend,
        false,
    ),
    spec(
        SystemId::DeferredActions,
        Phase::Deferred,
        &[
            GameplayResource::Inventory,
            GameplayResource::Roles,
            GameplayResource::Health,
            GameplayResource::Effects,
        ],
        &[
            GameplayResource::Inventory,
            GameplayResource::Health,
            GameplayResource::Roles,
            GameplayResource::Effects,
            GameplayResource::Pickups,
            GameplayResource::NetworkOutbox,
            GameplayResource::Statistics,
        ],
        NO_RESOURCES,
        Rate::Event,
        &[Lifecycle::Player, Lifecycle::Item],
        EventSource::ClientCommand,
        false,
    ),
    spec(
        SystemId::NetworkGatedAbilities,
        Phase::NetworkGated,
        &[
            GameplayResource::Players,
            GameplayResource::Roles,
            GameplayResource::Effects,
            GameplayResource::Inventory,
            GameplayResource::AiState,
            GameplayResource::Physics,
        ],
        &[
            GameplayResource::AiState,
            GameplayResource::Health,
            GameplayResource::Roles,
            GameplayResource::Inventory,
            GameplayResource::Effects,
            GameplayResource::NetworkOutbox,
            GameplayResource::Statistics,
        ],
        NO_RESOURCES,
        // The current call site is inside `if tick`: the rate is the server send rate, not 60 Hz.
        Rate::ReplicationTick,
        &[Lifecycle::Player, Lifecycle::Round],
        EventSource::ClientCommand,
        false,
    ),
    spec(
        SystemId::Scp0492,
        Phase::NetworkGated,
        &[
            GameplayResource::Players,
            GameplayResource::Roles,
            GameplayResource::AiState,
            GameplayResource::Facility,
        ],
        &[
            GameplayResource::AiState,
            GameplayResource::Health,
            GameplayResource::Roles,
            GameplayResource::NetworkOutbox,
        ],
        NO_RESOURCES,
        Rate::ReplicationTick,
        &[Lifecycle::Player, Lifecycle::Round],
        EventSource::NetworkSend,
        false,
    ),
    spec(
        SystemId::Scp096,
        Phase::NetworkGated,
        &[
            GameplayResource::Players,
            GameplayResource::Roles,
            GameplayResource::AiState,
            GameplayResource::Physics,
        ],
        &[
            GameplayResource::AiState,
            GameplayResource::Health,
            GameplayResource::Roles,
            GameplayResource::Effects,
            GameplayResource::NetworkOutbox,
        ],
        NO_RESOURCES,
        Rate::ReplicationTick,
        &[Lifecycle::Player, Lifecycle::Round],
        EventSource::NetworkSend,
        false,
    ),
    spec(
        SystemId::Scp106,
        Phase::NetworkGated,
        &[
            GameplayResource::Players,
            GameplayResource::Roles,
            GameplayResource::AiState,
            GameplayResource::Doors,
            GameplayResource::Facility,
        ],
        &[
            GameplayResource::AiState,
            GameplayResource::Health,
            GameplayResource::Roles,
            GameplayResource::Effects,
            GameplayResource::NetworkOutbox,
        ],
        NO_RESOURCES,
        Rate::ReplicationTick,
        &[Lifecycle::Player, Lifecycle::Round],
        EventSource::NetworkSend,
        false,
    ),
    spec(
        SystemId::Scp939,
        Phase::NetworkGated,
        &[
            GameplayResource::Players,
            GameplayResource::Roles,
            GameplayResource::AiState,
            GameplayResource::Effects,
            GameplayResource::Physics,
        ],
        &[
            GameplayResource::AiState,
            GameplayResource::Health,
            GameplayResource::Roles,
            GameplayResource::Effects,
            GameplayResource::NetworkOutbox,
        ],
        NO_RESOURCES,
        Rate::ReplicationTick,
        &[Lifecycle::Player, Lifecycle::Round],
        EventSource::NetworkSend,
        false,
    ),
    spec(
        SystemId::Tantrums,
        Phase::NetworkGated,
        &[
            GameplayResource::Players,
            GameplayResource::Roles,
            GameplayResource::AiState,
            GameplayResource::Facility,
        ],
        &[
            GameplayResource::AiState,
            GameplayResource::Health,
            GameplayResource::Effects,
            GameplayResource::NetworkOutbox,
        ],
        NO_RESOURCES,
        Rate::ReplicationTick,
        &[Lifecycle::Player, Lifecycle::Round],
        EventSource::NetworkSend,
        false,
    ),
    spec(
        SystemId::Escapes,
        Phase::NetworkGated,
        &[GameplayResource::Roles, GameplayResource::Inventory],
        &[
            GameplayResource::Roles,
            GameplayResource::Inventory,
            GameplayResource::RoundEnd,
            GameplayResource::Waves,
            GameplayResource::Objectives,
            GameplayResource::NetworkOutbox,
        ],
        NO_RESOURCES,
        Rate::ReplicationTick,
        &[Lifecycle::Player, Lifecycle::Round],
        EventSource::StateChange,
        false,
    ),
    spec(
        SystemId::Scp079,
        Phase::Close,
        &[GameplayResource::Roles, GameplayResource::Facility],
        &[GameplayResource::Roles, GameplayResource::NetworkOutbox],
        NO_RESOURCES,
        Rate::Fixed(HZ_60),
        &[Lifecycle::Player],
        EventSource::ClientCommand,
        false,
    ),
    spec(
        SystemId::Tesla,
        Phase::Close,
        &[GameplayResource::Tesla, GameplayResource::Roles],
        &[GameplayResource::Health, GameplayResource::Tesla],
        NO_RESOURCES,
        Rate::Fixed(HZ_60),
        &[Lifecycle::Round, Lifecycle::NetworkObject],
        EventSource::TimerDeadline,
        false,
    ),
    spec(
        SystemId::RoundTimer,
        Phase::Close,
        &[GameplayResource::Players, GameplayResource::Round],
        &[GameplayResource::Round, GameplayResource::NetworkOutbox],
        NO_RESOURCES,
        Rate::EverySecond,
        &[Lifecycle::Round],
        EventSource::TimerDeadline,
        // `Round::update` mutates its state and emits events inline.
        false,
    ),
    spec(
        SystemId::RoundEnd,
        Phase::Close,
        &[GameplayResource::Roles, GameplayResource::RoundEnd],
        &[GameplayResource::RoundEnd, GameplayResource::NetworkOutbox],
        NO_RESOURCES,
        Rate::PerGameplayFrame,
        &[Lifecycle::Round],
        EventSource::StateChange,
        false,
    ),
    spec(
        SystemId::Waves,
        Phase::Close,
        &[GameplayResource::Round, GameplayResource::Players],
        &[GameplayResource::Waves, GameplayResource::Roles],
        NO_RESOURCES,
        Rate::Event,
        &[Lifecycle::Round],
        EventSource::TimerDeadline,
        false,
    ),
    spec(
        SystemId::Deadman,
        Phase::Close,
        &[GameplayResource::Roles, GameplayResource::Inventory],
        &[GameplayResource::Roles, GameplayResource::NetworkOutbox],
        NO_RESOURCES,
        Rate::Fixed(HZ_60),
        &[Lifecycle::Player, Lifecycle::Round],
        EventSource::TimerDeadline,
        false,
    ),
    spec(
        SystemId::Cassie,
        Phase::Close,
        &[GameplayResource::Cassie, GameplayResource::Players],
        &[GameplayResource::Cassie, GameplayResource::NetworkOutbox],
        NO_RESOURCES,
        Rate::PerGameplayFrame,
        &[Lifecycle::Server],
        EventSource::StateChange,
        false,
    ),
    spec(
        SystemId::MapTransit,
        Phase::Outer,
        &[
            GameplayResource::Facility,
            GameplayResource::Elevators,
            GameplayResource::Decontamination,
            GameplayResource::Warhead,
            GameplayResource::Doors,
            GameplayResource::Players,
            GameplayResource::Roles,
            GameplayResource::Pickups,
        ],
        &[
            GameplayResource::Elevators,
            GameplayResource::Lockers,
            GameplayResource::Doors,
            GameplayResource::Players,
            GameplayResource::Roles,
            GameplayResource::Pickups,
            GameplayResource::Physics,
            GameplayResource::NetworkOutbox,
        ],
        NO_RESOURCES,
        Rate::PerGameplayFrame,
        &[Lifecycle::Round],
        EventSource::StateChange,
        false,
    ),
    spec(
        SystemId::DoorAnimation,
        Phase::Outer,
        &[GameplayResource::Doors, GameplayResource::Facility],
        &[
            GameplayResource::Doors,
            GameplayResource::Physics,
            GameplayResource::NetworkOutbox,
        ],
        NO_RESOURCES,
        Rate::PerGameplayFrame,
        &[Lifecycle::NetworkObject],
        EventSource::StateChange,
        false,
    ),
    // Proposed only. These are integration points, not active systems.
    spec(
        SystemId::CooldownTimers,
        Phase::Proposed,
        &[GameplayResource::Cooldowns],
        &[GameplayResource::Cooldowns],
        &[GameplayResource::CooldownPlan],
        Rate::Event,
        &[Lifecycle::Item, Lifecycle::Player],
        EventSource::TimerDeadline,
        true,
    ),
    spec(
        SystemId::ScpAiDecision,
        Phase::Proposed,
        &[GameplayResource::AiState, GameplayResource::Roles],
        &[GameplayResource::AiState],
        &[GameplayResource::AiPlan],
        Rate::Fixed(HZ_60),
        &[Lifecycle::Player],
        EventSource::StateChange,
        true,
    ),
    spec(
        SystemId::DamageSettlement,
        Phase::Proposed,
        &[GameplayResource::DamageIntents, GameplayResource::Health],
        &[GameplayResource::Health],
        &[GameplayResource::DamagePlan],
        Rate::PerGameplayFrame,
        &[Lifecycle::Player],
        EventSource::StateChange,
        false,
    ),
    spec(
        SystemId::EffectsApply,
        Phase::Proposed,
        &[GameplayResource::EffectsPlan],
        &[GameplayResource::Effects, GameplayResource::NetworkOutbox],
        NO_RESOURCES,
        Rate::PerGameplayFrame,
        &[Lifecycle::Effect],
        EventSource::StateChange,
        false,
    ),
];

/// The exact order of the systems in `Session::update_with_doors` at this base commit. Outer
/// systems (`main.rs`) and the proposed pipeline are deliberately not part of this list.
pub const LEGACY_ORDER: &[SystemId] = &[
    SystemId::PendingJoinSync,
    SystemId::PendingInventorySync,
    SystemId::FacilityTimers,
    SystemId::Intercom,
    SystemId::Workstations,
    SystemId::Disarming,
    SystemId::Generators,
    SystemId::Searches,
    SystemId::AdminToys,
    SystemId::Sss,
    SystemId::PickupClaims,
    SystemId::EffectsExpiry,
    SystemId::EffectSideEffects,
    SystemId::Decontamination,
    SystemId::EffectTicks,
    SystemId::Warhead,
    SystemId::MedicineTimers,
    SystemId::InventoryTimers,
    SystemId::ItemMechanics,
    SystemId::HumeShields,
    SystemId::PocketDimension,
    SystemId::PickupDynamics,
    SystemId::Grenades,
    SystemId::Firearms,
    SystemId::StatsFlush,
    SystemId::CollisionPrepass,
    SystemId::Movement,
    SystemId::HitboxPose,
    SystemId::PerFrameSubroutines,
    SystemId::PositionReplication,
    SystemId::DeferredActions,
    SystemId::RadioPositionSync,
    SystemId::NetworkGatedAbilities,
    SystemId::Scp0492,
    SystemId::Scp096,
    SystemId::Scp106,
    SystemId::Scp939,
    SystemId::Tantrums,
    SystemId::Escapes,
    SystemId::Scp079,
    SystemId::Tesla,
    SystemId::RoundTimer,
    SystemId::RoundEnd,
    SystemId::Waves,
    SystemId::Deadman,
    SystemId::Cassie,
];

/// Gameplay work currently hidden behind `Session::distribute_positions`'s network cooldown.
/// `PositionReplication` and `RadioPositionSync` legitimately belong there and are excluded;
/// the seven systems below do not change replication state and are listed for the integrator.
pub const NETWORK_TICK_GATED_GAMEPLAY: &[SystemId] = &[
    SystemId::NetworkGatedAbilities,
    SystemId::Scp0492,
    SystemId::Scp096,
    SystemId::Scp106,
    SystemId::Scp939,
    SystemId::Tantrums,
    SystemId::Escapes,
];

/// A proposed order for the combat pipeline. It is not wired into `Session`: the move from
/// pre-movement shots to post-movement hit validation changes observable behaviour and needs
/// differential tests before integration.
pub const PROPOSED_ORDER: &[SystemId] = &[
    SystemId::EffectsExpiry,
    SystemId::CooldownTimers,
    SystemId::ScpAiDecision,
    SystemId::CollisionPrepass,
    SystemId::Movement,
    SystemId::Firearms,
    SystemId::EffectTicks,
    SystemId::DamageSettlement,
    SystemId::EffectsApply,
];

/// Look up the metadata of a system.
pub fn by_id(id: SystemId) -> Option<&'static SystemSpec> {
    SYSTEMS.iter().find(|system| system.id == id)
}

/// Whether gameplay (not replication) is currently gated by the network send tick.
pub fn erroneously_network_gated(id: SystemId) -> bool {
    NETWORK_TICK_GATED_GAMEPLAY.contains(&id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_legacy_system_has_exactly_one_spec() {
        for id in LEGACY_ORDER {
            assert_eq!(
                SYSTEMS.iter().filter(|system| system.id == *id).count(),
                1,
                "missing or duplicated spec for {id:?}"
            );
        }
    }

    #[test]
    fn every_active_session_system_is_in_legacy_order() {
        for system in SYSTEMS {
            if system.phase == Phase::Outer || system.phase == Phase::Proposed {
                continue;
            }
            assert!(
                LEGACY_ORDER.contains(&system.id),
                "{:?} is active but absent from LEGACY_ORDER",
                system.id
            );
        }
    }

    #[test]
    fn parallel_plan_outputs_do_not_overlap() {
        let parallel: Vec<_> = SYSTEMS
            .iter()
            .filter(|system| system.parallel_plan)
            .collect();
        assert!(parallel.len() > 1);
        for (index, left) in parallel.iter().enumerate() {
            assert!(
                !left.plan_writes.is_empty(),
                "{:?} plans in parallel without a private output",
                left.id
            );
            for right in &parallel[index + 1..] {
                assert!(
                    left.plan_writes
                        .iter()
                        .all(|resource| !right.plan_writes.contains(resource)),
                    "{:?} and {:?} share a plan output",
                    left.id,
                    right.id
                );
            }
        }
    }

    #[test]
    fn active_systems_do_not_claim_parallel_execution() {
        // Only computation buffers may be planned away from the owner. Every active spec still
        // mutates authoritative state inline, so none of them is an independent unit of work.
        for system in SYSTEMS {
            if system.phase == Phase::Proposed {
                continue;
            }
            assert!(
                !system.parallel_plan,
                "{:?} claims a parallel plan but mutates state inline",
                system.id
            );
        }
        assert!(
            by_id(SystemId::EffectsExpiry).is_some_and(|system| {
                system.plan_writes.contains(&GameplayResource::EffectsPlan)
            })
        );
    }

    #[test]
    fn network_gating_marks_only_gameplay_systems() {
        for id in NETWORK_TICK_GATED_GAMEPLAY {
            assert!(erroneously_network_gated(*id));
            let system = by_id(*id).expect("gated system has a spec");
            assert_eq!(system.rate, Rate::ReplicationTick);
        }
        assert_eq!(NETWORK_TICK_GATED_GAMEPLAY.len(), 7);
        assert!(!erroneously_network_gated(SystemId::PositionReplication));
        assert!(!erroneously_network_gated(SystemId::RadioPositionSync));
        assert!(by_id(SystemId::PositionReplication).is_some_and(|system| {
            system.rate == Rate::ReplicationTick && system.event == EventSource::NetworkSend
        }));
        assert!(
            by_id(SystemId::PositionReplication).is_some_and(|system| {
                system.writes.contains(&GameplayResource::ReplicationState)
            })
        );
    }

    #[test]
    fn proposed_order_is_registered() {
        for id in PROPOSED_ORDER {
            assert!(
                by_id(*id).is_some(),
                "proposed system {id:?} is not registered"
            );
        }
        let effects = by_id(SystemId::EffectsExpiry).unwrap();
        let movement = by_id(SystemId::Movement).unwrap();
        let damage = by_id(SystemId::DamageSettlement).unwrap();
        assert!(effects.phase == Phase::Effects);
        assert!(movement.writes.contains(&GameplayResource::StaminaState));
        assert!(damage.writes.contains(&GameplayResource::Health));
    }

    #[test]
    fn target_rates_stay_distinct() {
        assert_ne!(HZ_1, HZ_50);
        assert_ne!(HZ_50, HZ_60);
        assert_ne!(HZ_60, HZ_128);
        assert_ne!(HZ_128, HZ_255);
        assert_eq!(HZ_128.0, 128);
    }
}
