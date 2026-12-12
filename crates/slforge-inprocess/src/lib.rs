//! Experimental in-process .NET bootstrap. Not yet integrated with the server.
#[cfg(all(windows, not(target_arch = "x86_64")))]
compile_error!("The experimental Windows FFI has only been defined for x86-64");
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};

use netcorehost::{
    hostfxr::{AssemblyDelegateLoader, Hostfxr, ManagedFunction},
    pdcstr,
    pdcstring::PdCString,
};

static COUNTER: AtomicI64 = AtomicI64::new(0);
// The .NET hosting libraries must remain loaded until process exit.
static HOST: OnceLock<(Hostfxr, libloading::Library)> = OnceLock::new();
static HOST_INIT: Mutex<()> = Mutex::new(());

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct ProbeResult {
    size: i32,
    process_id: i32,
    native_value: i64,
}

#[repr(C)]
struct BenchmarkResult {
    size: i32,
    iterations: i32,
    elapsed_ticks: i64,
    frequency: i64,
    allocated_bytes: i64,
    last_value: i64,
}

#[repr(C)]
struct DamageProbe {
    size: i32,
    victim: i32,
    damage: f32,
    cancelled: i32,
}

type Add = unsafe extern "C" fn(i64, *mut i64) -> i32;
type Version = unsafe extern "C" fn() -> i32;
type Probe = unsafe extern "C" fn(Add, i64, *mut ProbeResult) -> i32;
type ManagedProbe = unsafe extern "system" fn(Add, i64, *mut ProbeResult) -> i32;
type Identity = unsafe extern "C" fn(i64) -> i64;
type ManagedIdentity = unsafe extern "system" fn(i64) -> i64;
type Benchmark = unsafe extern "C" fn(i32, i32, Add, *mut BenchmarkResult) -> i32;
type ManagedBenchmark = unsafe extern "system" fn(i32, i32, Add, *mut BenchmarkResult) -> i32;
type Damage = unsafe extern "C" fn(*mut DamageProbe, Add) -> i32;
type ManagedDamage = unsafe extern "system" fn(*mut DamageProbe, Add) -> i32;
const MANAGED_ABI_VERSION: i32 = 2;

/// A pre-resolved managed entry point. The hosting libraries live until process exit.
pub struct Runtime {
    probe: ManagedFunction<ManagedProbe>,
    identity: ManagedFunction<ManagedIdentity>,
    benchmark: ManagedFunction<ManagedBenchmark>,
    damage: ManagedFunction<ManagedDamage>,
}

// Both pointers are synchronous borrowed outputs and are never retained by managed code.
unsafe extern "C" fn add(amount: i64, output: *mut i64) -> i32 {
    contain_panic(|| {
        if output.is_null() {
            return 1;
        }
        match COUNTER.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            n.checked_add(amount)
        }) {
            Ok(old) => {
                // SAFETY: the managed caller provides a live writable i64 for this call.
                unsafe { output.write(old + amount) };
                0
            }
            Err(_) => 3,
        }
    })
}

fn contain_panic(call: impl FnOnce() -> i32 + std::panic::UnwindSafe) -> i32 {
    std::panic::catch_unwind(call).unwrap_or(4)
}

#[cfg(windows)]
type NativeChar = u16;
#[cfg(not(windows))]
type NativeChar = std::ffi::c_char;

fn hostfxr_path(library: &libloading::Library) -> Result<std::path::PathBuf, String> {
    type GetPath =
        unsafe extern "C" fn(*mut NativeChar, *mut usize, *const std::ffi::c_void) -> i32;
    // SAFETY: get_hostfxr_path has the documented nethost signature.
    let get_path: libloading::Symbol<'_, GetPath> =
        unsafe { library.get(b"get_hostfxr_path\0") }.map_err(|e| e.to_string())?;
    let mut buffer = vec![0 as NativeChar; 32768];
    let mut size = buffer.len();
    // SAFETY: the writable buffer has `size` elements and the parameters pointer is optional.
    let status = unsafe { get_path(buffer.as_mut_ptr(), &mut size, std::ptr::null()) };
    if status != 0 || size == 0 || size > buffer.len() {
        return Err(format!("get_hostfxr_path failed: {status:#x}"));
    }
    let end = buffer
        .iter()
        .position(|&c| c == 0)
        .ok_or("unterminated hostfxr path")?;
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        Ok(std::path::PathBuf::from(std::ffi::OsString::from_wide(
            &buffer[..end],
        )))
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::ffi::OsStringExt;
        let bytes = buffer[..end].iter().map(|&c| c as u8).collect();
        Ok(std::path::PathBuf::from(std::ffi::OsString::from_vec(
            bytes,
        )))
    }
}

impl Runtime {
    /// Start the CLR and resolve the managed entry point once.
    ///
    /// # Safety
    /// `nethost` must be a genuine compatible .NET nethost library and `assembly` must
    /// implement the exact unmanaged signatures and borrowing rules in this crate. Loading
    /// arbitrary or incompatible native/managed code can violate memory safety.
    pub unsafe fn load(nethost: &Path, assembly: &Path, config: &Path) -> Result<Self, String> {
        let loader = managed_loader(nethost, assembly, config)?;
        let version = loader
            .get_function_with_unmanaged_callers_only::<Version>(
                pdcstr!("SLForge.InProcess.EntryPoint, SLForge.InProcess"),
                pdcstr!("AbiVersion"),
            )
            .map_err(|e| e.to_string())?;
        // SAFETY: the fixture exposes this no-argument version function with the declared ABI.
        let abi_version = unsafe { version() };
        if abi_version != MANAGED_ABI_VERSION {
            return Err(format!("unsupported prototype ABI version: {abi_version}"));
        }
        let probe = loader
            .get_function_with_unmanaged_callers_only::<Probe>(
                pdcstr!("SLForge.InProcess.EntryPoint, SLForge.InProcess"),
                pdcstr!("Probe"),
            )
            .map_err(|e| e.to_string())?;
        let identity = loader
            .get_function_with_unmanaged_callers_only::<Identity>(
                pdcstr!("SLForge.InProcess.EntryPoint, SLForge.InProcess"),
                pdcstr!("Identity"),
            )
            .map_err(|e| e.to_string())?;
        let benchmark = loader
            .get_function_with_unmanaged_callers_only::<Benchmark>(
                pdcstr!("SLForge.InProcess.EntryPoint, SLForge.InProcess"),
                pdcstr!("Benchmark"),
            )
            .map_err(|e| e.to_string())?;
        let damage = loader
            .get_function_with_unmanaged_callers_only::<Damage>(
                pdcstr!("SLForge.InProcess.EntryPoint, SLForge.InProcess"),
                pdcstr!("Damage"),
            )
            .map_err(|e| e.to_string())?;
        Ok(Self {
            probe,
            identity,
            benchmark,
            damage,
        })
    }

    /// Invoke managed code, which immediately calls back into native code.
    pub fn probe(&self, amount: i64) -> Result<(u32, i64), String> {
        let mut result = ProbeResult {
            size: std::mem::size_of::<ProbeResult>() as i32,
            process_id: 0,
            native_value: 0,
        };
        // SAFETY: the C# signature matches Probe and all pointers remain valid during the call.
        let status = unsafe { (self.probe)(add, amount, &mut result) };
        if status != 0 {
            return Err(format!("in-process probe returned {status}"));
        }
        Ok((
            u32::try_from(result.process_id).map_err(|e| e.to_string())?,
            result.native_value,
        ))
    }

    /// Invoke a no-allocation managed identity function.
    pub fn identity(&self, value: i64) -> i64 {
        // SAFETY: the managed entry point has the matching scalar signature.
        unsafe { (self.identity)(value) }
    }

    /// Exercise a synchronous event and a callback into independent native state.
    pub fn damage_probe(
        &self,
        victim: i32,
        damage: f32,
        cancelled: bool,
    ) -> Result<(f32, bool), String> {
        let mut event = DamageProbe {
            size: std::mem::size_of::<DamageProbe>() as i32,
            victim,
            damage,
            cancelled: i32::from(cancelled),
        };
        // SAFETY: the managed handler borrows the event and callback for this call only.
        let status = unsafe { (self.damage)(&mut event, add) };
        if status != 0 {
            return Err(format!("damage probe returned {status}"));
        }
        if !event.damage.is_finite()
            || !(0.0..=1_000_000.0).contains(&event.damage)
            || !(0..=1).contains(&event.cancelled)
        {
            return Err("invalid damage probe result".into());
        }
        Ok((event.damage, event.cancelled != 0))
    }

    /// Returns elapsed managed stopwatch ticks, frequency and managed thread allocations.
    pub fn managed_benchmark(
        &self,
        native: bool,
        iterations: i32,
    ) -> Result<(i64, i64, i64), String> {
        let mut result = BenchmarkResult {
            size: std::mem::size_of::<BenchmarkResult>() as i32,
            iterations: 0,
            elapsed_ticks: 0,
            frequency: 0,
            allocated_bytes: 0,
            last_value: 0,
        };
        // SAFETY: the matching managed function borrows the result and callback for this call.
        let status = unsafe { (self.benchmark)(i32::from(native), iterations, add, &mut result) };
        if status != 0 || result.frequency <= 0 || result.iterations != iterations {
            return Err(format!("benchmark returned {status}"));
        }
        std::hint::black_box(result.last_value);
        Ok((
            result.elapsed_ticks,
            result.frequency,
            result.allocated_bytes,
        ))
    }
}

fn managed_loader(
    nethost: &Path,
    assembly: &Path,
    config: &Path,
) -> Result<AssemblyDelegateLoader, String> {
    let config = PdCString::from_os_str(config).map_err(|e| e.to_string())?;
    let assembly = PdCString::from_os_str(assembly).map_err(|e| e.to_string())?;
    if HOST.get().is_none() {
        let _guard = HOST_INIT
            .lock()
            .map_err(|_| "host initialization lock poisoned")?;
        if HOST.get().is_none() {
            // SAFETY: this is an explicitly supplied official nethost library; the handle is
            // retained for process lifetime, as required by the .NET hosting contract.
            let library =
                unsafe { libloading::Library::new(nethost) }.map_err(|e| e.to_string())?;
            let host =
                Hostfxr::load_from_path(hostfxr_path(&library)?).map_err(|e| e.to_string())?;
            HOST.set((host, library))
                .map_err(|_| "host initialized concurrently")?;
        }
    }
    let (host, _) = HOST.get().ok_or("host initialization failed")?;
    let context = host
        .initialize_for_runtime_config(&config)
        .map_err(|e| e.to_string())?;
    context
        .get_delegate_loader_for_assembly(assembly)
        .map_err(|e| e.to_string())
}

pub mod cost;
pub mod production;
pub mod resources;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn probe_layout_matches_the_abi() {
        assert_eq!(std::mem::size_of::<ProbeResult>(), 16);
        assert_eq!(std::mem::align_of::<ProbeResult>(), 8);
        assert_eq!(std::mem::offset_of!(ProbeResult, native_value), 8);
        assert_eq!(std::mem::size_of::<DamageProbe>(), 16);
        assert_eq!(std::mem::align_of::<DamageProbe>(), 4);
        assert_eq!(std::mem::offset_of!(DamageProbe, damage), 8);
        assert_eq!(std::mem::offset_of!(DamageProbe, cancelled), 12);
        assert_eq!(contain_panic(|| panic!("fixture panic")), 4);
    }

    #[test]
    fn managed_calls_back_into_this_process() {
        let (Some(dir), Some(nethost)) = (
            std::env::var_os("SLFORGE_INPROCESS_DIR"),
            std::env::var_os("SLFORGE_NETHOST"),
        ) else {
            eprintln!("skipped: set SLFORGE_INPROCESS_DIR and SLFORGE_NETHOST");
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        let missing = dir.join(format!(
            "__slforge_missing_assembly_{}.dll",
            std::process::id()
        ));
        assert!(!missing.exists());
        // SAFETY: loading a nonexistent assembly fails before any managed code is executed.
        // The nethost path is intentionally valid: the host handle is cached process-wide, so
        // a missing nethost path would only fail until another fixture initializes the CLR.
        assert!(
            unsafe {
                Runtime::load(
                    Path::new(&nethost),
                    &missing,
                    &dir.join("SLForge.InProcess.runtimeconfig.json"),
                )
            }
            .is_err()
        );
        // SAFETY: the test script supplies the official nethost and the matching fixture.
        let runtime = std::sync::Arc::new(
            unsafe {
                Runtime::load(
                    Path::new(&nethost),
                    &dir.join("SLForge.InProcess.dll"),
                    &dir.join("SLForge.InProcess.runtimeconfig.json"),
                )
            }
            .unwrap(),
        );
        let (pid, value) = runtime.probe(5).unwrap();
        assert_eq!(pid, std::process::id());
        assert_eq!(value, 5);
        assert!(runtime.probe(i64::MAX).is_err());
        assert_eq!(runtime.probe(1).unwrap().1, 6);
        assert_eq!(runtime.damage_probe(42, 10.0, false).unwrap(), (5.0, true));
        assert_eq!(runtime.damage_probe(1, 10.0, true).unwrap(), (5.0, true));
        assert!(runtime.damage_probe(-1, 10.0, false).is_err());
        // Exercise the existing native event bus; this fixture is not wired into the server.
        {
            use sl_plugin_api::{BeforeDamage, Cancellable, EventBus};
            let mut bus = EventBus::default();
            let callback = std::sync::Arc::clone(&runtime);
            bus.subscribe::<BeforeDamage>(move |event| {
                let (damage, cancelled) = callback
                    .damage_probe(event.victim(), event.damage(), event.is_cancelled())
                    .unwrap();
                event.set_damage(damage);
                if cancelled {
                    event.cancel();
                }
            })
            .unwrap();
            let mut damage = BeforeDamage::new(42, None, 10.0);
            bus.dispatch(&mut damage);
            assert_eq!(damage.damage(), 5.0);
            assert!(damage.is_cancelled());
        }
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let runtime = &runtime;
                scope.spawn(move || {
                    for _ in 0..100 {
                        assert_eq!(runtime.identity(17), 17);
                        assert_eq!(runtime.probe(0).unwrap().0, std::process::id());
                    }
                });
            }
        });
    }
}
