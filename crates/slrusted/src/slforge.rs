//! In-process managed plugin lifecycle; game state remains owned by Rust.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::ThreadId;

use sl_config::{SlForgeSettings, slforge::ManagedScope};
use sl_game::players::Players;
use sl_game::session::Session;
use sl_net::MirrorServer;
use sl_net::world::World;
use slforge_inprocess::production::{
    GameApi, Handle, Host, PlayerInfo, ServiceCallFn, ServiceDrainFn, attach,
};
use slforge_inprocess::resources::{
    AccessDeclaration, AccessPermit, DispatchPhase, ResourceGate, ResourceId, is_valid_plugin_id,
};
use slforge_modules::{GameApp, abi};

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum ApiState {
    Unavailable = 0,
    Ready = 1,
}

fn game_read_declaration() -> &'static AccessDeclaration {
    static DECL: OnceLock<AccessDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        AccessDeclaration::read(
            DispatchPhase::OwnerCommand,
            "game_api_read",
            &[
                ResourceId::Session,
                ResourceId::World,
                ResourceId::Players,
                ResourceId::MirrorServer,
            ],
        )
    })
}

fn game_write_declaration() -> &'static AccessDeclaration {
    static DECL: OnceLock<AccessDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        AccessDeclaration::read_write(
            DispatchPhase::OwnerCommand,
            "game_api_write",
            &[ResourceId::World, ResourceId::Players],
            &[ResourceId::Session, ResourceId::MirrorServer],
        )
    })
}

/// Coalesce the command gate's coarse resources into authoritative graph groups. The runtime
/// group also contains the owner-only plugin registry and service state used by console commands.
pub(crate) fn command_graph_accesses() -> Vec<sl_dependencies::ResourceAccess> {
    use sl_dependencies::{ResourceAccess, ResourceId as GraphId};
    use sl_game::resources::ResourceGroup;

    let groups = |resource| -> &'static [ResourceGroup] {
        match resource {
            ResourceId::Session => &ResourceGroup::ALL,
            ResourceId::World | ResourceId::MirrorServer => &[ResourceGroup::Network],
            ResourceId::Players => &[ResourceGroup::Player],
            ResourceId::GameApp
            | ResourceId::PluginRegistry
            | ResourceId::Config
            | ResourceId::PatchRegistry => &[ResourceGroup::Runtime],
        }
    };
    let mut accesses = std::collections::BTreeMap::new();
    for resource in game_read_declaration().reads.iter() {
        for group in groups(resource) {
            let id = GraphId::new(group.id());
            accesses.insert(id, ResourceAccess::read(id));
        }
    }
    for resource in game_write_declaration()
        .writes
        .iter()
        .chain([ResourceId::GameApp, ResourceId::PluginRegistry])
    {
        for group in groups(resource) {
            let id = GraphId::new(group.id());
            accesses.insert(id, ResourceAccess::write(id));
        }
    }
    accesses.into_values().collect()
}

/// A single SLForge runtime may exist per process. A second live `Runtime::start`
/// is rejected instead of replacing borrowed game-state pointers underneath it.
static RUNTIME_ACTIVE: AtomicBool = AtomicBool::new(false);
static RUNTIME_OWNER: Mutex<Option<ThreadId>> = Mutex::new(None);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

fn claim_runtime() -> bool {
    let mut owner = lock(&RUNTIME_OWNER);
    if RUNTIME_ACTIVE
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return false;
    }
    *owner = Some(std::thread::current().id());
    true
}

fn release_runtime() {
    let mut owner = lock(&RUNTIME_OWNER);
    RUNTIME_ACTIVE.store(false, Ordering::Release);
    *owner = None;
}

#[derive(Clone, Copy)]
enum NativeCallKind {
    Game,
    Service,
}

thread_local! {
    static GAME_CALL_ACTIVE: Cell<bool> = const { Cell::new(false) };
    static SERVICE_CALL_ACTIVE: Cell<bool> = const { Cell::new(false) };
}

struct NativeCallGuard(NativeCallKind);

impl Drop for NativeCallGuard {
    fn drop(&mut self) {
        let flag = match self.0 {
            NativeCallKind::Game => &GAME_CALL_ACTIVE,
            NativeCallKind::Service => &SERVICE_CALL_ACTIVE,
        };
        let _ = flag.try_with(|active| active.set(false));
    }
}

/// Check thread ownership and reject reentry before creating any context reference.
fn enter_native_call(kind: NativeCallKind) -> Option<NativeCallGuard> {
    if *lock(&RUNTIME_OWNER) != Some(std::thread::current().id()) {
        return None;
    }
    let flag = match kind {
        NativeCallKind::Game => &GAME_CALL_ACTIVE,
        NativeCallKind::Service => &SERVICE_CALL_ACTIVE,
    };
    flag.try_with(|active| {
        if active.replace(true) {
            None
        } else {
            Some(NativeCallGuard(kind))
        }
    })
    .ok()
    .flatten()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Service,
    Game,
}

#[derive(Clone)]
enum TokenContext {
    Service(Rc<RefCell<ServiceContext>>),
    Game(Rc<RefCell<GameApiContext>>),
}

impl TokenContext {
    fn kind(&self) -> TokenKind {
        match self {
            Self::Service(_) => TokenKind::Service,
            Self::Game(_) => TokenKind::Game,
        }
    }
}

struct TokenRecord {
    id: usize,
    context: TokenContext,
}

thread_local! {
    // Context ownership never leaves the owner thread. Callbacks use checked dynamic borrows.
    static TOKENS: RefCell<Vec<TokenRecord>> = const { RefCell::new(Vec::new()) };
}
static NEXT_TOKEN_ID: AtomicUsize = AtomicUsize::new(1);
const MAX_TOKENS: usize = 16;

fn issue_token(context: TokenContext) -> Result<*mut (), String> {
    TOKENS.with(|tokens| {
        let mut tokens = tokens.borrow_mut();
        if tokens.len() >= MAX_TOKENS {
            return Err("SLForge token table exhausted".into());
        }
        let id = NEXT_TOKEN_ID
            .try_update(Ordering::AcqRel, Ordering::Acquire, |id| id.checked_add(1))
            .map_err(|_| "SLForge token IDs exhausted".to_string())?;
        tokens.push(TokenRecord { id, context });
        // A token is an opaque integer carried in the ABI pointer slot; it is never dereferenced.
        Ok(std::ptr::without_provenance_mut(id))
    })
}

/// Resolve a token without dereferencing it first. Stale pointers are rejected by address.
fn resolve_token(token: *mut (), kind: TokenKind) -> Option<TokenContext> {
    if token.is_null() {
        return None;
    }
    let address = token.addr();
    TOKENS.with(|tokens| {
        tokens
            .borrow()
            .iter()
            .find(|entry| entry.id == address && entry.context.kind() == kind)
            .map(|record| record.context.clone())
    })
}

fn invalidate_tokens() {
    TOKENS.with(|tokens| tokens.borrow_mut().clear());
}

// Never reuse an externally visible handle generation, including across runtime restarts.
static NEXT_HANDLE_GENERATION: AtomicU32 = AtomicU32::new(1);

#[derive(Default)]
struct HandleTable {
    epoch: Option<u64>,
    players: HashMap<u32, (u32, u32)>, // connection -> (network ID, generation)
    objects: HashMap<u32, u32>,
}

impl HandleTable {
    fn observe_epoch(&mut self, epoch: u64) {
        if self.epoch != Some(epoch) {
            self.players.clear();
            self.objects.clear();
            self.epoch = Some(epoch);
        }
    }

    fn next_generation() -> Option<u32> {
        NEXT_HANDLE_GENERATION
            .try_update(Ordering::AcqRel, Ordering::Acquire, |id| id.checked_add(1))
            .ok()
    }

    fn player(&mut self, conn: u32, net_id: u32) -> Option<u32> {
        if let Some(&(existing_id, generation)) = self.players.get(&conn)
            && existing_id == net_id
        {
            return Some(generation);
        }
        let generation = Self::next_generation()?;
        self.players.insert(conn, (net_id, generation));
        Some(generation)
    }

    fn object(&mut self, net_id: u32) -> Option<u32> {
        if let Some(&generation) = self.objects.get(&net_id) {
            return Some(generation);
        }
        let generation = Self::next_generation()?;
        self.objects.insert(net_id, generation);
        Some(generation)
    }
}

pub struct GameApiContext {
    host: Arc<Host>,
    state: AtomicU8,
    session: *mut Session,
    world: *mut World,
    server: *mut MirrorServer,
    players: *const Players,
    now: f64,
    handles: HandleTable,
    gate: ResourceGate,
}

impl GameApiContext {
    fn new(host: Arc<Host>) -> Self {
        Self {
            host,
            state: AtomicU8::new(ApiState::Unavailable as u8),
            session: std::ptr::null_mut(),
            world: std::ptr::null_mut(),
            server: std::ptr::null_mut(),
            players: std::ptr::null(),
            now: 0.0,
            handles: HandleTable::default(),
            gate: ResourceGate::new(DispatchPhase::Dispatch),
        }
    }

    fn set(
        &mut self,
        session: &mut Session,
        world: &mut World,
        server: &mut MirrorServer,
        players: &Players,
        now: f64,
    ) -> Result<(), ()> {
        if self.gate.phase() != DispatchPhase::Dispatch {
            return Err(());
        }
        self.gate
            .set_phase(DispatchPhase::OwnerCommand)
            .map_err(|_| ())?;
        self.session = session as *mut Session;
        self.world = world as *mut World;
        self.server = server as *mut MirrorServer;
        self.players = players as *const Players;
        self.now = now;
        self.state.store(ApiState::Ready as u8, Ordering::Release);
        Ok(())
    }

    fn clear(&mut self) -> Result<(), ()> {
        // Hide pointers first: even if a stray permit blocks the phase change, no later FFI call
        // can pass `check_ready` before the owner republishes a live context.
        self.state
            .store(ApiState::Unavailable as u8, Ordering::Release);
        self.session = std::ptr::null_mut();
        self.world = std::ptr::null_mut();
        self.server = std::ptr::null_mut();
        self.players = std::ptr::null();
        self.now = 0.0;
        self.gate.set_phase(DispatchPhase::Dispatch).map_err(|_| ())
    }

    /// Resource permit for one FFI operation. It rejects wrong-thread calls, wrong phases and
    /// a conflicting nested borrow before any game pointer is dereferenced.
    fn permit(&self, write: bool) -> Option<AccessPermit> {
        self.gate.try_access(if write {
            game_write_declaration()
        } else {
            game_read_declaration()
        })
    }

    /// # Safety
    /// The owner thread must have published a live `World` via `set`.
    unsafe fn world_epoch(&self) -> u64 {
        if self.world.is_null() {
            return 0;
        }
        // SAFETY: see the function contract.
        unsafe { (*self.world).lifecycle_epoch() }
    }

    fn observe_world(&mut self) {
        // SAFETY: called only after `check_ready` under the owner-thread game guard.
        let epoch = unsafe { self.world_epoch() };
        self.handles.observe_epoch(epoch);
    }
}

/// `ctx` is an opaque token, never a raw game-state pointer.
fn game_ctx(ctx: *mut ()) -> Option<Rc<RefCell<GameApiContext>>> {
    match resolve_token(ctx, TokenKind::Game)? {
        TokenContext::Game(context) => Some(context),
        TokenContext::Service(_) => None,
    }
}

fn check_ready(api: &GameApiContext) -> i32 {
    if api.host.check().is_err() || !api.host.game_state_allowed() {
        return 1;
    }
    if api.state.load(Ordering::Acquire) != ApiState::Ready as u8 {
        return 1;
    }
    0
}

unsafe extern "C" fn player_info(ctx: *mut (), handle: Handle, out: *mut PlayerInfo) -> i32 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(_guard) = enter_native_call(NativeCallKind::Game) else {
            return 1;
        };
        let Some(context) = game_ctx(ctx) else {
            return 2;
        };
        let Ok(mut api) = context.try_borrow_mut() else {
            return 1;
        };
        let rc = check_ready(&api);
        if rc != 0 {
            return rc;
        }
        let Some(_permit) = api.permit(false) else {
            return 1;
        };
        if out.is_null() {
            return 3;
        }
        let conn = handle.id as i32;
        if conn < 0 {
            return 2;
        }
        let players = &*api.players;
        let Some(ph) = players.get(conn) else {
            return 2;
        };
        let world = &*api.world;
        if world.player(conn) != Some(ph.net_id) {
            return 2;
        }
        api.observe_world();
        if api.handles.players.get(&handle.id) != Some(&(ph.net_id, handle.generation)) {
            return 2;
        }
        *out = PlayerInfo {
            connection_id: conn,
            net_id: ph.net_id,
            player_id: ph.player_id,
            exists: 1,
        };
        0
    }))
    .unwrap_or(3)
}

unsafe extern "C" fn player_get_health(ctx: *mut (), handle: Handle, out: *mut f32) -> i32 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(_guard) = enter_native_call(NativeCallKind::Game) else {
            return 1;
        };
        let Some(context) = game_ctx(ctx) else {
            return 2;
        };
        let Ok(mut api) = context.try_borrow_mut() else {
            return 1;
        };
        let rc = check_ready(&api);
        if rc != 0 {
            return rc;
        }
        let Some(_permit) = api.permit(false) else {
            return 1;
        };
        if out.is_null() {
            return 3;
        }
        let conn = handle.id as i32;
        if conn < 0 {
            return 2;
        }
        let world = &*api.world;
        let players = &*api.players;
        let Some(net_id) = world.player(conn) else {
            return 2;
        };
        if players.get(conn).map(|player| player.net_id) != Some(net_id) {
            return 2;
        }
        api.observe_world();
        if api.handles.players.get(&handle.id) != Some(&(net_id, handle.generation)) {
            return 2;
        }
        let session = &*api.session;
        let Some(stats) = session.health(conn) else {
            return 2;
        };
        *out = stats.health;
        0
    }))
    .unwrap_or(3)
}

unsafe extern "C" fn player_set_health(ctx: *mut (), handle: Handle, value: f32) -> i32 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(_guard) = enter_native_call(NativeCallKind::Game) else {
            return 1;
        };
        let Some(context) = game_ctx(ctx) else {
            return 2;
        };
        let Ok(mut api) = context.try_borrow_mut() else {
            return 1;
        };
        let rc = check_ready(&api);
        if rc != 0 {
            return rc;
        }
        let Some(_permit) = api.permit(true) else {
            return 1;
        };
        if !value.is_finite() || value < 0.0 {
            return 3;
        }
        let conn = handle.id as i32;
        if conn < 0 {
            return 2;
        }
        let world = &*api.world;
        let players = &*api.players;
        let Some(net_id) = world.player(conn) else {
            return 2;
        };
        if players.get(conn).map(|player| player.net_id) != Some(net_id) {
            return 2;
        }
        api.observe_world();
        if api.handles.players.get(&handle.id) != Some(&(net_id, handle.generation)) {
            return 2;
        }
        let session = &mut *api.session;
        let server = &mut *api.server;
        let players = &*api.players;
        let now = api.now;
        if !session.set_health(conn, value, players, server, now) {
            return 2;
        }
        0
    }))
    .unwrap_or(3)
}

unsafe extern "C" fn object_exists(ctx: *mut (), handle: Handle, out: *mut i32) -> i32 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(_guard) = enter_native_call(NativeCallKind::Game) else {
            return 1;
        };
        let Some(context) = game_ctx(ctx) else {
            return 2;
        };
        let Ok(mut api) = context.try_borrow_mut() else {
            return 1;
        };
        let rc = check_ready(&api);
        if rc != 0 {
            return rc;
        }
        let Some(_permit) = api.permit(false) else {
            return 1;
        };
        if out.is_null() {
            return 3;
        }
        let world = &*api.world;
        api.observe_world();
        *out = i32::from(
            api.handles.objects.get(&handle.id) == Some(&handle.generation)
                && world.get(handle.id).is_some(),
        );
        0
    }))
    .unwrap_or(3)
}

unsafe extern "C" fn player_handle(ctx: *mut (), connection_id: i32, out: *mut Handle) -> i32 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(_guard) = enter_native_call(NativeCallKind::Game) else {
            return 1;
        };
        let Some(context) = game_ctx(ctx) else {
            return 2;
        };
        let Ok(mut api) = context.try_borrow_mut() else {
            return 1;
        };
        let rc = check_ready(&api);
        if rc != 0 {
            return rc;
        }
        let Some(_permit) = api.permit(false) else {
            return 1;
        };
        if out.is_null() || connection_id < 0 {
            return 3;
        }
        let id = connection_id as u32;
        let world = &*api.world;
        let players = &*api.players;
        let Some(net_id) = world.player(connection_id) else {
            return 2;
        };
        if players.get(connection_id).map(|p| p.net_id) != Some(net_id) {
            return 2;
        }
        api.observe_world();
        let Some(generation) = api.handles.player(id, net_id) else {
            return 2;
        };
        *out = Handle { id, generation };
        0
    }))
    .unwrap_or(3)
}

unsafe extern "C" fn object_handle(ctx: *mut (), net_id: u32, out: *mut Handle) -> i32 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(_guard) = enter_native_call(NativeCallKind::Game) else {
            return 1;
        };
        let Some(context) = game_ctx(ctx) else {
            return 2;
        };
        let Ok(mut api) = context.try_borrow_mut() else {
            return 1;
        };
        let rc = check_ready(&api);
        if rc != 0 {
            return rc;
        }
        let Some(_permit) = api.permit(false) else {
            return 1;
        };
        if out.is_null() || net_id == 0 {
            return 3;
        }
        let world = &*api.world;
        if world.get(net_id).is_none() {
            return 2;
        }
        api.observe_world();
        let Some(generation) = api.handles.object(net_id) else {
            return 2;
        };
        *out = Handle {
            id: net_id,
            generation,
        };
        0
    }))
    .unwrap_or(3)
}

#[derive(Default)]
struct ServiceContext {
    app: GameApp,
    host: Option<Arc<Host>>,
    /// One response awaiting retry; a new operation cannot displace it.
    pending: Option<(u64, Vec<u8>, i32, Vec<u8>)>,
    last_request_id: u64,
}

const MAX_INPUT: usize = 1024 * 1024;
const MANAGED_OUTPUT_MAX: usize = 1024 * 1024;

/// Resolve the opaque token into an owner-thread context with checked reentrancy.
fn service_ctx(token: *mut ()) -> Option<Rc<RefCell<ServiceContext>>> {
    match resolve_token(token, TokenKind::Service)? {
        TokenContext::Service(context) => Some(context),
        TokenContext::Game(_) => None,
    }
}

/// Validate a native byte span. Empty spans use a dangling-but-aligned slice, never a null one.
unsafe fn input_bytes<'a>(ptr: *const u8, len: i32) -> Option<&'a [u8]> {
    if !(0..=MAX_INPUT as i32).contains(&len) {
        return None;
    }
    if len == 0 {
        return Some(&[]);
    }
    if ptr.is_null() {
        return None;
    }
    // SAFETY: the caller owns this buffer for the whole synchronous call.
    Some(unsafe { std::slice::from_raw_parts(ptr, len as usize) })
}

fn service_key(service: &str, version: u32, method: &str, args: &[u8]) -> Vec<u8> {
    let mut key = Vec::with_capacity(12 + service.len() + method.len() + args.len());
    key.extend_from_slice(&(service.len() as u32).to_le_bytes());
    key.extend_from_slice(service.as_bytes());
    key.extend_from_slice(&version.to_le_bytes());
    key.extend_from_slice(&(method.len() as u32).to_le_bytes());
    key.extend_from_slice(method.as_bytes());
    key.extend_from_slice(args);
    key
}

/// Copy a response to the managed buffer, or cache it for the retry after status 3.
#[allow(clippy::too_many_arguments)]
unsafe fn finish_service(
    ctx: &mut ServiceContext,
    request_id: u64,
    key: Vec<u8>,
    out_ptr: *mut u8,
    out_len: i32,
    out_written: *mut i32,
    bytes: &[u8],
    status: i32,
) -> i32 {
    if bytes.len() > MANAGED_OUTPUT_MAX {
        return 2;
    }
    let required = bytes.len() as i32;
    if out_len < 0 || (!bytes.is_empty() && out_ptr.is_null()) || out_len < required {
        // SAFETY: the caller checked that out_written is a live writable i32.
        unsafe { *out_written = required };
        ctx.pending = Some((request_id, key, status, bytes.to_vec()));
        return 3;
    }
    if !bytes.is_empty() {
        // SAFETY: the caller supplies a writable buffer of at least `bytes.len()` bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_ptr, bytes.len()) };
    }
    // SAFETY: the caller checked that out_written is a live writable i32.
    unsafe { *out_written = required };
    ctx.pending = None;
    status
}

/// A retry must have the same explicit ID and request bytes. Completed IDs cannot be replayed,
/// and a different operation cannot evict a response awaiting a larger buffer.
fn begin_service_request(
    ctx: &mut ServiceContext,
    request_id: u64,
    key: &[u8],
) -> Result<Option<(i32, Vec<u8>)>, ()> {
    if let Some((pending_id, pending_key, _, _)) = ctx.pending.as_ref() {
        if *pending_id != request_id || pending_key != key {
            return Err(());
        }
        let (_, _, status, bytes) = ctx.pending.take().ok_or(())?;
        return Ok(Some((status, bytes)));
    }
    if request_id == 0 || request_id <= ctx.last_request_id {
        return Err(());
    }
    ctx.last_request_id = request_id;
    Ok(None)
}

unsafe extern "C" fn service_call(
    token: *mut (),
    request_id: u64,
    service_ptr: *const u8,
    service_len: i32,
    version: u32,
    method_ptr: *const u8,
    method_len: i32,
    args_ptr: *const u8,
    args_len: i32,
    out_ptr: *mut u8,
    out_len: i32,
    out_written: *mut i32,
) -> i32 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(_guard) = enter_native_call(NativeCallKind::Service) else {
            return 2;
        };
        if out_written.is_null() || out_len < 0 || (out_len > 0 && out_ptr.is_null()) {
            return 2;
        }
        *out_written = 0;
        let Some(context) = service_ctx(token) else {
            return 2;
        };
        let Ok(mut borrowed) = context.try_borrow_mut() else {
            return 2;
        };
        let ctx = &mut *borrowed;
        if ctx
            .host
            .as_ref()
            .map(|host| host.check().is_err())
            .unwrap_or(true)
        {
            return 2;
        }
        // Empty service/method names and null non-empty spans are rejected before any mutation.
        if service_len <= 0 || method_len <= 0 || args_len < 0 {
            return 2;
        }
        let Some(service_bytes) = input_bytes(service_ptr, service_len) else {
            return 2;
        };
        let Some(method_bytes) = input_bytes(method_ptr, method_len) else {
            return 2;
        };
        let Some(args) = input_bytes(args_ptr, args_len) else {
            return 2;
        };
        let Ok(service) = std::str::from_utf8(service_bytes) else {
            return 2;
        };
        let Ok(method) = std::str::from_utf8(method_bytes) else {
            return 2;
        };
        let key = service_key(service, version, method, args);

        match begin_service_request(ctx, request_id, &key) {
            Ok(Some((status, bytes))) => {
                return finish_service(
                    ctx,
                    request_id,
                    key,
                    out_ptr,
                    out_len,
                    out_written,
                    &bytes,
                    status,
                );
            }
            Ok(None) => {}
            Err(()) => return 2,
        }

        match ctx.app.call(service, version, method, args) {
            Ok(bytes) => finish_service(
                ctx,
                request_id,
                key,
                out_ptr,
                out_len,
                out_written,
                &bytes,
                0,
            ),
            Err(error) if error.code == "not_found" => {
                let Some(host) = ctx.host.as_ref() else {
                    return 2;
                };
                let mut buffer = vec![0u8; MANAGED_OUTPUT_MAX];
                let mut written = 0i32;
                // SAFETY: the managed host validates its inputs and catches exceptions.
                let status = host.call_managed_service(
                    service_ptr,
                    service_len,
                    version,
                    method_ptr,
                    method_len,
                    args_ptr,
                    args_len,
                    buffer.as_mut_ptr(),
                    buffer.len() as i32,
                    &mut written,
                );
                let len = (written.max(0) as usize).min(buffer.len());
                if status == 0 || status == 1 {
                    finish_service(
                        ctx,
                        request_id,
                        key,
                        out_ptr,
                        out_len,
                        out_written,
                        &buffer[..len],
                        status,
                    )
                } else {
                    // A response larger than the managed cap cannot be retried by the SDK.
                    *out_written = written;
                    status
                }
            }
            Err(error) => {
                let mut out = abi::Writer::default();
                let _ = out.string(&error.code);
                let _ = out.string(&error.message);
                let bytes = out.into_bytes();
                finish_service(
                    ctx,
                    request_id,
                    key,
                    out_ptr,
                    out_len,
                    out_written,
                    &bytes,
                    1,
                )
            }
        }
    }))
    .unwrap_or(2)
}

unsafe extern "C" fn service_drain(
    token: *mut (),
    request_id: u64,
    out_ptr: *mut u8,
    out_len: i32,
    out_written: *mut i32,
) -> i32 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(_guard) = enter_native_call(NativeCallKind::Service) else {
            return 2;
        };
        if out_written.is_null() || out_len < 0 || (out_len > 0 && out_ptr.is_null()) {
            return 2;
        }
        *out_written = 0;
        let Some(context) = service_ctx(token) else {
            return 2;
        };
        let Ok(mut borrowed) = context.try_borrow_mut() else {
            return 2;
        };
        let ctx = &mut *borrowed;
        if ctx
            .host
            .as_ref()
            .map(|host| host.check().is_err())
            .unwrap_or(true)
        {
            return 2;
        }
        drain_service_events(ctx, request_id, out_ptr, out_len, out_written)
    }))
    .unwrap_or(2)
}

unsafe fn drain_service_events(
    ctx: &mut ServiceContext,
    request_id: u64,
    out_ptr: *mut u8,
    out_len: i32,
    out_written: *mut i32,
) -> i32 {
    let key = Vec::new();
    match begin_service_request(ctx, request_id, &key) {
        Ok(Some((status, bytes))) => {
            return unsafe {
                finish_service(
                    ctx,
                    request_id,
                    key,
                    out_ptr,
                    out_len,
                    out_written,
                    &bytes,
                    status,
                )
            };
        }
        Ok(None) => {}
        Err(()) => return 2,
    }
    let events = ctx.app.drain_events();
    let dropped = ctx.app.take_dropped_events();
    if dropped != 0 {
        crate::log(format!("SLForge dropped {dropped} service events"));
    }
    let mut out = abi::Writer::default();
    out.u32(events.len() as u32);
    for event in events {
        let _ = out.string(&event.service);
        out.u32(event.version);
        let _ = out.string(&event.name);
        out.u32(event.payload.len() as u32);
        out.bytes_mut_extend(&event.payload);
    }
    let bytes = out.into_bytes();
    unsafe {
        finish_service(
            ctx,
            request_id,
            key,
            out_ptr,
            out_len,
            out_written,
            &bytes,
            0,
        )
    }
}

pub struct Runtime {
    host: Option<Arc<Host>>,
    plugin_roots: Vec<PathBuf>,
    service_ctx: Option<Rc<RefCell<ServiceContext>>>,
    game_api: Option<Rc<RefCell<GameApiContext>>>,
    shutdown: bool,
}

impl Runtime {
    pub fn start(
        settings: &SlForgeSettings,
        scopes: Vec<ManagedScope>,
        server: &mut MirrorServer,
    ) -> Option<Self> {
        if !settings.enabled {
            return None;
        }
        if !claim_runtime() {
            crate::log("SLForge disabled: a runtime is already active");
            return None;
        }
        let mut app = GameApp::default();
        if let Err(error) = slforge_modules::register_builtin_modules(&mut app) {
            crate::log(format!("SLForge disabled: {error}"));
            release_runtime();
            return None;
        }
        let service_ctx = Rc::new(RefCell::new(ServiceContext {
            app,
            host: None,
            pending: None,
            last_request_id: 0,
        }));
        let service_token = match issue_token(TokenContext::Service(Rc::clone(&service_ctx))) {
            Ok(token) => token,
            Err(error) => {
                crate::log(format!("SLForge disabled: {error}"));
                release_runtime();
                return None;
            }
        };
        let dispatch = Some((
            service_call as ServiceCallFn,
            service_drain as ServiceDrainFn,
            service_token,
        ));
        let host = match (|| -> Result<Arc<Host>, String> {
            let nethost = settings
                .nethost
                .canonicalize()
                .map_err(|e| format!("nethost: {e}"))?;
            let assembly = settings
                .host
                .canonicalize()
                .map_err(|e| format!("managed assembly: {e}"))?;
            let config = assembly.with_file_name("SLForge.InProcess.runtimeconfig.json");
            unsafe { Host::start(&nethost, &assembly, &config, dispatch, None) }
        })() {
            Ok(host) => host,
            Err(error) => {
                crate::log(format!("SLForge disabled: {error}"));
                invalidate_tokens();
                release_runtime();
                return None;
            }
        };
        service_ctx.borrow_mut().host = Some(Arc::clone(&host));
        let game_api = Rc::new(RefCell::new(GameApiContext::new(Arc::clone(&host))));
        let game_token = match issue_token(TokenContext::Game(Rc::clone(&game_api))) {
            Ok(token) => token,
            Err(error) => {
                crate::log(format!("SLForge disabled: {error}"));
                invalidate_tokens();
                let _ = host.shutdown();
                release_runtime();
                return None;
            }
        };
        let api = GameApi {
            ctx: game_token,
            player_info,
            player_get_health,
            player_set_health,
            object_exists,
            player_handle,
            object_handle,
        };
        if let Err(error) = host.set_game_api(api) {
            crate::log(format!("SLForge disabled: {error}"));
            invalidate_tokens();
            let _ = host.shutdown();
            release_runtime();
            return None;
        }
        if let Err(error) = attach(server.plugin_events(), &host) {
            crate::log(format!("SLForge disabled: {error}"));
            invalidate_tokens();
            if let Err(error) = host.shutdown() {
                crate::log(format!("SLForge shutdown: {error}"));
            }
            release_runtime();
            return None;
        }
        let scopes_result = serde_json::to_string(&scopes)
            .map_err(|error| error.to_string())
            .and_then(|layout| host.command(5, &layout));
        let plugin_roots: Vec<_> = scopes.into_iter().map(|scope| scope.plugins).collect();
        if let Err(error) = scopes_result {
            crate::log(format!(
                "SLForge scoped loading unavailable: {error}; using legacy loading"
            ));
            for root in &plugin_roots {
                load_plugins(&host, root);
            }
        }
        Some(Self {
            host: Some(host),
            plugin_roots,
            service_ctx: Some(service_ctx),
            game_api: Some(game_api),
            shutdown: false,
        })
    }

    /// Idempotent after success. If the managed host refuses to stop, tokens and the runtime
    /// claim stay live so a retry can still clean up; only game pointers are hidden immediately.
    pub fn shutdown(&mut self) {
        if self.shutdown {
            return;
        }
        // Hide authoritative pointers before calling into managed code, but keep the contexts
        // alive until `Host::shutdown` has actually succeeded.
        if let Some(game_api) = self.game_api.as_ref()
            && let Ok(mut game_api) = game_api.try_borrow_mut()
        {
            let _ = game_api.clear();
        }
        let Some(host) = self.host.as_ref() else {
            self.shutdown = true;
            invalidate_tokens();
            release_runtime();
            return;
        };
        if let Err(error) = host.shutdown() {
            crate::log(format!("SLForge shutdown: {error}"));
            return;
        }
        self.shutdown = true;
        self.game_api = None;
        invalidate_tokens();
        // Dropping these ends every borrow of game state and releases the managed host graph.
        self.service_ctx = None;
        self.host = None;
        release_runtime();
    }

    /// Drain per-plugin call costs for the adaptive scheduler. No game state is exposed here.
    pub fn take_cost_snapshot(&self) -> Vec<slforge_inprocess::cost::CostSnapshot> {
        self.host
            .as_ref()
            .map(|host| host.take_cost_snapshot())
            .unwrap_or_default()
    }

    pub fn command(&self, command: &str) -> bool {
        let mut words = command.split_whitespace();
        if words.next() != Some("slforge") {
            return false;
        }
        if self.shutdown {
            crate::log("SLForge: runtime is shut down");
            return true;
        }
        let request = match (words.next(), words.next(), words.next()) {
            (Some("costs"), None, None) => {
                let costs = self.take_cost_snapshot();
                if costs.is_empty() {
                    crate::log("SLForge cost attribution is empty or unavailable");
                }
                for sample in costs {
                    crate::log(format!(
                        "SLForge cost {}/{}: calls={} total_ns={} max_ns={} rejected={} dropped={}",
                        sample.plugin_id,
                        sample.operation,
                        sample.calls,
                        sample.total_ns,
                        sample.max_ns,
                        sample.rejections,
                        sample.dropped_records
                    ));
                }
                return true;
            }
            (Some("list"), None, None) => Ok((4, ".".to_string())),
            (Some("reload"), Some(id), None) => module_id(id).map(|id| (3, id.to_string())),
            (Some("unload"), Some(id), None) => module_id(id).map(|id| (2, id.to_string())),
            (Some("load"), Some(name), None) => self
                .plugin_roots
                .iter()
                .find(|root| root.join(name).join("plugin.json").is_file())
                .ok_or_else(|| "plugin directory does not exist".to_string())
                .and_then(|root| plugin_directory(root, name))
                .and_then(|path| {
                    path.to_str()
                        .map(|s| (1, s.to_string()))
                        .ok_or("plugin path is not UTF-8".into())
                }),
            _ => Err(
                "Usage: slforge list | costs | load <directory> | reload <id> | unload <id>".into(),
            ),
        };
        let result = self
            .host
            .as_ref()
            .ok_or_else(|| "runtime is shut down".to_string())
            .and_then(|host| request.and_then(|(operation, arg)| host.command(operation, &arg)));
        match result {
            Ok(()) => crate::log("SLForge command succeeded"),
            Err(error) => crate::log(format!("SLForge: {error}")),
        }
        true
    }

    /// Game state is published only for this direct console command, never while the
    /// server's event bus or a gameplay system is borrowed for event dispatch.
    pub fn command_with_game_api(
        &mut self,
        command: &str,
        session: &mut Session,
        world: &mut World,
        server: &mut MirrorServer,
        players: &Players,
        now: f64,
    ) -> bool {
        let mut published = false;
        if let Some(game_api) = self.game_api.as_ref()
            && let Ok(mut game_api) = game_api.try_borrow_mut()
        {
            published = game_api.set(session, world, server, players, now).is_ok();
        }
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.command(command)));
        if published
            && let Some(game_api) = self.game_api.as_ref()
            && let Ok(mut game_api) = game_api.try_borrow_mut()
        {
            let _ = game_api.clear();
        }
        match result {
            Ok(handled) => handled,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }
    pub fn note_player_added(&mut self, conn: i32) {
        if let Some(api) = self.game_api.as_ref() {
            api.borrow_mut().handles.players.remove(&(conn as u32));
        }
    }
    pub fn note_player_removed(&mut self, conn: i32) {
        if let Some(game_api) = self.game_api.as_ref() {
            game_api.borrow_mut().handles.players.remove(&(conn as u32));
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn module_id(id: &str) -> Result<&str, String> {
    if !is_valid_plugin_id(id) {
        return Err("module ID must be a non-empty single token".into());
    }
    Ok(id)
}

fn load_plugins(host: &Host, root: &Path) {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) => {
            crate::log(format!(
                "SLForge plugin directory {}: {error}",
                root.display()
            ));
            return;
        }
    };
    let mut paths: Vec<_> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().join("plugin.json").is_file())
        .map(|entry| entry.file_name())
        .collect();
    paths.sort();
    for name in paths {
        let result = name
            .to_str()
            .ok_or_else(|| "plugin name is not UTF-8".into())
            .and_then(|name| plugin_directory(root, name))
            .and_then(|path| {
                let path = path.to_str().ok_or("plugin path is not UTF-8")?;
                host.command(1, path)
            });
        let path = root.join(name);
        match result {
            Ok(()) => crate::log(format!("SLForge loaded {}", path.display())),
            Err(error) => crate::log(format!(
                "SLForge failed to load {}: {error}",
                path.display()
            )),
        }
    }
}

fn plugin_directory(root: &Path, name: &str) -> Result<PathBuf, String> {
    let mut parts = Path::new(name).components();
    if !matches!(parts.next(), Some(Component::Normal(_))) || parts.next().is_some() {
        return Err("plugin directory must be a single name".into());
    }
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let path = root.join(name).canonicalize().map_err(|e| e.to_string())?;
    if path.parent() != Some(root.as_path()) || !path.join("plugin.json").is_file() {
        return Err("plugin directory must be a direct child with plugin.json".into());
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use slforge_inprocess::resources::ResourceSet;

    // Both tests below mutate the process-wide runtime claim and token table.
    static TEST_RUNTIME_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn handles_do_not_recur_on_reconnect_epoch_wrap_or_runtime_restart() {
        let mut handles = HandleTable::default();
        handles.observe_epoch(0);
        let player = handles.player(7, 42).unwrap();
        let object = handles.object(42).unwrap();
        assert_eq!(handles.player(7, 42), Some(player));
        let replacement = handles.player(7, 43).unwrap();
        assert_ne!(player, replacement);
        handles.observe_epoch(1u64 << 32);
        assert!(handles.players.is_empty());
        assert!(handles.objects.is_empty());
        assert_ne!(handles.player(7, 42), Some(player));
        assert_ne!(handles.object(42), Some(object));
        let mut restarted = HandleTable::default();
        restarted.observe_epoch(0);
        assert_ne!(restarted.player(7, 42), Some(player));
        assert_ne!(restarted.object(42), Some(object));
    }

    #[test]
    fn console_plugin_ids_use_the_shared_validation_rule() {
        assert_eq!(module_id("fixture"), Ok("fixture"));
        assert!(module_id("a b").is_err());
        assert!(module_id("..").is_err());
        assert!(module_id("a/b").is_err());
    }

    #[test]
    fn game_api_is_owner_command_only_and_conflicts_are_rejected() {
        let read = game_read_declaration();
        let write = game_write_declaration();
        assert_eq!(read.phase, DispatchPhase::OwnerCommand);
        assert_eq!(write.phase, DispatchPhase::OwnerCommand);
        assert_eq!(
            read.reads,
            ResourceSet::new(&[
                ResourceId::Session,
                ResourceId::World,
                ResourceId::Players,
                ResourceId::MirrorServer,
            ])
        );
        assert!(read.writes.is_empty());
        assert_eq!(
            write.reads,
            ResourceSet::new(&[ResourceId::World, ResourceId::Players])
        );
        assert_eq!(
            write.writes,
            ResourceSet::new(&[ResourceId::Session, ResourceId::MirrorServer])
        );
        let dispatch = ResourceGate::new(DispatchPhase::Dispatch);
        assert!(dispatch.try_access(read).is_none());
        assert!(dispatch.try_access(write).is_none());
        let gate = ResourceGate::new(DispatchPhase::OwnerCommand);
        let first = gate.try_access(read).expect("owner read");
        assert!(
            gate.try_access(write).is_none(),
            "write conflicts with read"
        );
        assert!(
            gate.try_access(read).is_some(),
            "shared reads are compatible"
        );
        drop(first);
        assert!(gate.try_access(write).is_some(), "borrow released");
    }

    #[test]
    fn runtime_can_restart_repeatedly_without_retaining_hosts_or_tokens() {
        let _test_guard = TEST_RUNTIME_LOCK.lock().unwrap();
        let (Some(dir), Some(nethost)) = (
            std::env::var_os("SLFORGE_INPROCESS_DIR"),
            std::env::var_os("SLFORGE_NETHOST"),
        ) else {
            eprintln!("skipped: configure the managed fixture");
            return;
        };
        let dir = PathBuf::from(dir);
        let plugin_dir = std::env::temp_dir().join(format!("slforge-empty-{}", std::process::id()));
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let settings = SlForgeSettings {
            enabled: true,
            host: dir.join("SLForge.InProcess.dll"),
            nethost: nethost.into(),
            plugins: plugin_dir.clone(),
        };
        let mut server = MirrorServer::new(Default::default());
        for _ in 0..20 {
            let mut runtime =
                Runtime::start(&settings, Vec::new(), &mut server).expect("runtime starts");
            assert!(Runtime::start(&settings, Vec::new(), &mut server).is_none());
            let weak = Arc::downgrade(runtime.host.as_ref().unwrap());
            let token = TOKENS.with(|entries| entries.borrow()[0].id);
            runtime.shutdown();
            runtime.shutdown();
            assert!(weak.upgrade().is_none());
            assert!(
                resolve_token(std::ptr::without_provenance_mut(token), TokenKind::Service)
                    .is_none()
            );
            assert_eq!(
                server
                    .plugin_events()
                    .dispatch(&mut sl_plugin_api::ConnectionOpened { connection_id: 1 }),
                0
            );
        }
        std::fs::remove_dir(plugin_dir).unwrap();
    }

    #[test]
    fn native_callbacks_reject_foreign_threads_and_same_context_reentry() {
        let _test_guard = TEST_RUNTIME_LOCK.lock().unwrap();
        assert!(claim_runtime());
        let guard = enter_native_call(NativeCallKind::Service).expect("owner enters");
        assert!(enter_native_call(NativeCallKind::Service).is_none());
        assert!(
            std::thread::spawn(|| enter_native_call(NativeCallKind::Service).is_none())
                .join()
                .unwrap()
        );
        drop(guard);
        assert!(enter_native_call(NativeCallKind::Service).is_some());
        let unwind = std::panic::catch_unwind(|| {
            let _guard = enter_native_call(NativeCallKind::Game).unwrap();
            panic!("fixture unwind");
        });
        assert!(unwind.is_err());
        assert!(enter_native_call(NativeCallKind::Game).is_some());
        release_runtime();
    }

    #[test]
    fn drain_retry_preserves_response_and_new_events_for_the_next_request() {
        let mut app = GameApp::default();
        slforge_modules::register_builtin_modules(&mut app).unwrap();
        app.service_mut::<slforge_modules::CounterService>("slforge.example.counter")
            .unwrap()
            .increment(1)
            .unwrap();
        let mut ctx = ServiceContext {
            app,
            ..ServiceContext::default()
        };
        let mut written = 0;
        let mut small = [0u8; 1];
        assert_eq!(
            unsafe { drain_service_events(&mut ctx, 1, small.as_mut_ptr(), 1, &mut written) },
            3
        );
        let required = written;
        ctx.app
            .service_mut::<slforge_modules::CounterService>("slforge.example.counter")
            .unwrap()
            .increment(1)
            .unwrap();
        assert_eq!(
            unsafe { drain_service_events(&mut ctx, 2, small.as_mut_ptr(), 1, &mut written) },
            2
        );
        assert_eq!(
            unsafe { drain_service_events(&mut ctx, 1, small.as_mut_ptr(), 1, &mut written) },
            3
        );
        assert_eq!(written, required);
        let mut bytes = vec![0; required as usize];
        assert_eq!(
            unsafe {
                drain_service_events(&mut ctx, 1, bytes.as_mut_ptr(), required, &mut written)
            },
            0
        );
        assert_eq!(u32::from_le_bytes(bytes[..4].try_into().unwrap()), 1);
        assert_eq!(
            unsafe {
                drain_service_events(&mut ctx, 1, bytes.as_mut_ptr(), required, &mut written)
            },
            2
        );
        assert_eq!(
            unsafe {
                drain_service_events(&mut ctx, 2, bytes.as_mut_ptr(), required, &mut written)
            },
            0
        );
        assert_eq!(u32::from_le_bytes(bytes[..4].try_into().unwrap()), 1);
        assert!(ctx.pending.is_none());
    }

    #[test]
    fn pending_service_response_cannot_be_replayed_or_replaced() {
        let mut ctx = ServiceContext::default();
        let key = service_key("s", 1, "m", b"args");
        assert!(matches!(begin_service_request(&mut ctx, 1, &key), Ok(None)));
        let mut written = 0;
        let mut buffer = [0u8; 1];
        assert_eq!(
            unsafe {
                finish_service(
                    &mut ctx,
                    1,
                    key.clone(),
                    buffer.as_mut_ptr(),
                    1,
                    &mut written,
                    b"abc",
                    0,
                )
            },
            3
        );
        assert!(begin_service_request(&mut ctx, 2, &key).is_err());
        assert!(begin_service_request(&mut ctx, 1, b"different").is_err());
        let (status, bytes) = begin_service_request(&mut ctx, 1, &key).unwrap().unwrap();
        assert_eq!(status, 0);
        assert_eq!(bytes, b"abc");
        let mut output = [0u8; 3];
        assert_eq!(
            unsafe {
                finish_service(
                    &mut ctx,
                    1,
                    key.clone(),
                    output.as_mut_ptr(),
                    3,
                    &mut written,
                    &bytes,
                    status,
                )
            },
            0
        );
        assert!(begin_service_request(&mut ctx, 1, &key).is_err());
        assert!(matches!(begin_service_request(&mut ctx, 2, &key), Ok(None)));
    }
    #[test]
    fn plugin_load_rejects_paths_instead_of_single_directory_names() {
        let root = Path::new(".");
        assert!(plugin_directory(root, "..").is_err());
        assert!(plugin_directory(root, "a/b").is_err());
        assert!(plugin_directory(root, "").is_err());
    }

    #[test]
    fn token_registry_rejects_unknown_addresses() {
        assert!(resolve_token(std::ptr::null_mut(), TokenKind::Game).is_none());
        let bogus = std::ptr::dangling_mut::<()>();
        assert!(resolve_token(bogus, TokenKind::Service).is_none());
        let context = Rc::new(RefCell::new(ServiceContext::default()));
        let weak = Rc::downgrade(&context);
        let token = issue_token(TokenContext::Service(Rc::clone(&context))).expect("token");
        let Some(TokenContext::Service(resolved)) = resolve_token(token, TokenKind::Service) else {
            panic!("service token did not resolve");
        };
        let borrow = context.borrow_mut();
        assert!(resolved.try_borrow_mut().is_err());
        drop(borrow);
        drop(resolved);
        assert!(resolve_token(token, TokenKind::Game).is_none());
        invalidate_tokens();
        assert!(resolve_token(token, TokenKind::Service).is_none());
        for _ in 0..32 {
            let next = issue_token(TokenContext::Service(Rc::clone(&context)))
                .expect("runtime restart token");
            assert_ne!(next, token);
            invalidate_tokens();
            assert!(resolve_token(next, TokenKind::Service).is_none());
        }
        drop(context);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn native_input_spans_are_checked() {
        assert!(unsafe { input_bytes(std::ptr::null(), 0) }.is_some());
        assert!(unsafe { input_bytes(std::ptr::null(), 1) }.is_none());
        assert!(unsafe { input_bytes(std::ptr::null(), -1) }.is_none());
        let bytes = [1u8, 2];
        assert_eq!(unsafe { input_bytes(bytes.as_ptr(), 2) }, Some(&bytes[..]));
    }

    #[test]
    fn insufficient_response_is_cached_instead_of_reapplying_the_mutation() {
        let mut ctx = ServiceContext {
            app: GameApp::default(),
            host: None,
            pending: None,
            last_request_id: 1,
        };
        let key = service_key("s", 1, "m", &[]);
        let mut written = 0i32;
        let mut small = [0u8; 2];
        let status = unsafe {
            finish_service(
                &mut ctx,
                1,
                key.clone(),
                small.as_mut_ptr(),
                small.len() as i32,
                &mut written,
                b"abc",
                0,
            )
        };
        assert_eq!(status, 3);
        assert_eq!(written, 3);
        assert!(ctx.pending.is_some());
        let mut exact = [0u8; 3];
        let status = unsafe {
            finish_service(
                &mut ctx,
                1,
                key,
                exact.as_mut_ptr(),
                exact.len() as i32,
                &mut written,
                b"abc",
                0,
            )
        };
        assert_eq!(status, 0);
        assert_eq!(&exact, b"abc");
        assert!(ctx.pending.is_none());
    }
}
