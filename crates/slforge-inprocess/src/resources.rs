//! Declarative resource-access contracts for the future multicore runtime.
//!
//! This module is deliberately inert: it starts no workers, owns no game state and performs no
//! FFI. It gives the resource, dependency, scheduling and worker-pool agents a single typed
//! vocabulary for declaring what a plugin may read or write, when it may do so and how its
//! deferred results are committed. All game resources remain owned by Rust; a permit is only a
//! proof that the owner thread was inside the declared access window.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::marker::PhantomData;
use std::rc::Rc;
use std::thread::ThreadId;

use crate::production::Handle;

/// Authoritative resources that a plugin may declare. This is not a new state copy: it is the
/// set of Rust-owned resources that the integrator must gate at the corresponding call sites.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum ResourceId {
    Session,
    World,
    Players,
    MirrorServer,
    GameApp,
    PluginRegistry,
    Config,
    PatchRegistry,
}

impl ResourceId {
    pub const ALL: [Self; 8] = [
        Self::Session,
        Self::World,
        Self::Players,
        Self::MirrorServer,
        Self::GameApp,
        Self::PluginRegistry,
        Self::Config,
        Self::PatchRegistry,
    ];
}

/// A deterministic set of declared resources. `BTreeSet` keeps diagnostics and conflict reports
/// independent of insertion order.
#[derive(Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct ResourceSet(BTreeSet<ResourceId>);

impl ResourceSet {
    pub fn new(resources: &[ResourceId]) -> Self {
        Self(resources.iter().copied().collect())
    }

    pub fn insert(&mut self, resource: ResourceId) {
        self.0.insert(resource);
    }

    pub fn contains(&self, resource: ResourceId) -> bool {
        self.0.contains(&resource)
    }

    pub fn iter(&self) -> impl Iterator<Item = ResourceId> + '_ {
        self.0.iter().copied()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// The phase of a dispatch point. `Decision` is synchronous and must not be converted into a
/// deferred command: `BeforeDamage` uses it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum DispatchPhase {
    Prepare,
    Decision,
    Dispatch,
    Commit,
    OwnerCommand,
    BackgroundComplete,
}

/// A declaration of the resources a callback, patch or background task will touch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccessDeclaration {
    pub label: &'static str,
    pub phase: DispatchPhase,
    pub reads: ResourceSet,
    pub writes: ResourceSet,
    /// Every authoritative resource is owner-only today; the flag makes an accidental worker
    /// declaration explicit instead of silently granting access.
    pub owner_only: bool,
}

impl AccessDeclaration {
    pub fn read(phase: DispatchPhase, label: &'static str, resources: &[ResourceId]) -> Self {
        Self {
            label,
            phase,
            reads: ResourceSet::new(resources),
            writes: ResourceSet::default(),
            owner_only: true,
        }
    }

    pub fn write(phase: DispatchPhase, label: &'static str, resources: &[ResourceId]) -> Self {
        Self {
            label,
            phase,
            reads: ResourceSet::default(),
            writes: ResourceSet::new(resources),
            owner_only: true,
        }
    }

    pub fn read_write(
        phase: DispatchPhase,
        label: &'static str,
        reads: &[ResourceId],
        writes: &[ResourceId],
    ) -> Self {
        Self {
            label,
            phase,
            reads: ResourceSet::new(reads),
            writes: ResourceSet::new(writes),
            owner_only: true,
        }
    }
}

#[derive(Default)]
struct BorrowState {
    readers: BTreeMap<ResourceId, usize>,
    writers: BTreeSet<ResourceId>,
}

impl BorrowState {
    fn can_acquire(&self, declaration: &AccessDeclaration) -> bool {
        if declaration.reads == declaration.writes && declaration.reads.is_empty() {
            return false;
        }
        if declaration.writes.iter().any(|resource| {
            self.writers.contains(&resource)
                || self.readers.get(&resource).is_some_and(|&count| count != 0)
        }) {
            return false;
        }
        !declaration
            .reads
            .iter()
            .any(|resource| self.writers.contains(&resource))
    }

    fn acquire(&mut self, declaration: &AccessDeclaration) {
        for resource in declaration.writes.iter() {
            self.writers.insert(resource);
        }
        for resource in declaration.reads.iter() {
            *self.readers.entry(resource).or_default() += 1;
        }
    }

    fn release(&mut self, declaration: &AccessDeclaration) {
        for resource in declaration.writes.iter() {
            self.writers.remove(&resource);
        }
        for resource in declaration.reads.iter() {
            let remove = self
                .readers
                .get_mut(&resource)
                .is_some_and(|count| *count <= 1);
            if remove {
                self.readers.remove(&resource);
            } else if let Some(count) = self.readers.get_mut(&resource) {
                *count -= 1;
            }
        }
    }
}

struct ResourceGateInner {
    owner: ThreadId,
    phase: Cell<DispatchPhase>,
    active_permits: Cell<usize>,
    state: RefCell<BorrowState>,
}

impl ResourceGateInner {
    fn try_access(
        &self,
        gate: Rc<ResourceGateInner>,
        declaration: &AccessDeclaration,
    ) -> Option<AccessPermit> {
        if self.owner != std::thread::current().id()
            || !declaration.owner_only
            || declaration.phase != self.phase.get()
            || !self.state.borrow().can_acquire(declaration)
        {
            return None;
        }
        self.state.borrow_mut().acquire(declaration);
        self.active_permits.set(self.active_permits.get() + 1);
        Some(AccessPermit {
            gate,
            declaration: declaration.clone(),
        })
    }
}

/// A failed attempt to move between dispatch phases.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PhaseError {
    WrongThread,
    ActivePermits,
}

/// Owner-thread gate with checked, nested borrow accounting. The inner `Rc` makes the gate
/// `!Send`/`!Sync`: it cannot be moved to a CLR worker or captured by a spawned task. Permits own
/// an `Rc` clone so a caller can still mutate its own game-state container while a permit lives.
#[derive(Clone)]
pub struct ResourceGate(Rc<ResourceGateInner>);

impl ResourceGate {
    pub fn new(phase: DispatchPhase) -> Self {
        Self(Rc::new(ResourceGateInner {
            owner: std::thread::current().id(),
            phase: Cell::new(phase),
            active_permits: Cell::new(0),
            state: RefCell::new(BorrowState::default()),
        }))
    }

    pub fn is_owner(&self) -> bool {
        self.0.owner == std::thread::current().id()
    }

    pub fn phase(&self) -> DispatchPhase {
        self.0.phase.get()
    }

    /// Change phase only when no permit can outlive the transition. This prevents a stale permit
    /// from releasing a borrow after the new phase has already issued a conflicting one.
    pub fn set_phase(&self, phase: DispatchPhase) -> Result<(), PhaseError> {
        if !self.is_owner() {
            return Err(PhaseError::WrongThread);
        }
        if self.0.active_permits.get() != 0 {
            return Err(PhaseError::ActivePermits);
        }
        self.0.phase.set(phase);
        Ok(())
    }

    /// Issue a scoped permit only when the call is on the owner thread, in the declared phase,
    /// and no conflicting borrow is already active. A nested read while a read is active is
    /// allowed; any write conflict is rejected rather than queued.
    #[must_use]
    pub fn try_access(&self, declaration: &AccessDeclaration) -> Option<AccessPermit> {
        self.0.try_access(Rc::clone(&self.0), declaration)
    }
}

/// Proof of an owner-thread access window. No game reference is stored in the permit; the
/// integrator must still hold the Rust-side borrow at the call site.
#[must_use = "dropping the permit ends the access window"]
pub struct AccessPermit {
    gate: Rc<ResourceGateInner>,
    declaration: AccessDeclaration,
}

impl AccessPermit {
    pub fn declaration(&self) -> &AccessDeclaration {
        &self.declaration
    }
}

impl Drop for AccessPermit {
    fn drop(&mut self) {
        self.gate.state.borrow_mut().release(&self.declaration);
        let active = self.gate.active_permits.get();
        debug_assert!(active != 0);
        self.gate.active_permits.set(active.saturating_sub(1));
    }
}

/// An immutable copy for plugins that are allowed to observe game state but not mutate it.
/// The integrator fills it while holding the authoritative borrow; it never crosses into a
/// worker as a reference to live state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlayerSnapshot {
    pub connection_id: i32,
    pub net_id: u32,
    pub player_id: i32,
    pub health: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GameSnapshot {
    pub world_epoch: u64,
    pub players: Vec<PlayerSnapshot>,
}

impl GameSnapshot {
    /// Reject non-finite or negative health before the snapshot reaches managed code.
    pub fn validate(&self, limits: &CommandLimits) -> bool {
        self.players.len() <= limits.max_pending
            && self
                .players
                .iter()
                .all(|player| player.health.is_finite() && player.health >= 0.0)
    }

    pub fn sort_by_connection(&mut self) {
        self.players
            .sort_by_key(|player| (player.connection_id, player.net_id));
    }
}

/// Bounds for all owned buffers that can outlive a synchronous FFI call.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommandLimits {
    pub max_pending: usize,
    pub max_payload: usize,
    pub max_queue_bytes: usize,
}

impl Default for CommandLimits {
    fn default() -> Self {
        Self {
            max_pending: 256,
            max_payload: 1024 * 1024,
            max_queue_bytes: 4 * 1024 * 1024,
        }
    }
}

/// A plugin generation issued by [`PluginEpochs`]. Slots are never reused, so an old handle
/// cannot become current after unload/reload.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct PluginEpoch {
    pub slot: u64,
    pub generation: u64,
}

impl PluginEpoch {
    pub fn is_valid(&self) -> bool {
        self.slot != 0 && self.generation != 0
    }
}

/// The shared plugin identity rule. Both the native console and the managed manifest loader use
/// this shape: one short UTF-8 token, no whitespace, control characters or path separators.
pub fn is_valid_plugin_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id != "."
        && id != ".."
        && !id.chars().any(|character| {
            character.is_whitespace()
                || character.is_control()
                || character == '/'
                || character == '\\'
        })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EpochError {
    InvalidId,
    AlreadyRegistered,
    Unknown,
    Stale,
    InFlight,
    Exhausted,
}

/// Lifecycle epochs for load/unload/reload, including in-flight callback accounting. Commands
/// carrying a retired epoch are discarded before commit.
#[derive(Default)]
pub struct PluginEpochs {
    slots: BTreeMap<String, u64>,
    generations: BTreeMap<u64, Option<u64>>,
    in_flight: BTreeMap<u64, usize>,
    next_slot: u64,
}

impl PluginEpochs {
    pub fn register(&mut self, plugin_id: &str) -> Result<PluginEpoch, EpochError> {
        if !is_valid_plugin_id(plugin_id) {
            return Err(EpochError::InvalidId);
        }
        if self.slots.contains_key(plugin_id) {
            return Err(EpochError::AlreadyRegistered);
        }
        let slot = self.next_slot.checked_add(1).ok_or(EpochError::Exhausted)?;
        self.next_slot = slot;
        self.slots.insert(plugin_id.to_owned(), slot);
        self.generations.insert(slot, Some(1));
        Ok(PluginEpoch {
            slot,
            generation: 1,
        })
    }

    pub fn unregister(&mut self, plugin_id: &str) -> Result<(), EpochError> {
        let Some(&slot) = self.slots.get(plugin_id) else {
            return Err(EpochError::Unknown);
        };
        if self.in_flight.get(&slot).copied().unwrap_or(0) != 0 {
            return Err(EpochError::InFlight);
        }
        self.slots.remove(plugin_id);
        self.generations.insert(slot, None);
        Ok(())
    }

    pub fn reload(&mut self, plugin_id: &str) -> Result<PluginEpoch, EpochError> {
        let Some(&slot) = self.slots.get(plugin_id) else {
            return Err(EpochError::Unknown);
        };
        if self.in_flight.get(&slot).copied().unwrap_or(0) != 0 {
            return Err(EpochError::InFlight);
        }
        let generation = self
            .generations
            .get(&slot)
            .copied()
            .flatten()
            .and_then(|generation| generation.checked_add(1))
            .ok_or(EpochError::Stale)?;
        self.generations.insert(slot, Some(generation));
        Ok(PluginEpoch { slot, generation })
    }

    pub fn enter(&mut self, epoch: PluginEpoch) -> Result<(), EpochError> {
        if !self.is_current(epoch) {
            return Err(EpochError::Stale);
        }
        *self.in_flight.entry(epoch.slot).or_default() += 1;
        Ok(())
    }

    pub fn leave(&mut self, epoch: PluginEpoch) {
        let Some(count) = self.in_flight.get_mut(&epoch.slot) else {
            return;
        };
        *count = count.saturating_sub(1);
        if *count == 0 {
            self.in_flight.remove(&epoch.slot);
        }
    }

    pub fn is_current(&self, epoch: PluginEpoch) -> bool {
        epoch.is_valid() && self.generations.get(&epoch.slot) == Some(&Some(epoch.generation))
    }
}

/// Typed mutations that a managed plugin may propose. They carry owned values and a generation,
/// never a pointer or a borrow of live game state.
#[derive(Clone, Debug, PartialEq)]
pub enum ResourceCommand {
    SetPlayerHealth {
        world_epoch: u64,
        handle: Handle,
        value: f32,
    },
    EmitServiceEvent {
        world_epoch: u64,
        service: String,
        version: u32,
        name: String,
        payload: Vec<u8>,
    },
}

impl ResourceCommand {
    pub fn validate(&self, limits: &CommandLimits) -> bool {
        match self {
            Self::SetPlayerHealth {
                world_epoch,
                handle,
                value,
            } => {
                *world_epoch != 0
                    && handle.id != 0
                    && handle.generation != 0
                    && value.is_finite()
                    && *value >= 0.0
            }
            Self::EmitServiceEvent {
                world_epoch,
                service,
                version,
                name,
                payload,
            } => {
                *world_epoch != 0
                    && *version != 0
                    && !service.is_empty()
                    && service.len() <= 128
                    && !name.is_empty()
                    && name.len() <= 128
                    && payload.len() <= limits.max_payload
            }
        }
    }

    pub fn reads(&self) -> ResourceSet {
        match self {
            Self::SetPlayerHealth { .. } => {
                ResourceSet::new(&[ResourceId::Players, ResourceId::World])
            }
            Self::EmitServiceEvent { .. } => ResourceSet::new(&[ResourceId::GameApp]),
        }
    }

    pub fn writes(&self) -> ResourceSet {
        match self {
            Self::SetPlayerHealth { .. } => {
                ResourceSet::new(&[ResourceId::Session, ResourceId::MirrorServer])
            }
            Self::EmitServiceEvent { .. } => ResourceSet::new(&[ResourceId::GameApp]),
        }
    }

    /// Heap/payload bytes represented by this owned command. Used to bound the whole queue, not
    /// just the number of entries.
    pub fn owned_bytes(&self) -> usize {
        match self {
            Self::SetPlayerHealth { .. } => {
                std::mem::size_of::<u64>()
                    + std::mem::size_of::<Handle>()
                    + std::mem::size_of::<f32>()
            }
            Self::EmitServiceEvent {
                service,
                name,
                payload,
                ..
            } => {
                std::mem::size_of::<u64>()
                    + service.len()
                    + std::mem::size_of::<u32>()
                    + name.len()
                    + payload.len()
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandError {
    Invalid,
    Stale,
    QueueFull,
    SequenceExhausted,
    WrongPhase,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QueuedCommand {
    pub sequence: u64,
    pub plugin_epoch: PluginEpoch,
    pub command: ResourceCommand,
}

/// Every accepted command gets an explicit commit or stale outcome. Nothing is silently dropped.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CommandDrain {
    pub ready: Vec<QueuedCommand>,
    pub stale: Vec<QueuedCommand>,
}

/// A bounded, owner-thread command queue. Results prepared elsewhere are submitted on the owner
/// thread and applied in sequence during [`DispatchPhase::Commit`].
pub struct CommandQueue {
    next_sequence: u64,
    pending: VecDeque<QueuedCommand>,
    pending_bytes: usize,
    limits: CommandLimits,
    _owner_affine: PhantomData<Rc<()>>,
}

impl CommandQueue {
    pub fn new(limits: CommandLimits) -> Self {
        Self {
            next_sequence: 0,
            pending: VecDeque::new(),
            pending_bytes: 0,
            limits,
            _owner_affine: PhantomData,
        }
    }

    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub fn queued_bytes(&self) -> usize {
        self.pending_bytes
    }

    /// Accept a command only for a current plugin generation. A rejected command consumes no
    /// sequence number, so the caller can retry it deliberately.
    pub fn submit(
        &mut self,
        epochs: &PluginEpochs,
        plugin_epoch: PluginEpoch,
        command: ResourceCommand,
    ) -> Result<u64, CommandError> {
        if !plugin_epoch.is_valid() || !command.validate(&self.limits) {
            return Err(CommandError::Invalid);
        }
        if !epochs.is_current(plugin_epoch) {
            return Err(CommandError::Stale);
        }
        let bytes = command.owned_bytes();
        if self.pending.len() >= self.limits.max_pending
            || bytes
                > self
                    .limits
                    .max_queue_bytes
                    .saturating_sub(self.pending_bytes)
        {
            return Err(CommandError::QueueFull);
        }
        let sequence = self
            .next_sequence
            .checked_add(1)
            .ok_or(CommandError::SequenceExhausted)?;
        self.next_sequence = sequence;
        self.pending_bytes += bytes;
        self.pending.push_back(QueuedCommand {
            sequence,
            plugin_epoch,
            command,
        });
        Ok(sequence)
    }

    /// Drop everything proposed by a retired plugin generation before commit.
    pub fn discard_epoch(&mut self, epoch: PluginEpoch) -> usize {
        let before = self.pending.len();
        self.pending.retain(|entry| {
            if entry.plugin_epoch == epoch {
                self.pending_bytes = self
                    .pending_bytes
                    .saturating_sub(entry.command.owned_bytes());
                false
            } else {
                true
            }
        });
        before - self.pending.len()
    }

    /// Return ready commands in submission order and retired commands as explicit stale results.
    pub fn drain_for_commit(
        &mut self,
        epochs: &PluginEpochs,
        phase: DispatchPhase,
    ) -> Result<CommandDrain, CommandError> {
        if phase != DispatchPhase::Commit {
            return Err(CommandError::WrongPhase);
        }
        let mut drained = CommandDrain::default();
        for entry in self.pending.drain(..) {
            if epochs.is_current(entry.plugin_epoch) {
                drained.ready.push(entry);
            } else {
                drained.stale.push(entry);
            }
        }
        self.pending_bytes = 0;
        Ok(drained)
    }
}

/// Where a native patch may be activated. Activation itself remains an integration point; this
/// only declares the safe boundary and keeps unload from leaving a patch live.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum ActivationBoundary {
    PluginLoad,
    SceneReady,
    RoundStart,
    OwnerCommand,
}

impl ActivationBoundary {
    fn compatible(self, phase: DispatchPhase) -> bool {
        match self {
            Self::PluginLoad | Self::SceneReady | Self::RoundStart => {
                matches!(phase, DispatchPhase::Commit | DispatchPhase::OwnerCommand)
            }
            Self::OwnerCommand => phase == DispatchPhase::OwnerCommand,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PatchError {
    Invalid,
    Conflict,
    Stale,
    Exhausted,
}

/// The four native patch shapes a future runtime may support. No hook is installed by this module.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum PatchKind {
    Prefix,
    Postfix,
    Replacement,
    Finalizer,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PatchDeclaration {
    pub id: String,
    pub target: String,
    pub kind: PatchKind,
    pub epoch: PluginEpoch,
    pub reads: ResourceSet,
    pub writes: ResourceSet,
    /// Higher values are applied later; ties are broken by `id` for deterministic ordering.
    pub order: i32,
    pub activation: ActivationBoundary,
}

impl PatchDeclaration {
    fn validate(&self, epochs: &PluginEpochs) -> bool {
        !self.id.is_empty()
            && self.id.len() <= 128
            && !self.id.chars().any(char::is_whitespace)
            && !self.target.is_empty()
            && self.target.len() <= 128
            && epochs.is_current(self.epoch)
    }

    fn conflicts(&self, other: &Self) -> bool {
        // A replacement owns the whole target; additive prefixes/postfixes/finalizers may coexist
        // when their declared resources do not conflict.
        (self.target == other.target
            && (self.kind == PatchKind::Replacement || other.kind == PatchKind::Replacement))
            || self
                .writes
                .iter()
                .any(|resource| other.writes.contains(resource) || other.reads.contains(resource))
            || other
                .writes
                .iter()
                .any(|resource| self.reads.contains(resource))
    }
}

/// Registry of future Native Patching declarations. It neither patches code nor patches game
/// data in this round; it defines the order and activation boundary an integrator must honour.
#[derive(Default)]
pub struct PatchRegistry {
    patches: BTreeMap<String, PatchDeclaration>,
}

impl PatchRegistry {
    pub fn register(
        &mut self,
        epochs: &PluginEpochs,
        patch: PatchDeclaration,
    ) -> Result<(), PatchError> {
        if !patch.validate(epochs) {
            return Err(if epochs.is_current(patch.epoch) {
                PatchError::Invalid
            } else {
                PatchError::Stale
            });
        }
        if self.patches.values().any(|other| patch.conflicts(other)) {
            return Err(PatchError::Conflict);
        }
        self.patches.insert(patch.id.clone(), patch);
        Ok(())
    }

    pub fn remove_epoch(&mut self, epoch: PluginEpoch) -> usize {
        let before = self.patches.len();
        self.patches.retain(|_, patch| patch.epoch != epoch);
        before - self.patches.len()
    }

    /// Patches sorted by `(order, id)` so activation never depends on registration order.
    pub fn ordered(&self) -> Vec<PatchDeclaration> {
        let mut patches: Vec<_> = self.patches.values().cloned().collect();
        patches.sort_by(|left, right| {
            left.order
                .cmp(&right.order)
                .then_with(|| left.id.cmp(&right.id))
        });
        patches
    }

    pub fn activate(
        &self,
        epochs: &PluginEpochs,
        boundary: ActivationBoundary,
        phase: DispatchPhase,
    ) -> Vec<PatchDeclaration> {
        self.ordered()
            .into_iter()
            .filter(|patch| {
                patch.activation == boundary
                    && patch.activation.compatible(phase)
                    && epochs.is_current(patch.epoch)
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct TaskId(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackgroundError {
    Invalid,
    QueueFull,
    Stale,
    SequenceExhausted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BackgroundLimits {
    pub max_pending: usize,
    pub max_payload: usize,
    pub max_queue_bytes: usize,
    pub max_budget_ns: u64,
}

impl Default for BackgroundLimits {
    fn default() -> Self {
        Self {
            max_pending: 64,
            max_payload: 1024 * 1024,
            max_queue_bytes: 4 * 1024 * 1024,
            max_budget_ns: 60 * 1_000_000_000,
        }
    }
}

/// A planned background task. It has declared read/write sets, an owned bounded input and the
/// plugin epoch at planning time. It carries no game pointer and no CLR callback.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackgroundTask {
    pub id: TaskId,
    pub epoch: PluginEpoch,
    pub reads: ResourceSet,
    pub writes: ResourceSet,
    pub priority: i32,
    pub budget_ns: u64,
    pub input: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackgroundResult {
    pub id: TaskId,
    pub epoch: PluginEpoch,
    pub status: u8,
    pub output: Vec<u8>,
}

impl BackgroundResult {
    fn owned_bytes(&self) -> usize {
        std::mem::size_of::<TaskId>()
            + std::mem::size_of::<PluginEpoch>()
            + std::mem::size_of::<u8>()
            + self.output.len()
    }
}

/// The integrator implements this once on top of the common worker pool. SLForge does not start
/// its own threads or runtime.
pub trait BackgroundTaskSink: Send + Sync {
    fn submit(&self, task: BackgroundTask) -> Result<(), BackgroundError>;
}

/// Bounded owner-thread staging for completed background work. The scheduler must drain it only
/// in [`DispatchPhase::Commit`] and validate epochs before applying results.
pub struct BackgroundResults {
    next_id: u64,
    pending: VecDeque<BackgroundResult>,
    pending_bytes: usize,
    limits: BackgroundLimits,
    _owner_affine: PhantomData<Rc<()>>,
}

impl BackgroundResults {
    pub fn new(limits: BackgroundLimits) -> Self {
        Self {
            next_id: 0,
            pending: VecDeque::new(),
            pending_bytes: 0,
            limits,
            _owner_affine: PhantomData,
        }
    }

    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub fn queued_bytes(&self) -> usize {
        self.pending_bytes
    }

    /// Plan work only for a current plugin generation. A stale plan cannot be handed to the
    /// shared worker pool in the first place.
    #[allow(clippy::too_many_arguments)]
    pub fn plan(
        &mut self,
        epochs: &PluginEpochs,
        epoch: PluginEpoch,
        reads: ResourceSet,
        writes: ResourceSet,
        priority: i32,
        budget_ns: u64,
        input: Vec<u8>,
    ) -> Result<BackgroundTask, BackgroundError> {
        if !epoch.is_valid()
            || !epochs.is_current(epoch)
            || reads.is_empty() && writes.is_empty()
            || input.len() > self.limits.max_payload
            || budget_ns == 0
            || budget_ns > self.limits.max_budget_ns
        {
            return Err(BackgroundError::Invalid);
        }
        let id = self
            .next_id
            .checked_add(1)
            .ok_or(BackgroundError::SequenceExhausted)?;
        self.next_id = id;
        Ok(BackgroundTask {
            id: TaskId(id),
            epoch,
            reads,
            writes,
            priority,
            budget_ns,
            input,
        })
    }

    /// Called on the owner thread by the common runtime's completion callback. Results from a
    /// plugin generation that retired while the task was running are rejected here as well as at
    /// commit, so they cannot occupy bounded staging space.
    pub fn complete(
        &mut self,
        epochs: &PluginEpochs,
        result: BackgroundResult,
    ) -> Result<(), BackgroundError> {
        if !result.epoch.is_valid() || result.output.len() > self.limits.max_payload {
            return Err(BackgroundError::Invalid);
        }
        if !epochs.is_current(result.epoch) {
            return Err(BackgroundError::Stale);
        }
        let bytes = result.owned_bytes();
        if self.pending.len() >= self.limits.max_pending
            || bytes
                > self
                    .limits
                    .max_queue_bytes
                    .saturating_sub(self.pending_bytes)
        {
            return Err(BackgroundError::QueueFull);
        }
        self.pending_bytes += bytes;
        self.pending.push_back(result);
        Ok(())
    }

    pub fn discard_epoch(&mut self, epoch: PluginEpoch) -> usize {
        let before = self.pending.len();
        self.pending.retain(|result| {
            if result.epoch == epoch {
                self.pending_bytes = self.pending_bytes.saturating_sub(result.owned_bytes());
                false
            } else {
                true
            }
        });
        before - self.pending.len()
    }

    pub fn drain_ready(
        &mut self,
        epochs: &PluginEpochs,
        phase: DispatchPhase,
    ) -> Result<Vec<BackgroundResult>, BackgroundError> {
        if phase != DispatchPhase::Commit {
            return Err(BackgroundError::Stale);
        }
        let mut ready = Vec::new();
        for result in self.pending.drain(..) {
            if epochs.is_current(result.epoch) {
                ready.push(result);
            }
        }
        self.pending_bytes = 0;
        Ok(ready)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_rejects_conflicting_nested_borrows_and_restores_after_drop() {
        let gate = ResourceGate::new(DispatchPhase::Decision);
        let read = AccessDeclaration::read(
            DispatchPhase::Decision,
            "read",
            &[ResourceId::World, ResourceId::Players],
        );
        let write =
            AccessDeclaration::write(DispatchPhase::Decision, "write", &[ResourceId::World]);
        let first = gate.try_access(&read).expect("first read");
        let second = gate.try_access(&read).expect("nested read");
        assert!(
            gate.try_access(&write).is_none(),
            "write conflicts with read"
        );
        drop(first);
        assert!(
            gate.try_access(&write).is_none(),
            "the nested read is still active"
        );
        assert!(
            gate.try_access(&AccessDeclaration::write(
                DispatchPhase::OwnerCommand,
                "wrong phase",
                &[ResourceId::World],
            ))
            .is_none()
        );
        drop(second);
        assert!(
            gate.try_access(&write).is_some(),
            "write is allowed after every read is released"
        );
        assert!(read.owner_only);
    }

    #[test]
    fn gate_refuses_phase_change_while_a_permit_is_active() {
        let gate = ResourceGate::new(DispatchPhase::Dispatch);
        let read = AccessDeclaration::read(DispatchPhase::Dispatch, "read", &[ResourceId::World]);
        let permit = gate.try_access(&read).expect("dispatch read");
        assert_eq!(
            gate.set_phase(DispatchPhase::OwnerCommand),
            Err(PhaseError::ActivePermits)
        );
        assert_eq!(gate.phase(), DispatchPhase::Dispatch);
        drop(permit);
        assert_eq!(gate.set_phase(DispatchPhase::OwnerCommand), Ok(()));
        assert_eq!(gate.phase(), DispatchPhase::OwnerCommand);
    }

    #[test]
    fn gate_rejects_declarations_without_resources_or_owner_affinity() {
        let gate = ResourceGate::new(DispatchPhase::Commit);
        assert!(
            gate.try_access(&AccessDeclaration::read(
                DispatchPhase::Commit,
                "empty",
                &[]
            ))
            .is_none()
        );
        let mut worker_decl =
            AccessDeclaration::read(DispatchPhase::Commit, "worker", &[ResourceId::World]);
        worker_decl.owner_only = false;
        assert!(gate.try_access(&worker_decl).is_none());
    }

    #[test]
    fn command_queue_is_bounded_ordered_and_discards_retired_epochs() {
        let mut epochs = PluginEpochs::default();
        let epoch = epochs.register("commands").unwrap();
        let mut queue = CommandQueue::new(CommandLimits {
            max_pending: 2,
            max_payload: 8,
            max_queue_bytes: 64,
        });
        let command = ResourceCommand::SetPlayerHealth {
            world_epoch: 9,
            handle: Handle {
                id: 3,
                generation: 4,
            },
            value: 50.0,
        };
        assert!(
            queue
                .drain_for_commit(&epochs, DispatchPhase::Decision)
                .is_err()
        );
        assert_eq!(queue.submit(&epochs, epoch, command.clone()), Ok(1));
        assert_eq!(queue.submit(&epochs, epoch, command.clone()), Ok(2));
        assert_eq!(
            queue.submit(&epochs, epoch, command.clone()),
            Err(CommandError::QueueFull)
        );
        assert_eq!(queue.queued_bytes(), 2 * command.owned_bytes());
        let committed = queue
            .drain_for_commit(&epochs, DispatchPhase::Commit)
            .unwrap();
        assert_eq!(
            committed
                .ready
                .iter()
                .map(|entry| entry.sequence)
                .collect::<Vec<_>>(),
            [1, 2]
        );
        assert!(committed.stale.is_empty());
        assert!(queue.is_empty());
        assert_eq!(queue.queued_bytes(), 0);

        let stale = ResourceCommand::SetPlayerHealth {
            world_epoch: 9,
            handle: Handle {
                id: 4,
                generation: 5,
            },
            value: 60.0,
        };
        assert_eq!(queue.submit(&epochs, epoch, stale.clone()), Ok(3));
        let retired = epochs.reload("commands").unwrap();
        assert_eq!(
            queue.submit(&epochs, epoch, stale.clone()),
            Err(CommandError::Stale)
        );
        let drained = queue
            .drain_for_commit(&epochs, DispatchPhase::Commit)
            .unwrap();
        assert!(drained.ready.is_empty());
        assert_eq!(drained.stale.len(), 1);
        assert_eq!(drained.stale[0].sequence, 3);
        assert_eq!(queue.discard_epoch(retired), 0);

        let invalid = ResourceCommand::SetPlayerHealth {
            world_epoch: 9,
            handle: Handle {
                id: 3,
                generation: 4,
            },
            value: f32::NAN,
        };
        assert!(queue.submit(&epochs, retired, invalid).is_err());
        assert_eq!(queue.submit(&epochs, retired, command.clone()), Ok(4));
        assert_eq!(queue.discard_epoch(retired), 1);
        assert_eq!(queue.queued_bytes(), 0);
    }

    #[test]
    fn service_event_commands_validate_bounded_owned_payloads() {
        let limits = CommandLimits::default();
        let valid = ResourceCommand::EmitServiceEvent {
            world_epoch: 1,
            service: "svc".into(),
            version: 1,
            name: "event".into(),
            payload: vec![1, 2, 3],
        };
        assert!(valid.validate(&limits));
        let mut oversized = valid.clone();
        if let ResourceCommand::EmitServiceEvent { payload, .. } = &mut oversized {
            payload.resize(limits.max_payload + 1, 0);
        }
        assert!(!oversized.validate(&limits));
    }

    #[test]
    fn command_queue_enforces_total_byte_bound() {
        let mut epochs = PluginEpochs::default();
        let epoch = epochs.register("bytes").unwrap();
        let mut queue = CommandQueue::new(CommandLimits {
            max_pending: 4,
            max_payload: 20,
            max_queue_bytes: 40,
        });
        let command = ResourceCommand::EmitServiceEvent {
            world_epoch: 1,
            service: "s".into(),
            version: 1,
            name: "n".into(),
            payload: vec![0; 20],
        };
        assert_eq!(queue.submit(&epochs, epoch, command.clone()), Ok(1));
        assert_eq!(
            queue.submit(&epochs, epoch, command),
            Err(CommandError::QueueFull)
        );
    }

    #[test]
    fn plugin_ids_follow_one_shared_rule() {
        assert!(is_valid_plugin_id("fixture"));
        assert!(is_valid_plugin_id("a-b_c.1"));
        for invalid in ["", ".", "..", "a b", "../evil", "a\\b", "a\nb"] {
            assert!(!is_valid_plugin_id(invalid), "accepted {invalid:?}");
        }
        assert!(!is_valid_plugin_id(&"x".repeat(129)));
    }

    #[test]
    fn plugin_epochs_reject_reload_during_in_flight_and_stale_commands() {
        let mut epochs = PluginEpochs::default();
        let first = epochs.register("fixture").unwrap();
        assert!(epochs.is_current(first));
        epochs.enter(first).unwrap();
        assert_eq!(epochs.reload("fixture"), Err(EpochError::InFlight));
        assert_eq!(epochs.unregister("fixture"), Err(EpochError::InFlight));
        epochs.leave(first);
        let second = epochs.reload("fixture").unwrap();
        assert_ne!(first, second);
        assert!(!epochs.is_current(first));
        assert_eq!(epochs.enter(first), Err(EpochError::Stale));
        epochs.unregister("fixture").unwrap();
        assert!(!epochs.is_current(second));
        let reloaded = epochs.register("fixture").unwrap();
        assert_ne!(reloaded, first);
        assert_ne!(reloaded, second);
        assert_eq!(epochs.register("bad id"), Err(EpochError::InvalidId));
    }

    #[test]
    fn patch_registry_orders_by_key_and_uses_current_epoch_boundaries() {
        let mut epochs = PluginEpochs::default();
        let epoch = epochs.register("patcher").unwrap();
        let mut patches = PatchRegistry::default();
        let patch = |id: &str, order: i32, writes: &[ResourceId]| PatchDeclaration {
            id: id.into(),
            target: "some.target".into(),
            kind: PatchKind::Prefix,
            epoch,
            reads: ResourceSet::default(),
            writes: ResourceSet::new(writes),
            order,
            activation: ActivationBoundary::SceneReady,
        };
        patches
            .register(&epochs, patch("b", 5, &[ResourceId::World]))
            .unwrap();
        patches
            .register(&epochs, patch("a", 5, &[ResourceId::Players]))
            .unwrap();
        assert_eq!(
            patches
                .ordered()
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert_eq!(
            patches.register(&epochs, patch("c", 6, &[ResourceId::World])),
            Err(PatchError::Conflict)
        );
        let mut replacement = patch("d", 7, &[]);
        replacement.kind = PatchKind::Replacement;
        assert_eq!(
            patches.register(&epochs, replacement),
            Err(PatchError::Conflict)
        );
        assert_eq!(
            patches.activate(
                &epochs,
                ActivationBoundary::SceneReady,
                DispatchPhase::Decision
            ),
            Vec::new()
        );
        let active = patches.activate(
            &epochs,
            ActivationBoundary::SceneReady,
            DispatchPhase::Commit,
        );
        assert_eq!(active.len(), 2);
        epochs.enter(epoch).unwrap();
        epochs.unregister("patcher").unwrap_err();
        epochs.leave(epoch);
        epochs.unregister("patcher").unwrap();
        assert!(
            patches
                .activate(
                    &epochs,
                    ActivationBoundary::SceneReady,
                    DispatchPhase::Commit
                )
                .is_empty()
        );
        patches.remove_epoch(epoch);
    }

    #[test]
    fn background_results_drop_stale_epochs_and_only_drain_at_commit() {
        let mut epochs = PluginEpochs::default();
        let epoch = epochs.register("worker").unwrap();
        let mut results = BackgroundResults::new(BackgroundLimits {
            max_pending: 1,
            max_payload: 4,
            max_queue_bytes: 64,
            max_budget_ns: 10,
        });
        let task = results
            .plan(
                &epochs,
                epoch,
                ResourceSet::new(&[ResourceId::World]),
                ResourceSet::default(),
                0,
                5,
                vec![1],
            )
            .unwrap();
        assert!(
            results
                .complete(
                    &epochs,
                    BackgroundResult {
                        id: task.id,
                        epoch,
                        status: 0,
                        output: vec![2],
                    }
                )
                .is_ok()
        );
        assert!(
            results
                .drain_ready(&epochs, DispatchPhase::Decision)
                .is_err()
        );
        epochs.unregister("worker").unwrap();
        let ready = results.drain_ready(&epochs, DispatchPhase::Commit).unwrap();
        assert!(
            ready.is_empty(),
            "a result from a retired plugin must not commit"
        );
        assert!(
            results
                .complete(
                    &epochs,
                    BackgroundResult {
                        id: task.id,
                        epoch,
                        status: 0,
                        output: vec![0; 5],
                    },
                )
                .is_err()
        );
    }

    #[test]
    fn background_plans_reject_retired_epochs_and_stage_bounded_results() {
        let mut epochs = PluginEpochs::default();
        let epoch = epochs.register("worker").unwrap();
        let mut results = BackgroundResults::new(BackgroundLimits {
            max_pending: 2,
            max_payload: 8,
            max_queue_bytes: 32,
            max_budget_ns: 10,
        });
        let task = results
            .plan(
                &epochs,
                epoch,
                ResourceSet::new(&[ResourceId::World]),
                ResourceSet::default(),
                0,
                5,
                vec![1],
            )
            .unwrap();
        let result = BackgroundResult {
            id: task.id,
            epoch,
            status: 0,
            output: vec![2],
        };
        results.complete(&epochs, result.clone()).unwrap();
        assert_eq!(
            results.complete(&epochs, result.clone()),
            Err(BackgroundError::QueueFull)
        );
        assert_eq!(results.queued_bytes(), result.owned_bytes());
        let retired = epochs.reload("worker").unwrap();
        assert_eq!(
            results.plan(
                &epochs,
                epoch,
                ResourceSet::new(&[ResourceId::World]),
                ResourceSet::default(),
                0,
                5,
                vec![1],
            ),
            Err(BackgroundError::Invalid)
        );
        assert_eq!(
            results.complete(&epochs, result),
            Err(BackgroundError::Stale)
        );
        assert_eq!(results.discard_epoch(epoch), 1);
        assert_eq!(results.queued_bytes(), 0);
        assert_eq!(
            results.drain_ready(&epochs, DispatchPhase::Commit).unwrap(),
            Vec::new()
        );
        assert!(
            results
                .plan(
                    &epochs,
                    retired,
                    ResourceSet::new(&[ResourceId::World]),
                    ResourceSet::default(),
                    0,
                    5,
                    vec![1],
                )
                .is_ok()
        );
    }

    #[test]
    fn snapshots_validate_health_before_reaching_managed_code() {
        let limits = CommandLimits::default();
        let mut snapshot = GameSnapshot {
            world_epoch: 1,
            players: vec![PlayerSnapshot {
                connection_id: 2,
                net_id: 3,
                player_id: 4,
                health: 100.0,
            }],
        };
        assert!(snapshot.validate(&limits));
        snapshot.players[0].health = f32::NAN;
        assert!(!snapshot.validate(&limits));
    }
}
