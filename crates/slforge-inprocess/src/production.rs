//! Direct synchronous managed plugin dispatch. Game state is never passed across this ABI.
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread::ThreadId;

use netcorehost::{hostfxr::ManagedFunction, pdcstr};
use sl_plugin_api::{
    BeforeDamage, Cancellable, ConnectionClosed, ConnectionOpened, ConnectionOpening, EventBus,
    PlayerAdded, PlayerJoined, PlayerLeaving, RegistrationExhausted,
};

use crate::cost::{self, CostRegistry, CostSnapshot};
use crate::{MANAGED_ABI_VERSION, Version, managed_loader};

#[repr(C)]
struct NativeDamage {
    victim: i32,
    attacker: i32,
    has_attacker: i32,
    cancelled: i32,
    damage: f64,
}

#[repr(C)]
struct NativeConnectionOpening {
    connection_id: i32,
    cancelled: i32,
}

type Start = unsafe extern "C" fn() -> i32;
type ManagedStart = unsafe extern "system" fn() -> i32;
type Command = unsafe extern "C" fn(i32, *const u8, i32) -> i32;
type ManagedCommand = unsafe extern "system" fn(i32, *const u8, i32) -> i32;
type Player = unsafe extern "C" fn(i32, i32, u32, i32) -> i32;
type ManagedPlayer = unsafe extern "system" fn(i32, i32, u32, i32) -> i32;
type Connection = unsafe extern "C" fn(i32, i32) -> i32;
type ManagedConnection = unsafe extern "system" fn(i32, i32) -> i32;
type ConnectionOpeningFn = unsafe extern "C" fn(*mut NativeConnectionOpening) -> i32;
type ManagedConnectionOpening = unsafe extern "system" fn(*mut NativeConnectionOpening) -> i32;
type Damage = unsafe extern "C" fn(*mut NativeDamage) -> i32;
type ManagedDamage = unsafe extern "system" fn(*mut NativeDamage) -> i32;
type SetDispatch = unsafe extern "C" fn(*const (), *const (), *const ()) -> i32;
type SetGameApiFn = unsafe extern "C" fn(*const GameApi) -> i32;
type ManagedSetGameApi = unsafe extern "system" fn(*const GameApi) -> i32;

/// Opaque token plus a native function pointer; managed code never receives a Rust data pointer.
pub type CostSinkFn = unsafe extern "C" fn(usize, *const u8, i32, *const u8, i32, u64);
type SetCostSink = unsafe extern "C" fn(usize, CostSinkFn) -> i32;
type ManagedSetCostSink = unsafe extern "system" fn(usize, CostSinkFn) -> i32;

extern "C" fn no_cost_sink(
    _token: usize,
    _plugin: *const u8,
    _plugin_len: i32,
    _operation: *const u8,
    _operation_len: i32,
    _elapsed_ns: u64,
) {
}

pub type ServiceCallFn = unsafe extern "C" fn(
    *mut (),
    u64,
    *const u8,
    i32,
    u32,
    *const u8,
    i32,
    *const u8,
    i32,
    *mut u8,
    i32,
    *mut i32,
) -> i32;

pub type ServiceDrainFn = unsafe extern "C" fn(*mut (), u64, *mut u8, i32, *mut i32) -> i32;

#[repr(C)]
pub struct ManagedServiceCallArgs {
    pub service_ptr: *const u8,
    pub service_len: i32,
    pub version: u32,
    pub method_ptr: *const u8,
    pub method_len: i32,
    pub args_ptr: *const u8,
    pub args_len: i32,
    pub out_ptr: *mut u8,
    pub out_len: i32,
    pub out_written: *mut i32,
}

type ManagedManagedServiceCall = unsafe extern "system" fn(*mut ManagedServiceCallArgs) -> i32;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Handle {
    pub id: u32,
    pub generation: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PlayerInfo {
    pub connection_id: i32,
    pub net_id: u32,
    pub player_id: i32,
    pub exists: i32,
}

pub type GamePlayerInfoFn = unsafe extern "C" fn(*mut (), Handle, *mut PlayerInfo) -> i32;
pub type GamePlayerHealthFn = unsafe extern "C" fn(*mut (), Handle, *mut f32) -> i32;
pub type GamePlayerSetHealthFn = unsafe extern "C" fn(*mut (), Handle, f32) -> i32;
pub type GameObjectExistsFn = unsafe extern "C" fn(*mut (), Handle, *mut i32) -> i32;
pub type GamePlayerHandleFn = unsafe extern "C" fn(*mut (), i32, *mut Handle) -> i32;
pub type GameObjectHandleFn = unsafe extern "C" fn(*mut (), u32, *mut Handle) -> i32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GameApi {
    pub ctx: *mut (),
    pub player_info: GamePlayerInfoFn,
    pub player_get_health: GamePlayerHealthFn,
    pub player_set_health: GamePlayerSetHealthFn,
    pub object_exists: GameObjectExistsFn,
    pub player_handle: GamePlayerHandleFn,
    pub object_handle: GameObjectHandleFn,
}

const MAX_CALL_DEPTH: u8 = 8;

/// Decrements the managed-callback depth even when managed code throws or Rust returns early.
struct CallbackGuard<'a>(&'a std::sync::atomic::AtomicU8);
impl Drop for CallbackGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

/// Direct managed callbacks. Calls from any thread other than the owner are rejected.
pub struct Host {
    owner: ThreadId,
    active: AtomicBool,
    depth: std::sync::atomic::AtomicU8,
    subscription_lifetime: Mutex<Option<Arc<()>>>,
    command: ManagedFunction<ManagedCommand>,
    player: ManagedFunction<ManagedPlayer>,
    connection: ManagedFunction<ManagedConnection>,
    connection_opening: ManagedFunction<ManagedConnectionOpening>,
    damage: ManagedFunction<ManagedDamage>,
    set_game_api: ManagedFunction<ManagedSetGameApi>,
    stop: ManagedFunction<ManagedStart>,
    managed_service_call: ManagedFunction<ManagedManagedServiceCall>,
    set_cost_sink: Option<ManagedFunction<ManagedSetCostSink>>,
    cost_sink_token: usize,
    costs: Arc<CostRegistry>,
}

impl Host {
    /// Initialize the managed plugin host in the calling process.
    ///
    /// # Safety
    /// Paths must identify the genuine nethost library and this project's matching managed
    /// assembly. An incompatible or malicious binary can violate the ABI and memory safety.
    /// `service_call`, when provided, must remain valid for the host lifetime.
    pub unsafe fn start(
        nethost: &Path,
        assembly: &Path,
        config: &Path,
        service_call: Option<(ServiceCallFn, ServiceDrainFn, *mut ())>,
        game_api: Option<GameApi>,
    ) -> Result<Arc<Self>, String> {
        let loader = managed_loader(nethost, assembly, config)?;
        let name = pdcstr!("SLForge.InProcess.EntryPoint, SLForge.InProcess");
        let version = loader
            .get_function_with_unmanaged_callers_only::<Version>(name, pdcstr!("AbiVersion"))
            .map_err(|e| e.to_string())?;
        // SAFETY: guaranteed by the caller's assembly contract.
        if unsafe { version() } != MANAGED_ABI_VERSION {
            return Err("unsupported managed ABI version".into());
        }
        let start = loader
            .get_function_with_unmanaged_callers_only::<Start>(name, pdcstr!("StartHost"))
            .map_err(|e| e.to_string())?;
        let command = loader
            .get_function_with_unmanaged_callers_only::<Command>(name, pdcstr!("HostCommand"))
            .map_err(|e| e.to_string())?;
        let player = loader
            .get_function_with_unmanaged_callers_only::<Player>(name, pdcstr!("HostPlayer"))
            .map_err(|e| e.to_string())?;
        let connection = loader
            .get_function_with_unmanaged_callers_only::<Connection>(name, pdcstr!("HostConnection"))
            .map_err(|e| e.to_string())?;
        let connection_opening = loader
            .get_function_with_unmanaged_callers_only::<ConnectionOpeningFn>(
                name,
                pdcstr!("HostConnectionOpening"),
            )
            .map_err(|e| e.to_string())?;
        let damage = loader
            .get_function_with_unmanaged_callers_only::<Damage>(name, pdcstr!("HostDamage"))
            .map_err(|e| e.to_string())?;
        let stop = loader
            .get_function_with_unmanaged_callers_only::<Start>(name, pdcstr!("StopHost"))
            .map_err(|e| e.to_string())?;
        let set_dispatch = loader
            .get_function_with_unmanaged_callers_only::<SetDispatch>(
                name,
                pdcstr!("SetServiceDispatch"),
            )
            .map_err(|e| e.to_string())?;
        let set_game_api = loader
            .get_function_with_unmanaged_callers_only::<SetGameApiFn>(name, pdcstr!("SetGameApi"))
            .map_err(|e| e.to_string())?;
        let managed_service_call = loader
            .get_function_with_unmanaged_callers_only::<ManagedManagedServiceCall>(
                name,
                pdcstr!("ManagedServiceCall"),
            )
            .map_err(|e| e.to_string())?;
        // The cost sink is an optional, additive entry point: an older managed assembly with ABI
        // version 2 still starts, it simply has no per-plugin attribution.
        let set_cost_sink = loader
            .get_function_with_unmanaged_callers_only::<SetCostSink>(
                name,
                pdcstr!("SetCallCostSink"),
            )
            .ok();
        let costs = Arc::new(CostRegistry::default());
        let cost_sink_token = cost::issue_sink(Arc::clone(&costs))?;
        // SAFETY: managed code exposes the declared signature and contains exceptions.
        let status = unsafe { start() };
        if status != 0 {
            cost::release_sink(cost_sink_token);
            return Err(format!("managed host start failed: {status}"));
        }
        if let Some(setter) = &set_cost_sink {
            // SAFETY: the token resolves to an Arc owned by this Host; the managed host only
            // returns the token and short-lived UTF-8 spans in `cost::record_cost`.
            let status = unsafe { (setter)(cost_sink_token, cost::record_cost as CostSinkFn) };
            if status != 0 {
                let stop_status = unsafe { stop() };
                cost::release_sink(cost_sink_token);
                return Err(format!(
                    "managed cost sink setup failed: {status}; cleanup: {stop_status}"
                ));
            }
        }
        if let Some((call, drain, ctx)) = service_call {
            // SAFETY: caller guarantees the function pointer and context remain valid.
            let status =
                unsafe { (set_dispatch)(call as *const (), drain as *const (), ctx as *const ()) };
            if status != 0 {
                let stop_status = unsafe { stop() };
                cost::release_sink(cost_sink_token);
                return Err(format!(
                    "managed service dispatch setup failed: {status}; cleanup: {stop_status}"
                ));
            }
        }
        if let Some(api) = game_api {
            let status = unsafe { (set_game_api)(&api as *const GameApi) };
            if status != 0 {
                let stop_status = unsafe { stop() };
                cost::release_sink(cost_sink_token);
                return Err(format!(
                    "managed game API setup failed: {status}; cleanup: {stop_status}"
                ));
            }
        }
        Ok(Arc::new(Self {
            owner: std::thread::current().id(),
            active: AtomicBool::new(true),
            depth: std::sync::atomic::AtomicU8::new(0),
            subscription_lifetime: Mutex::new(Some(Arc::new(()))),
            command,
            player,
            connection,
            connection_opening,
            damage,
            set_game_api,
            stop,
            managed_service_call,
            set_cost_sink,
            cost_sink_token,
            costs,
        }))
    }

    /// Whether the managed host is still accepting callbacks. Event subscriptions consult this
    /// so a stopped `Host` held by another `Arc` is skipped without entering the CLR.
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    /// Lifetime token for event subscriptions. Dropping the host's strong token on shutdown
    /// expires every installed scoped handler, even while another `Arc<Host>` still exists.
    fn subscription_lifetime(&self) -> Weak<()> {
        self.subscription_lifetime
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .map(Arc::downgrade)
            .unwrap_or_default()
    }

    pub fn check(&self) -> Result<(), String> {
        if !self.is_active() {
            return Err("managed host stopped".into());
        }
        if self.owner != std::thread::current().id() {
            return Err("managed host called from the wrong thread".into());
        }
        Ok(())
    }

    /// Enter a managed callback. Reentrancy is bounded and never leaves game-state FFI enabled.
    fn enter_callback(&self) -> Result<CallbackGuard<'_>, String> {
        self.check()?;
        self.depth
            .try_update(Ordering::AcqRel, Ordering::Acquire, |depth| {
                (depth < MAX_CALL_DEPTH).then_some(depth + 1)
            })
            .map_err(|_| "SLForge nested callback limit exceeded".to_string())?;
        Ok(CallbackGuard(&self.depth))
    }

    /// Commands: 1 load directory, 2 unload ID, 3 reload ID.
    pub fn command(&self, command: i32, text: &str) -> Result<(), String> {
        let _guard = self.enter_callback()?;
        let size = i32::try_from(text.len()).map_err(|e| e.to_string())?;
        if size == 0 || size > 32768 {
            return Err("invalid command argument".into());
        }
        // SAFETY: the UTF-8 buffer remains borrowed throughout this synchronous call.
        let status = unsafe { (self.command)(command, text.as_ptr(), size) };
        if status != 0 {
            return Err(format!("managed command failed: {status}"));
        }
        Ok(())
    }

    fn player(
        &self,
        kind: i32,
        connection: i32,
        net_id: u32,
        player_id: i32,
    ) -> Result<(), String> {
        let _guard = self.enter_callback()?;
        // SAFETY: all fields are plain values and the signature matches the managed entry.
        let status = unsafe { (self.player)(kind, connection, net_id, player_id) };
        if status != 0 {
            return Err(format!("managed player event failed: {status}"));
        }
        Ok(())
    }

    fn connection(&self, kind: i32, connection_id: i32) -> Result<(), String> {
        let _guard = self.enter_callback()?;
        // SAFETY: plain integer arguments match the managed entry signature.
        let status = unsafe { (self.connection)(kind, connection_id) };
        if status != 0 {
            return Err(format!("managed connection event failed: {status}"));
        }
        Ok(())
    }

    fn connection_opening(&self, event: &mut ConnectionOpening) -> Result<(), String> {
        let _guard = self.enter_callback()?;
        let mut value = NativeConnectionOpening {
            connection_id: event.connection_id(),
            cancelled: i32::from(event.is_cancelled()),
        };
        // SAFETY: the stack value is borrowed for the synchronous call.
        let status = unsafe { (self.connection_opening)(&mut value) };
        if status != 0 || !(0..=1).contains(&value.cancelled) {
            return Err("invalid managed connection opening response".into());
        }
        if value.cancelled != 0 {
            event.cancel();
        }
        Ok(())
    }

    fn damage(&self, event: &mut BeforeDamage) -> Result<(), String> {
        let _guard = self.enter_callback()?;
        let original = event.damage();
        let mut value = NativeDamage {
            victim: event.victim(),
            attacker: event.attacker().unwrap_or_default(),
            has_attacker: i32::from(event.attacker().is_some()),
            cancelled: i32::from(event.is_cancelled()),
            damage: f64::from(original),
        };
        // SAFETY: the value is a C-layout stack object borrowed for the synchronous call.
        let status = unsafe { (self.damage)(&mut value) };
        if status != 0 || !(0..=1).contains(&value.cancelled) || !value.damage.is_finite() {
            return Err("invalid managed damage response".into());
        }
        if value.damage as f32 != original {
            if !(0.0..=f64::from(sl_plugin_api::MAX_PLUGIN_DAMAGE)).contains(&value.damage) {
                return Err("invalid managed damage value".into());
            }
            event.set_damage(value.damage as f32);
        }
        if value.cancelled != 0 {
            event.cancel();
        }
        Ok(())
    }

    /// Game-state FFI is only available while a managed callback is on this thread's stack.
    pub fn game_state_allowed(&self) -> bool {
        self.active.load(Ordering::Acquire) && self.depth.load(Ordering::Acquire) == 1
    }

    #[allow(clippy::too_many_arguments)]
    pub fn call_managed_service(
        &self,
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
        let _guard = match self.enter_callback() {
            Ok(guard) => guard,
            Err(_) => return 2,
        };
        let mut args = ManagedServiceCallArgs {
            service_ptr,
            service_len,
            version,
            method_ptr,
            method_len,
            args_ptr,
            args_len,
            out_ptr,
            out_len,
            out_written,
        };
        unsafe { (self.managed_service_call)(&mut args) }
    }

    /// Install or replace the game-state API exposed to managed plugins.
    pub fn set_game_api(&self, api: GameApi) -> Result<(), String> {
        let _guard = self.enter_callback()?;
        // SAFETY: the managed host checks thread affinity and catches exceptions.
        let status = unsafe { (self.set_game_api)(&api as *const GameApi) };
        if status != 0 {
            return Err(format!("managed game API setup failed: {status}"));
        }
        Ok(())
    }

    /// Aggregated per-plugin costs accumulated since the last take. Empty when the managed
    /// assembly predates the optional cost-sink export.
    pub fn cost_snapshot(&self) -> Vec<CostSnapshot> {
        self.costs.snapshot()
    }

    pub fn take_cost_snapshot(&self) -> Vec<CostSnapshot> {
        self.costs.take_snapshot()
    }

    pub fn shutdown(&self) -> Result<(), String> {
        if self.owner != std::thread::current().id() {
            return Err("managed host called from the wrong thread".into());
        }
        if self.depth.load(Ordering::Acquire) != 0 {
            return Err("managed shutdown called during a callback".into());
        }
        if !self.active.load(Ordering::Acquire) {
            return Ok(());
        }
        // SAFETY: the managed host checks thread affinity and catches exceptions. Stopping first
        // keeps the cost sink alive if the managed side refuses to shut down; the token must not
        // be retired while a failed stop may still dispatch callbacks that measure costs.
        let status = unsafe { (self.stop)() };
        if status != 0 {
            return Err(format!("managed shutdown failed: {status}"));
        }
        if let Some(setter) = &self.set_cost_sink {
            // SAFETY: a zero context tells the managed host to forget the sink; `no_cost_sink`
            // is a valid function pointer for the duration of this synchronous call.
            let _ = unsafe { (setter)(0, no_cost_sink as CostSinkFn) };
        }
        cost::release_sink(self.cost_sink_token);
        self.active.store(false, Ordering::Release);
        *self
            .subscription_lifetime
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
        Ok(())
    }
}

/// Subscribe managed handlers to the existing synchronous event bus.
pub fn attach(bus: &mut EventBus, host: &Arc<Host>) -> Result<(), RegistrationExhausted> {
    let group = bus.new_group()?;
    macro_rules! subscribe {
        ($ty:ty, $body:expr) => {{
            let host_ref = Arc::downgrade(host);
            let lifetime = host.subscription_lifetime();
            if let Err(error) =
                bus.subscribe_scoped::<$ty>(Some(group), 0, lifetime, move |event| {
                    if let Some(host) = host_ref.upgrade()
                        && host.is_active()
                        && let Err(error) = $body(&host, event)
                    {
                        eprintln!("SLForge: {error}");
                    }
                })
            {
                bus.unsubscribe_group(group);
                return Err(error);
            }
        }};
    }
    subscribe!(ConnectionOpening, |h: &Host, e: &mut ConnectionOpening| h
        .connection_opening(e));
    subscribe!(ConnectionOpened, |h: &Host, e: &mut ConnectionOpened| h
        .connection(1, e.connection_id));
    subscribe!(ConnectionClosed, |h: &Host, e: &mut ConnectionClosed| h
        .connection(2, e.connection_id));
    subscribe!(PlayerAdded, |h: &Host, e: &mut PlayerAdded| h.player(
        1,
        e.connection_id,
        e.net_id,
        e.player_id
    ));
    subscribe!(PlayerJoined, |h: &Host, e: &mut PlayerJoined| h.player(
        2,
        e.connection_id,
        e.net_id,
        e.player_id
    ));
    subscribe!(PlayerLeaving, |h: &Host, e: &mut PlayerLeaving| h.player(
        3,
        e.connection_id,
        e.net_id,
        e.player_id
    ));
    subscribe!(BeforeDamage, |h: &Host, e: &mut BeforeDamage| h.damage(e));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires the managed fixture built by slforge/tests/run-inprocess.ps1"]
    fn legacy_managed_abi_is_rejected_before_dispatch_setup() {
        let dir = std::env::var_os("SLFORGE_LEGACY_DIR").expect("set SLFORGE_LEGACY_DIR");
        let nethost = std::env::var_os("SLFORGE_NETHOST").expect("set SLFORGE_NETHOST");
        let dir = std::path::PathBuf::from(dir);
        // SAFETY: the test fixture exports only AbiVersion with the expected signature.
        let result = unsafe {
            Host::start(
                Path::new(&nethost),
                &dir.join("SLForge.InProcess.dll"),
                &dir.join("SLForge.InProcess.runtimeconfig.json"),
                None,
                None,
            )
        };
        let error = result.err().expect("ABI 1 must be rejected");
        assert_eq!(error, "unsupported managed ABI version");
    }
    #[test]
    fn callback_guard_restores_depth() {
        let depth = std::sync::atomic::AtomicU8::new(1);
        {
            let _guard = CallbackGuard(&depth);
            assert_eq!(depth.load(Ordering::Acquire), 1);
        }
        assert_eq!(depth.load(Ordering::Acquire), 0);
    }

    #[test]
    fn damage_abi_layout() {
        assert_eq!(std::mem::size_of::<NativeDamage>(), 24);
        assert_eq!(std::mem::offset_of!(NativeDamage, damage), 16);
    }

    #[test]
    fn game_api_layout_matches_the_managed_struct() {
        // `SLForge.SDK.GameApiNative` is one pointer plus six function pointers.
        assert_eq!(
            std::mem::size_of::<GameApi>(),
            7 * std::mem::size_of::<usize>()
        );
        assert_eq!(
            std::mem::align_of::<GameApi>(),
            std::mem::align_of::<usize>()
        );
    }

    #[test]
    fn managed_plugin_lifecycle_and_real_event_bus() {
        let (Some(dir), Some(nethost), Some(plugin), Some(log)) = (
            std::env::var_os("SLFORGE_INPROCESS_DIR"),
            std::env::var_os("SLFORGE_NETHOST"),
            std::env::var_os("SLFORGE_INPROCESS_PLUGIN"),
            std::env::var_os("SLFORGE_TEST_LOG"),
        ) else {
            eprintln!("skipped: configure the managed fixture");
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        let plugin = std::path::PathBuf::from(plugin);
        std::fs::write(&log, "").unwrap();
        // SAFETY: the test script builds the matching managed component and official nethost.
        let host = unsafe {
            Host::start(
                Path::new(&nethost),
                &dir.join("SLForge.InProcess.dll"),
                &dir.join("SLForge.InProcess.runtimeconfig.json"),
                None,
                None,
            )
        }
        .unwrap();
        host.command(1, plugin.to_str().unwrap()).unwrap();
        assert!(host.command(1, plugin.to_str().unwrap()).is_err());

        // The native console and the managed manifest loader share one plugin ID rule.
        let invalid_dir =
            std::env::temp_dir().join(format!("slforge-invalid-id-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&invalid_dir);
        std::fs::create_dir_all(&invalid_dir).unwrap();
        std::fs::copy(
            plugin.join("FixturePlugin.dll"),
            invalid_dir.join("FixturePlugin.dll"),
        )
        .unwrap();
        std::fs::write(
            invalid_dir.join("plugin.json"),
            r#"{"id":"a b","entryAssembly":"FixturePlugin.dll","entryType":"Fixture","apiVersion":1}"#,
        )
        .unwrap();
        assert!(host.command(1, invalid_dir.to_str().unwrap()).is_err());

        let mut bus = EventBus::default();
        attach(&mut bus, &host).unwrap();
        bus.dispatch(&mut PlayerAdded {
            connection_id: 7,
            net_id: 12,
            player_id: 3,
        });
        bus.dispatch(&mut PlayerJoined {
            connection_id: 7,
            net_id: 12,
            player_id: 3,
        });
        // A later plugin that writes an invalid value must not erase an earlier valid mutation.
        let corrupt_dir =
            std::env::temp_dir().join(format!("slforge-corrupt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&corrupt_dir);
        std::fs::create_dir_all(&corrupt_dir).unwrap();
        std::fs::copy(
            plugin.join("FixturePlugin.dll"),
            corrupt_dir.join("FixturePlugin.dll"),
        )
        .unwrap();
        std::fs::write(
            corrupt_dir.join("plugin.json"),
            r#"{"id":"zz-corrupt","entryAssembly":"FixturePlugin.dll","entryType":"CorruptFixture","apiVersion":1}"#,
        )
        .unwrap();
        host.command(1, corrupt_dir.to_str().unwrap()).unwrap();

        let mut hit = BeforeDamage::new(7, None, 10.0);
        bus.dispatch(&mut hit);
        assert_eq!(hit.damage(), 5.0);
        let mut cancelled = BeforeDamage::new(7, None, 20.0);
        bus.dispatch(&mut cancelled);
        assert!(cancelled.is_cancelled());
        let mut invalid = BeforeDamage::new(7, None, 40.0);
        bus.dispatch(&mut invalid);
        assert_eq!(invalid.damage(), 40.0);
        host.command(2, "zz-corrupt").unwrap();
        let _ = std::fs::remove_dir_all(&corrupt_dir);
        let _ = std::fs::remove_dir_all(&invalid_dir);
        bus.dispatch(&mut PlayerLeaving {
            connection_id: 7,
            net_id: 12,
            player_id: 3,
        });
        let other = Arc::clone(&host);
        assert!(
            std::thread::spawn(move || other.command(2, "fixture"))
                .join()
                .unwrap()
                .is_err()
        );
        let costs = host.cost_snapshot();
        for operation in [
            "player_added",
            "player_joined",
            "before_damage",
            "player_leaving",
        ] {
            assert!(
                costs.iter().any(|sample| sample.plugin_id == "fixture"
                    && sample.operation == operation
                    && sample.calls != 0),
                "missing cost attribution for {operation}"
            );
        }
        // A shutdown attempted from inside a callback is rejected and leaves the sink alive.
        let guard = host.enter_callback().unwrap();
        assert!(host.shutdown().is_err());
        drop(guard);
        let before_probe = host
            .cost_snapshot()
            .iter()
            .find(|sample| sample.plugin_id == "fixture" && sample.operation == "player_added")
            .map(|sample| sample.calls)
            .unwrap_or(0);
        bus.dispatch(&mut PlayerAdded {
            connection_id: 9,
            net_id: 14,
            player_id: 5,
        });
        let after_probe = host
            .cost_snapshot()
            .iter()
            .find(|sample| sample.plugin_id == "fixture" && sample.operation == "player_added")
            .map(|sample| sample.calls)
            .unwrap_or(0);
        assert!(
            after_probe > before_probe,
            "cost sink was lost by failed shutdown"
        );

        host.command(3, "fixture").unwrap();
        host.command(2, "fixture").unwrap();
        host.command(1, plugin.to_str().unwrap()).unwrap();
        host.shutdown().unwrap();
        assert!(host.command(2, "fixture").is_err());
        // A stopped host held elsewhere must not keep dispatching managed handlers.
        assert_eq!(bus.dispatch(&mut ConnectionOpened { connection_id: 7 }), 0);
        let weak_host = Arc::downgrade(&host);
        drop(host);
        assert!(weak_host.upgrade().is_none());
        assert_eq!(bus.dispatch(&mut ConnectionOpened { connection_id: 8 }), 0);
        // The CLR is process-wide, but its managed host can be stopped and started again.
        let restarted = unsafe {
            Host::start(
                Path::new(&nethost),
                &dir.join("SLForge.InProcess.dll"),
                &dir.join("SLForge.InProcess.runtimeconfig.json"),
                None,
                None,
            )
        }
        .unwrap();
        restarted.command(1, plugin.to_str().unwrap()).unwrap();
        restarted.shutdown().unwrap();
        let log = std::fs::read_to_string(log).unwrap();
        for text in ["added:7", "joined:7", "leaving:7"] {
            assert!(log.contains(text));
        }
        let added = log.find("added:7").expect("player added event");
        let joined = log.find("joined:7").expect("player joined event");
        let leaving = log.find("leaving:7").expect("player leaving event");
        assert!(added < joined && joined < leaving, "event order changed");
        assert_eq!(log.matches("enabled").count(), 4);
        assert_eq!(log.matches("disabled").count(), 4);
        if std::env::var("SLFORGE_TEST_THREAD").as_deref() == Ok("1") {
            assert!(log.contains("game-thread-rejected"));
            assert!(log.contains("service-thread-rejected"));
        }
        if std::env::var("SLFORGE_TEST_EVENT_GAME_API").as_deref() == Ok("1") {
            assert!(log.contains("event-game-api-unavailable"));
        }
    }
}
