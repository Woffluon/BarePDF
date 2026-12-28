use barepdf_core::PdfError;
use pdfium_render::prelude::Pdfium;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};

#[cfg(windows)]
const EXPECTED_WINDOWS_PDFIUM_DLL_SHA256: &str =
    "79d4676b656cfb1abcea88f9ade3b4b0826c5200382db5f4ec72a636c598c118";
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
#[cfg(windows)]
const FILE_SHARE_READ: u32 = 0x0000_0001;
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

fn poisoned_gate_error() -> PdfError {
    PdfError::PlatformError(
        "PDFium FFI gate is poisoned; underlying PDFium state may be inconsistent".into(),
    )
}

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
    ///
    /// Fails closed if the gate has been poisoned by a prior panic while holding the guard or
    /// locking its internal state.
    ///
    /// # Errors
    ///
    /// Returns [`PdfError::PlatformError`] when the gate is poisoned.
    pub fn acquire(&self, priority: FfiPriority) -> Result<PriorityFfiGuard<'_>, PdfError> {
        if self.is_poisoned() {
            return Err(poisoned_gate_error());
        }
        let start = std::time::Instant::now();
        match priority {
            FfiPriority::Interactive => {
                let mut state = self.lock_state()?;
                if self.is_poisoned() {
                    return Err(poisoned_gate_error());
                }
                state.interactive_waiters = state.interactive_waiters.saturating_add(1);
                self.interactive_waiters
                    .store(state.interactive_waiters, Ordering::Release);
                while state.held && !self.is_poisoned() {
                    state = match self.wait_state(&self.interactive_cvar, state) {
                        Ok(s) => s,
                        Err(err) => {
                            self.interactive_waiters.fetch_sub(1, Ordering::Release);
                            return Err(err);
                        }
                    };
                }
                state.interactive_waiters = state.interactive_waiters.saturating_sub(1);
                self.interactive_waiters
                    .store(state.interactive_waiters, Ordering::Release);
                if self.is_poisoned() {
                    self.interactive_cvar.notify_all();
                    self.background_cvar.notify_all();
                    return Err(poisoned_gate_error());
                }
                state.held = true;
            }
            FfiPriority::Background => {
                let mut state = self.lock_state()?;
                while !self.is_poisoned() && (state.held || state.interactive_waiters > 0) {
                    state = self.wait_state(&self.background_cvar, state)?;
                }
                if self.is_poisoned() {
                    return Err(poisoned_gate_error());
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
        Ok(PriorityFfiGuard { gate: self })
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

    fn lock_state(&self) -> Result<MutexGuard<'_, GateState>, PdfError> {
        self.state.lock().map_err(|_| {
            self.mark_poisoned("FFI gate state mutex poisoned on lock");
            self.interactive_cvar.notify_all();
            self.background_cvar.notify_all();
            poisoned_gate_error()
        })
    }

    fn wait_state<'a>(
        &self,
        cvar: &Condvar,
        guard: MutexGuard<'a, GateState>,
    ) -> Result<MutexGuard<'a, GateState>, PdfError> {
        cvar.wait(guard).map_err(|_| {
            self.mark_poisoned("FFI gate state mutex poisoned on wait");
            self.interactive_cvar.notify_all();
            self.background_cvar.notify_all();
            poisoned_gate_error()
        })
    }
}

impl Default for PriorityFfiGate {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for PriorityFfiGuard<'_> {
    /// Releases the gate and wakes the next eligible waiter; fails closed on panic or poison.
    ///
    /// If the owning thread is unwinding from a panic, the gate is permanently marked poisoned
    /// before clearing `held` so no subsequent caller observes partially mutated PDFium FFI state.
    /// If the internal state mutex itself was poisoned, we still clear `held` via `into_inner()`
    /// solely to unblock parked waiters with `notify_all()` so they observe `is_poisoned()` and
    /// fail closed immediately rather than deadlocking.
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.gate
                .mark_poisoned("thread panicked while holding PDFium FFI guard");
        }
        // Fail-closed: `into_inner()` only resets `held` and wakes waiters to fail on `is_poisoned()`.
        let mut state = self.gate.state.lock().unwrap_or_else(|poisoned| {
            self.gate
                .mark_poisoned("FFI gate state mutex poisoned on drop");
            poisoned.into_inner()
        });
        state.held = false;
        if self.gate.is_poisoned() {
            self.gate.interactive_cvar.notify_all();
            self.gate.background_cvar.notify_all();
        } else if state.interactive_waiters > 0 {
            self.gate.interactive_cvar.notify_one();
        } else {
            self.gate.background_cvar.notify_one();
        }
    }
}

/// Yields the FFI gate between pages when a background operation detects a waiting interactive task.
///
/// # Errors
///
/// Returns [`PdfError::PlatformError`] if the gate becomes poisoned while re-acquiring.
pub fn yield_ffi_between_pages<'a>(
    gate: &'a PriorityFfiGate,
    guard: &mut Option<PriorityFfiGuard<'a>>,
) -> Result<(), PdfError> {
    if gate.has_interactive_waiters() {
        drop(guard.take());
        std::thread::yield_now();
        *guard = Some(gate.acquire(FfiPriority::Background)?);
    }
    Ok(())
}

/// Returns the global process-wide `PDFium` priority FFI gate.
#[must_use]
pub fn pdfium_ffi_gate() -> &'static PriorityFfiGate {
    &PDFIUM_FFI_GATE
}

/// Acquires the global `PDFium` FFI gate with the specified priority.
///
/// # Errors
///
/// Returns [`PdfError::PlatformError`] if the global gate is poisoned.
pub fn acquire_pdfium_ffi(priority: FfiPriority) -> Result<PriorityFfiGuard<'static>, PdfError> {
    PDFIUM_FFI_GATE.acquire(priority)
}

/// Acquires the global process-wide lock for thread-unsafe `PDFium` FFI interactions at
/// [`FfiPriority::Background`] priority.
///
/// Fails closed if a previous thread panicked while holding the lock.
///
/// # Errors
///
/// Returns [`PdfError::PlatformError`] if the global gate is poisoned.
pub fn pdfium_ffi_lock() -> Result<PriorityFfiGuard<'static>, PdfError> {
    acquire_pdfium_ffi(FfiPriority::Background)
}

fn is_safe_regular_metadata(meta: &std::fs::Metadata) -> bool {
    let file_type = meta.file_type();
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        file_type.is_file()
            && !file_type.is_symlink()
            && (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0
    }
    #[cfg(not(windows))]
    {
        file_type.is_file() && !file_type.is_symlink()
    }
}

fn is_safe_regular_library_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|meta| is_safe_regular_metadata(&meta))
        .unwrap_or(false)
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

fn verify_reader_sha256(reader: &mut impl Read, expected_hex: &str) -> Result<(), PdfError> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        let bytes_read = reader.read(&mut buffer).map_err(|error| {
            PdfError::PlatformError(format!(
                "Failed to read PDFium library for integrity check: {error}"
            ))
        })?;
        if bytes_read == 0 {
            break;
        }
        hasher.update(&buffer[..bytes_read]);
    }
    let digest = hasher.finalize();
    let mut actual = String::with_capacity(64);
    for byte in digest {
        actual.push(HEX[usize::from(byte >> 4)] as char);
        actual.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    if !actual.eq_ignore_ascii_case(expected_hex) {
        return Err(PdfError::PlatformError(format!(
            "PDFium library SHA-256 mismatch: expected {expected_hex}, got {actual}"
        )));
    }
    Ok(())
}

#[cfg(windows)]
fn open_verified_windows_library(
    path: &Path,
    expected_hex: &str,
) -> Result<std::fs::File, PdfError> {
    use std::os::windows::fs::OpenOptionsExt;

    if !is_safe_regular_library_file(path) {
        return Err(PdfError::PlatformError(
            "Sibling PDFium library must be a regular non-symlink file".into(),
        ));
    }

    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|error| {
            PdfError::PlatformError(format!(
                "Failed to open PDFium library for integrity check: {error}"
            ))
        })?;

    let meta = file.metadata().map_err(|error| {
        PdfError::PlatformError(format!(
            "Failed to inspect PDFium library handle metadata: {error}"
        ))
    })?;
    if !is_safe_regular_metadata(&meta) {
        return Err(PdfError::PlatformError(
            "Sibling PDFium library must be a regular non-symlink file".into(),
        ));
    }

    verify_reader_sha256(&mut file, expected_hex)?;
    Ok(file)
}

/// Computes the SHA-256 digest of `path` and verifies it matches `expected_hex` (case-insensitive).
///
/// # Errors
///
/// Returns [`PdfError::PlatformError`] if the file cannot be read or the digest does not match.
#[doc(hidden)]
pub fn verify_library_sha256(path: &Path, expected_hex: &str) -> Result<(), PdfError> {
    #[cfg(windows)]
    {
        open_verified_windows_library(path, expected_hex).map(|_| ())
    }
    #[cfg(not(windows))]
    {
        if !is_safe_regular_library_file(path) {
            return Err(PdfError::PlatformError(
                "Sibling PDFium library must be a regular non-symlink file".into(),
            ));
        }
        let mut file = std::fs::File::open(path).map_err(|error| {
            PdfError::PlatformError(format!(
                "Failed to open PDFium library for integrity check: {error}"
            ))
        })?;
        let meta = file.metadata().map_err(|error| {
            PdfError::PlatformError(format!(
                "Failed to inspect PDFium library handle metadata: {error}"
            ))
        })?;
        if !is_safe_regular_metadata(&meta) {
            return Err(PdfError::PlatformError(
                "Sibling PDFium library must be a regular non-symlink file".into(),
            ));
        }
        verify_reader_sha256(&mut file, expected_hex)
    }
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
    #[cfg(windows)]
    let _locked_dll =
        open_verified_windows_library(&library_path, EXPECTED_WINDOWS_PDFIUM_DLL_SHA256)?;
    let bindings = Pdfium::bind_to_library(library_path).map_err(|error| {
        PdfError::PlatformError(format!("Failed to bind PDFium library: {error}"))
    })?;
    #[cfg(windows)]
    drop(_locked_dll);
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
        let fake_exe = bin_dir.join("barepdf.exe");
        fs::write(&fake_exe, b"").expect("write fake exe");

        let dll_name = "pdfium.dll";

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

        #[cfg(windows)]
        let created_link = std::os::windows::fs::symlink_file(&target, &link_path).is_ok();
        #[cfg(not(windows))]
        let created_link = false;

        if created_link {
            assert!(!is_safe_regular_library_file(&link_path));
            assert_eq!(
                resolve_pdfium_library_path_with_policy(&fake_exe, "pdfium.dll", false),
                None
            );
        }
    }

    #[test]
    fn priority_ffi_gate_fails_closed_on_guard_panic() {
        let gate = std::sync::Arc::new(PriorityFfiGate::new());
        assert!(!gate.is_poisoned());
        let g = std::sync::Arc::clone(&gate);
        let handle = std::thread::spawn(move || {
            let _guard = g.acquire(FfiPriority::Background).expect("acquire");
            panic!("simulated panic holding gate");
        });
        assert!(handle.join().is_err());
        assert!(gate.is_poisoned());
        assert!(matches!(
            gate.acquire(FfiPriority::Interactive),
            Err(PdfError::PlatformError(_))
        ));
        assert!(matches!(
            gate.acquire(FfiPriority::Background),
            Err(PdfError::PlatformError(_))
        ));
    }

    #[test]
    fn verify_library_sha256_accepts_matching_digest_and_rejects_mismatch() {
        let temp = tempdir().expect("create temp dir");
        let fake_dll = temp.path().join("pdfium.dll");
        fs::write(&fake_dll, b"barepdf-test-dll").expect("write fake dll");

        // SHA-256("barepdf-test-dll")
        let mut hasher = Sha256::new();
        hasher.update(b"barepdf-test-dll");
        let expected = hasher
            .finalize()
            .iter()
            .fold(String::with_capacity(64), |mut out, b| {
                use std::fmt::Write as _;
                let _ = write!(out, "{b:02x}");
                out
            });

        assert!(verify_library_sha256(&fake_dll, &expected).is_ok());
        assert!(verify_library_sha256(&fake_dll, &expected.to_uppercase()).is_ok());
        assert!(matches!(
            verify_library_sha256(&fake_dll, &"0".repeat(64)),
            Err(PdfError::PlatformError(_))
        ));
    }

    #[cfg(windows)]
    #[test]
    fn open_verified_windows_library_holds_read_share_lock_until_dropped() {
        let temp = tempdir().expect("create temp dir");
        let fake_dll = temp.path().join("pdfium.dll");
        fs::write(&fake_dll, b"barepdf-lock-test").expect("write fake dll");

        let mut hasher = Sha256::new();
        hasher.update(b"barepdf-lock-test");
        let expected = hasher
            .finalize()
            .iter()
            .fold(String::with_capacity(64), |mut out, b| {
                use std::fmt::Write as _;
                let _ = write!(out, "{b:02x}");
                out
            });

        let locked = open_verified_windows_library(&fake_dll, &expected)
            .expect("open verified windows library");
        assert!(
            fs::OpenOptions::new().write(true).open(&fake_dll).is_err(),
            "concurrent write must be blocked while verified DLL handle is held"
        );
        drop(locked);
        assert!(
            fs::OpenOptions::new().write(true).open(&fake_dll).is_ok(),
            "write access is restored after handle drop"
        );
    }
}
