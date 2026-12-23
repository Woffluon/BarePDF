use barepdf_core::PdfError;
use pdfium_render::prelude::Pdfium;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};

static PDFIUM: OnceLock<Pdfium> = OnceLock::new();
static PDFIUM_INIT: Mutex<()> = Mutex::new(());
static PDFIUM_FFI_GATE: PriorityFfiGate = PriorityFfiGate::new();

/// Priority tier for acquiring the process-wide `PDFium` FFI gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FfiPriority {
    /// Interactive UI-facing operations (document open, visible render, text/geometry, outline, form/annotation reads).
    Interactive,
    /// Batch background operations (`operations.rs` tools) that yield between pages when interactive work waits.
    Background,
}

struct GateState {
    held: bool,
    interactive_waiters: usize,
}

/// Process-wide FFI gate that gives waiting [`FfiPriority::Interactive`] tasks precedence over [`FfiPriority::Background`] batch work.
pub struct PriorityFfiGate {
    state: Mutex<GateState>,
    interactive_waiters: AtomicUsize,
    poisoned: AtomicBool,
    interactive_cvar: Condvar,
    background_cvar: Condvar,
}

/// RAII guard releasing [`PriorityFfiGate`] when dropped.
pub struct PriorityFfiGuard<'a> {
    gate: &'a PriorityFfiGate,
}

impl PriorityFfiGate {
    /// Creates an unlocked priority gate.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: Mutex::new(GateState {
                held: false,
                interactive_waiters: 0,
            }),
            interactive_waiters: AtomicUsize::new(0),
            poisoned: AtomicBool::new(false),
            interactive_cvar: Condvar::new(),
            background_cvar: Condvar::new(),
        }
    }

    /// Acquires exclusive access to the FFI gate according to `priority`.
    #[must_use]
    pub fn acquire(&self, priority: FfiPriority) -> PriorityFfiGuard<'_> {
        let start = std::time::Instant::now();
        match priority {
            FfiPriority::Interactive => {
                let mut state = self.lock_state();
                state.interactive_waiters = state.interactive_waiters.saturating_add(1);
                self.interactive_waiters
                    .store(state.interactive_waiters, Ordering::Release);
                while state.held {
                    state = self.wait_state(&self.interactive_cvar, state);
                }
                state.interactive_waiters = state.interactive_waiters.saturating_sub(1);
                self.interactive_waiters
                    .store(state.interactive_waiters, Ordering::Release);
                state.held = true;
            }
            FfiPriority::Background => {
                let mut state = self.lock_state();
                while state.held || state.interactive_waiters > 0 {
                    state = self.wait_state(&self.background_cvar, state);
                }
                state.held = true;
            }
        }
        let waited = start.elapsed();
        if priority == FfiPriority::Interactive && waited > std::time::Duration::from_millis(20) {
            tracing::warn!(
                wait_ms = waited.as_millis(),
                "Interactive FFI gate wait exceeded 20ms"
            );
        }
        if priority == FfiPriority::Background && waited > std::time::Duration::from_secs(2) {
            tracing::warn!(
                wait_ms = waited.as_millis(),
                "Background FFI gate wait exceeded 2s"
            );
        }
        PriorityFfiGuard { gate: self }
    }

    /// Returns `true` when at least one interactive caller is waiting to acquire the gate.
    #[must_use]
    pub fn has_interactive_waiters(&self) -> bool {
        self.interactive_waiters.load(Ordering::Acquire) > 0
    }

    /// Returns `true` if a thread panicked while holding this gate or poisoned its internal state.
    #[must_use]
    pub fn is_poisoned(&self) -> bool {
        self.poisoned.load(Ordering::Acquire)
    }

    fn mark_poisoned(&self, reason: &'static str) {
        if !self.poisoned.swap(true, Ordering::AcqRel) {
            tracing::error!(
                reason,
                "PDFium FFI gate poisoned; underlying PDFium state may be inconsistent"
            );
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(|poisoned| {
            self.mark_poisoned("FFI gate state mutex poisoned on lock");
            poisoned.into_inner()
        })
    }

    fn wait_state<'a>(
        &self,
        cvar: &Condvar,
        guard: MutexGuard<'a, GateState>,
    ) -> MutexGuard<'a, GateState> {
        cvar.wait(guard).unwrap_or_else(|poisoned| {
            self.mark_poisoned("FFI gate state mutex poisoned on wait");
            poisoned.into_inner()
        })
    }
}

impl Default for PriorityFfiGate {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for PriorityFfiGuard<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.gate
                .mark_poisoned("thread panicked while holding PDFium FFI guard");
        }
        let mut state = self.gate.lock_state();
        state.held = false;
        if state.interactive_waiters > 0 {
            self.gate.interactive_cvar.notify_one();
        } else {
            self.gate.background_cvar.notify_one();
        }
    }
}

/// Yields the FFI gate between pages when a background operation detects a waiting interactive task.
pub fn yield_ffi_between_pages<'a>(
    gate: &'a PriorityFfiGate,
    guard: &mut Option<PriorityFfiGuard<'a>>,
) {
    if gate.has_interactive_waiters() {
        drop(guard.take());
        std::thread::yield_now();
        *guard = Some(gate.acquire(FfiPriority::Background));
    }
}

/// Returns the global process-wide `PDFium` priority FFI gate.
#[must_use]
pub fn pdfium_ffi_gate() -> &'static PriorityFfiGate {
    &PDFIUM_FFI_GATE
}

/// Acquires the global `PDFium` FFI gate with the specified priority.
#[must_use]
pub fn acquire_pdfium_ffi(priority: FfiPriority) -> PriorityFfiGuard<'static> {
    PDFIUM_FFI_GATE.acquire(priority)
}

/// Acquires the global process-wide lock for thread-unsafe `PDFium` FFI interactions at [`FfiPriority::Background`] priority.
///
/// Automatically recovers from mutex poisoning if a previous thread panicked while
/// holding the lock.
#[must_use]
pub fn pdfium_ffi_lock() -> PriorityFfiGuard<'static> {
    acquire_pdfium_ffi(FfiPriority::Background)
}

fn is_safe_regular_library_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    let file_type = meta.file_type();
    if !file_type.is_file() || file_type.is_symlink() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return false;
        }
    }
    true
}

#[doc(hidden)]
pub fn resolve_pdfium_library_path_with_policy(
    exe: &Path,
    dll_name: impl AsRef<Path>,
    allow_fallbacks: bool,
) -> Option<PathBuf> {
    let dll_name = dll_name.as_ref();
    let sibling = exe
        .parent()
        .map(|directory| directory.join(dll_name))
        .filter(|path| is_safe_regular_library_file(path));

    if sibling.is_some() {
        return sibling;
    }

    #[cfg(target_os = "linux")]
    {
        let appimage_lib = exe
            .parent()
            .and_then(|d| d.parent())
            .map(|d| d.join("lib").join(dll_name))
            .filter(|path| is_safe_regular_library_file(path));
        if appimage_lib.is_some() {
            return appimage_lib;
        }

        let system_path = PathBuf::from("/usr/lib/barepdf").join(dll_name);
        if is_safe_regular_library_file(&system_path) {
            return Some(system_path);
        }
    }

    if !allow_fallbacks {
        return None;
    }

    #[cfg(any(test, debug_assertions))]
    {
        exe.ancestors()
            .skip(1)
            .take(6)
            .map(|directory| directory.join(dll_name))
            .find(|path| is_safe_regular_library_file(path))
            .or_else(|| {
                let target_release = PathBuf::from("target/release").join(dll_name);
                is_safe_regular_library_file(&target_release).then_some(target_release)
            })
            .or_else(|| {
                let target_debug = PathBuf::from("target/debug").join(dll_name);
                is_safe_regular_library_file(&target_debug).then_some(target_debug)
            })
    }

    #[cfg(not(any(test, debug_assertions)))]
    {
        None
    }
}

fn resolve_pdfium_library_path(exe: &Path, dll_name: impl AsRef<Path>) -> Option<PathBuf> {
    #[cfg(any(test, debug_assertions))]
    let allow_fallbacks = true;

    #[cfg(not(any(test, debug_assertions)))]
    let allow_fallbacks = false;

    resolve_pdfium_library_path_with_policy(exe, dll_name, allow_fallbacks)
}

pub(crate) fn process_pdfium() -> Result<&'static Pdfium, PdfError> {
    if let Some(pdfium) = PDFIUM.get() {
        return Ok(pdfium);
    }

    let _guard = PDFIUM_INIT
        .lock()
        .map_err(|_| PdfError::PlatformError("PDFium initialization lock poisoned".into()))?;
    if let Some(pdfium) = PDFIUM.get() {
        return Ok(pdfium);
    }

    let exe = std::env::current_exe().map_err(|error| {
        PdfError::PlatformError(format!("Cannot locate application executable: {error}"))
    })?;
    let dll_name = Pdfium::pdfium_platform_library_name();
    let candidate = resolve_pdfium_library_path(&exe, &dll_name).ok_or_else(|| {
        PdfError::PlatformError("Cannot locate sibling PDFium library: file not found".into())
    })?;
    if !is_safe_regular_library_file(&candidate) {
        return Err(PdfError::PlatformError(
            "Sibling PDFium library must be a regular non-symlink file".into(),
        ));
    }
    let library_path = candidate.canonicalize().map_err(|error| {
        PdfError::PlatformError(format!("Cannot locate sibling PDFium library: {error}"))
    })?;
    if !library_path.is_absolute() {
        return Err(PdfError::PlatformError(
            "Resolved PDFium library path must be absolute".into(),
        ));
    }
    let bindings = Pdfium::bind_to_library(library_path).map_err(|error| {
        PdfError::PlatformError(format!("Failed to bind PDFium library: {error}"))
    })?;
    PDFIUM
        .set(Pdfium::new(bindings))
        .map_err(|_| PdfError::PlatformError("PDFium was initialized concurrently".into()))?;
    PDFIUM
        .get()
        .ok_or_else(|| PdfError::PlatformError("PDFium initialization failed".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn resolve_pdfium_library_path_with_policy_resolves_candidate_when_given_paths() {
        let temp = tempdir().expect("create temp dir");
        let bin_dir = temp.path().join("bin");
        fs::create_dir_all(&bin_dir).expect("create bin dir");
        let fake_exe = bin_dir.join("barepdf");
        fs::write(&fake_exe, b"").expect("write fake exe");

        let dll_name = "libpdfium.so";

        // When no candidate exists and fallbacks are disabled: None
        assert_eq!(
            resolve_pdfium_library_path_with_policy(&fake_exe, dll_name, false),
            None
        );

        // When sibling candidate exists: returns sibling path even with fallbacks disabled
        let sibling = bin_dir.join(dll_name);
        fs::write(&sibling, b"test-lib").expect("write sibling");
        assert_eq!(
            resolve_pdfium_library_path_with_policy(&fake_exe, dll_name, false),
            Some(sibling.clone())
        );

        // When fallbacks are enabled: returns sibling path
        assert_eq!(
            resolve_pdfium_library_path_with_policy(&fake_exe, dll_name, true),
            Some(sibling)
        );
    }

    #[test]
    fn resolve_pdfium_library_path_with_policy_finds_target_debug_from_cargo_build_out() {
        let temp = tempdir().expect("create temp dir");
        let target_debug = temp.path().join("target/debug");
        let out_dir = target_debug.join("build/barepdf/hash/out");
        fs::create_dir_all(&out_dir).expect("create out dir");
        let fake_exe = out_dir.join("barepdf-test");
        fs::write(&fake_exe, b"").expect("write fake exe");
        let dll_name = "pdfium.dll";
        let dll_path = target_debug.join(dll_name);
        fs::write(&dll_path, b"test-lib").expect("write target debug dll");

        assert_eq!(
            resolve_pdfium_library_path_with_policy(&fake_exe, dll_name, false),
            None
        );
        assert_eq!(
            resolve_pdfium_library_path_with_policy(&fake_exe, dll_name, true),
            Some(dll_path)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn resolve_pdfium_library_path_with_policy_resolves_linux_appimage_lib_path() {
        let temp = tempdir().expect("create temp dir");
        let bin_dir = temp.path().join("usr/bin");
        let lib_dir = temp.path().join("usr/lib");
        fs::create_dir_all(&bin_dir).expect("create usr/bin dir");
        fs::create_dir_all(&lib_dir).expect("create usr/lib dir");
        let fake_exe = bin_dir.join("barepdf");
        fs::write(&fake_exe, b"").expect("write fake exe");
        let bundled_lib = lib_dir.join("libpdfium.so");
        fs::write(&bundled_lib, b"test-lib").expect("write bundled lib");

        assert_eq!(
            resolve_pdfium_library_path_with_policy(&fake_exe, "libpdfium.so", false),
            Some(bundled_lib)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn resolve_pdfium_library_path_with_policy_resolves_linux_system_path_when_present() {
        let exe = Path::new("/usr/bin/barepdf");
        let dll_name = "libpdfium.so";
        let system_candidate = PathBuf::from("/usr/lib/barepdf").join(dll_name);
        if system_candidate.exists() {
            assert_eq!(
                resolve_pdfium_library_path_with_policy(exe, dll_name, false),
                Some(system_candidate)
            );
        }
    }

    #[test]
    fn resolve_pdfium_library_path_with_policy_rejects_directories_and_symlinks() {
        let temp = tempdir().expect("create temp dir");
        let bin_dir = temp.path().join("bin");
        fs::create_dir_all(&bin_dir).expect("create bin dir");
        let fake_exe = bin_dir.join("barepdf.exe");
        fs::write(&fake_exe, b"").expect("write fake exe");

        let dll_dir = bin_dir.join("pdfium.dll");
        fs::create_dir_all(&dll_dir).expect("create directory named pdfium.dll");
        assert_eq!(
            resolve_pdfium_library_path_with_policy(&fake_exe, "pdfium.dll", false),
            None
        );
        fs::remove_dir_all(&dll_dir).expect("remove dir");

        let target = temp.path().join("real_pdfium.dll");
        fs::write(&target, b"real").expect("write target");
        let link_path = bin_dir.join("pdfium.dll");

        #[cfg(unix)]
        let created_link = std::os::unix::fs::symlink(&target, &link_path).is_ok();
        #[cfg(windows)]
        let created_link = std::os::windows::fs::symlink_file(&target, &link_path).is_ok();

        if created_link {
            assert!(!is_safe_regular_library_file(&link_path));
            assert_eq!(
                resolve_pdfium_library_path_with_policy(&fake_exe, "pdfium.dll", false),
                None
            );
        }
    }

    #[test]
    fn priority_ffi_gate_records_poison_flag_on_guard_panic() {
        let gate = std::sync::Arc::new(PriorityFfiGate::new());
        assert!(!gate.is_poisoned());
        let g = std::sync::Arc::clone(&gate);
        let handle = std::thread::spawn(move || {
            let _guard = g.acquire(FfiPriority::Background);
            panic!("simulated panic holding gate");
        });
        assert!(handle.join().is_err());
        assert!(gate.is_poisoned());
        // Recovery remains non-breaking while exposing poisoned state.
        let _guard = gate.acquire(FfiPriority::Interactive);
    }
}
