#[cfg(panic = "abort")]
compile_error!(
    "barepdf-platform-windows FFI callbacks require panic = \"unwind\" across Win32 ABI boundaries"
);

use barepdf_platform::PlatformError;
use raw_window_handle::{RawWindowHandle, WindowHandle};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Mutex, MutexGuard, OnceLock};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW, VS_FIXEDFILEINFO,
};
use windows_sys::Win32::UI::Shell::{
    DragAcceptFiles, DragFinish, DragQueryFileW, ShellExecuteW, HDROP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, DefWindowProcW, GetWindowLongPtrW, SetWindowLongPtrW, GWLP_WNDPROC,
    SW_SHOWNORMAL, WM_DROPFILES, WM_NCDESTROY, WNDPROC,
};

mod printing;
pub(crate) use printing::{
    create_direct_printer_device, show_print_dialog, DialogPrinter, PrinterDevice, PrinterJob,
};

struct DropTarget {
    sender: SyncSender<Vec<PathBuf>>,
    previous_window_proc: isize,
    processing: bool,
}

static DROP_TARGETS: OnceLock<Mutex<HashMap<usize, DropTarget>>> = OnceLock::new();

fn lock_targets_mutex(
    targets: &Mutex<HashMap<usize, DropTarget>>,
) -> (MutexGuard<'_, HashMap<usize, DropTarget>>, bool) {
    match targets.lock() {
        Ok(guard) => (guard, false),
        Err(poisoned) => {
            tracing::warn!("DROP_TARGETS mutex was poisoned; recovering registry");
            (poisoned.into_inner(), true)
        }
    }
}

fn lock_drop_targets() -> MutexGuard<'static, HashMap<usize, DropTarget>> {
    let targets = DROP_TARGETS.get_or_init(Default::default);
    lock_targets_mutex(targets).0
}

fn lock_existing_drop_targets() -> Option<MutexGuard<'static, HashMap<usize, DropTarget>>> {
    DROP_TARGETS
        .get()
        .map(|targets| lock_targets_mutex(targets).0)
}

const MAX_DROP_FILES: u32 = 64;
const MAX_DROP_PATH_UNITS: usize = 32_768;

struct HdropGuard<F: FnOnce(HDROP)> {
    handle: HDROP,
    finish: Option<F>,
}

impl<F: FnOnce(HDROP)> HdropGuard<F> {
    const fn new(handle: HDROP, finish: F) -> Self {
        Self {
            handle,
            finish: Some(finish),
        }
    }

    const fn as_raw(&self) -> HDROP {
        self.handle
    }
}

impl<F: FnOnce(HDROP)> Drop for HdropGuard<F> {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            if let Some(finish) = self.finish.take() {
                finish(self.handle);
            }
        }
    }
}

struct ReentrancyGuard(usize);

impl Drop for ReentrancyGuard {
    fn drop(&mut self) {
        let mut targets = lock_drop_targets();
        if let Some(target) = targets.get_mut(&self.0) {
            target.processing = false;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DropError {
    UnexpectedMessage(u32),
    TooManyFiles(u32),
    InvalidPathLength,
    Allocation,
    PathLengthMismatch { expected: usize, actual: usize },
    TargetsUnavailable,
    TargetMissing,
    QueueFull,
    ChannelDisconnected,
}

fn finish_hdrop(hdrop: HDROP) {
    // SAFETY: WM_DROPFILES transferred this non-null HDROP to the window procedure on its
    // dispatch thread. HdropGuard calls finish_hdrop at most once and never uses it afterward.
    unsafe { DragFinish(hdrop) };
}

pub(crate) fn executable_file_version_words(path: &Path) -> Result<(u32, u32), PlatformError> {
    let path = wide_null(path.as_os_str());
    let mut ignored = 0_u32;
    // SAFETY: `path` is a live NUL-terminated UTF-16 allocation for the full call. `ignored` is a
    // valid writable u32 pointer. This metadata query has no thread-affinity requirement.
    let byte_len = unsafe { GetFileVersionInfoSizeW(path.as_ptr(), &raw mut ignored) };
    if byte_len == 0 {
        return Err(PlatformError::Windows {
            operation: "Could not inspect Windows file version metadata",
            // SAFETY: GetLastError has no preconditions and is read immediately after failure.
            code: unsafe { windows_sys::Win32::Foundation::GetLastError() },
        });
    }
    let word_size = std::mem::size_of::<usize>();
    let word_len = (byte_len as usize)
        .checked_add(word_size - 1)
        .map(|size| size / word_size)
        .ok_or(PlatformError::InvalidData {
            operation: "Could not read Windows file version metadata",
            reason: "metadata size overflow",
        })?;
    let mut buffer = vec![0_usize; word_len];
    // SAFETY: `buffer` is aligned and writable for at least `byte_len` bytes, and both it and the
    // NUL-terminated path stay alive for the call. This metadata read is thread-independent.
    let read =
        unsafe { GetFileVersionInfoW(path.as_ptr(), 0, byte_len, buffer.as_mut_ptr().cast()) };
    if read == 0 {
        return Err(PlatformError::Windows {
            operation: "Could not read Windows file version metadata",
            // SAFETY: GetLastError has no preconditions and is read immediately after failure.
            code: unsafe { windows_sys::Win32::Foundation::GetLastError() },
        });
    }

    let root = ['\\' as u16, 0];
    let mut value = std::ptr::null_mut();
    let mut value_len = 0_u32;
    // SAFETY: `buffer` contains data initialized by GetFileVersionInfoW and stays alive while the
    // returned borrowed pointer is inspected. `root` is NUL-terminated; output pointers are valid.
    // VerQueryValueW has no thread-affinity requirement.
    let queried = unsafe {
        VerQueryValueW(
            buffer.as_ptr().cast(),
            root.as_ptr(),
            &raw mut value,
            &raw mut value_len,
        )
    };
    let value_len = usize::try_from(value_len).map_err(|_| PlatformError::InvalidData {
        operation: "Could not read Windows file version metadata",
        reason: "metadata length exceeds the supported range",
    })?;
    if queried == 0 {
        return Err(PlatformError::InvalidData {
            operation: "Could not read Windows file version metadata",
            reason: "metadata root is missing or truncated",
        });
    }
    // SAFETY: Successful VerQueryValueW returned a pointer within the live `buffer` allocation
    // whose length is `value_len` bytes.
    unsafe { read_fixed_file_info(value, value_len) }
}

/// Reads and validates a `VS_FIXEDFILEINFO` structure from a potentially unaligned pointer.
///
/// # Safety
///
/// If `value` is non-null and `value_len >= size_of::<VS_FIXEDFILEINFO>()`, `value` must be
/// valid for reads of `size_of::<VS_FIXEDFILEINFO>()` bytes for the duration of this call.
unsafe fn read_fixed_file_info(
    value: *const std::ffi::c_void,
    value_len: usize,
) -> Result<(u32, u32), PlatformError> {
    if value.is_null() || value_len < std::mem::size_of::<VS_FIXEDFILEINFO>() {
        return Err(PlatformError::InvalidData {
            operation: "Could not read Windows file version metadata",
            reason: "metadata root is missing or truncated",
        });
    }
    // SAFETY: Caller guarantees `value` is valid for reads of at least `size_of::<VS_FIXEDFILEINFO>()`
    // bytes. `read_unaligned` avoids assuming PE resource section alignment for `VS_FIXEDFILEINFO`.
    let info = unsafe { value.cast::<VS_FIXEDFILEINFO>().read_unaligned() };
    if info.dwSignature != 0xFEEF_04BD {
        return Err(PlatformError::InvalidData {
            operation: "Could not read Windows file version metadata",
            reason: "metadata signature is invalid",
        });
    }
    Ok((info.dwFileVersionMS, info.dwFileVersionLS))
}

pub(crate) fn open_url(url: &str) -> Result<(), PlatformError> {
    crate::shell::validate_url(url)?;
    let url = wide_null(OsStr::new(url));
    let verb = wide_null(OsStr::new("open"));
    // SAFETY: `verb` and `url` are live NUL-terminated UTF-16 allocations. Remaining optional
    // pointers are null by contract. ShellExecuteW may run on this calling thread.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            url.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.addr() <= 32 {
        return Err(PlatformError::Windows {
            operation: "Could not open URL",
            code: u32::try_from(result.addr()).unwrap_or_default(),
        });
    }
    Ok(())
}

pub(crate) fn install_file_drop(window: WindowHandle<'_>) -> Option<Receiver<Vec<PathBuf>>> {
    let hwnd = win32_hwnd(window.as_raw()).and_then(non_null_hwnd)?;
    // SAFETY: `WindowHandle` guarantees a live handle. Win32WindowHandle additionally requires
    // that the HWND belongs to the current thread, satisfying window-procedure registration.
    unsafe { register_file_drop(hwnd) }
}

fn win32_hwnd(window: RawWindowHandle) -> Option<HWND> {
    if let RawWindowHandle::Win32(handle) = window {
        Some(handle.hwnd.get() as HWND)
    } else {
        None
    }
}

fn non_null_hwnd(hwnd: HWND) -> Option<HWND> {
    (!hwnd.is_null()).then_some(hwnd)
}

fn reconcile_previous_window_proc(
    targets: &Mutex<HashMap<usize, DropTarget>>,
    hwnd_key: usize,
    previous_window_proc: isize,
) -> bool {
    let (mut guard, was_poisoned) = lock_targets_mutex(targets);
    if was_poisoned {
        guard.remove(&hwnd_key);
        return false;
    }
    if let Some(target) = guard.get_mut(&hwnd_key) {
        target.previous_window_proc = previous_window_proc;
        true
    } else {
        guard.remove(&hwnd_key);
        false
    }
}

unsafe fn register_file_drop(hwnd: HWND) -> Option<Receiver<Vec<PathBuf>>> {
    if hwnd.is_null() {
        return None;
    }
    let hwnd_key = hwnd.addr();
    let drop_proc_addr = drop_window_proc as *const () as isize;
    let targets = DROP_TARGETS.get_or_init(Default::default);

    // Double registration guard: reject if HWND is already registered.
    // Pre-insert the expected previous procedure before calling SetWindowLongPtrW, then release
    // the mutex so synchronous messages dispatched during subclass installation both forward to
    // the real previous procedure and do not self-deadlock.
    let (sender, receiver) = mpsc::sync_channel(8);
    let expected_previous_proc = {
        let mut guard = lock_targets_mutex(targets).0;
        if guard.contains_key(&hwnd_key) {
            return None;
        }
        // SAFETY: Caller supplies a live owner-thread HWND. GetWindowLongPtrW only reads the
        // window's current procedure pointer without dispatching messages.
        let current_proc = unsafe { GetWindowLongPtrW(hwnd, GWLP_WNDPROC) };
        if current_proc == 0 || current_proc == drop_proc_addr {
            return None;
        }
        guard.insert(
            hwnd_key,
            DropTarget {
                sender,
                previous_window_proc: current_proc,
                processing: false,
            },
        );
        current_proc
    };

    // SAFETY: Caller supplies a live owner-thread HWND. Callback uses the system ABI and remains
    // linked for the process lifetime. Stored previous procedure is restored if registration fails
    // and otherwise forwarded until WM_NCDESTROY removes registry state.
    let previous_window_proc = unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, drop_proc_addr) };
    if previous_window_proc == 0 || previous_window_proc == drop_proc_addr {
        let _ = take_previous_window_proc(hwnd);
        return None;
    }

    if previous_window_proc != expected_previous_proc
        && !reconcile_previous_window_proc(targets, hwnd_key, previous_window_proc)
    {
        // SAFETY: Registry reconciliation failed or lock was poisoned after subclassing;
        // restore the original procedure on the owner thread.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, previous_window_proc) };
        return None;
    }

    // SAFETY: Caller guarantees the HWND remains live and this runs on its owner thread. Passing
    // TRUE only changes shell drop acceptance; no borrowed pointer escapes.
    unsafe { DragAcceptFiles(hwnd, 1) };
    Some(receiver)
}

unsafe extern "system" fn drop_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: Windows invokes `drop_window_proc` on the HWND's dispatch thread with valid
        // message arguments; `drop_window_proc_impl` upholds the same callback preconditions.
        unsafe { drop_window_proc_impl(hwnd, message, wparam, lparam) }
    }));

    result.unwrap_or(0)
}

unsafe fn drop_window_proc_impl(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCDESTROY {
        let previous_window_proc = take_previous_window_proc(hwnd);
        // SAFETY: Windows invokes this callback on the HWND's dispatch thread. The procedure was
        // captured from this same live HWND and remains valid through current message dispatch.
        return unsafe {
            forward_previous_or_default(previous_window_proc, hwnd, message, wparam, lparam)
        };
    }

    if message == WM_DROPFILES {
        handle_drop_message_guarded(hwnd, wparam);
        return 0;
    }

    // SAFETY: Windows supplied all message arguments to this callback on the HWND's dispatch
    // thread. Registry lookup retains only the previous procedure captured from that HWND.
    unsafe { forward_window_proc(hwnd, message, wparam, lparam) }
}

fn handle_drop_message_guarded(hwnd: HWND, wparam: WPARAM) {
    handle_drop_message_guarded_with(hwnd, wparam, finish_hdrop, |target_hwnd, drop_handle| {
        handle_drop_message(target_hwnd, WM_DROPFILES, drop_handle)
    });
}

fn handle_drop_message_guarded_with<F, H>(hwnd: HWND, wparam: WPARAM, finish: F, handler: H)
where
    F: FnOnce(HDROP),
    H: FnOnce(HWND, HDROP) -> Result<(), DropError>,
{
    let drop_guard = HdropGuard::new(wparam as HDROP, finish);
    let hwnd_key = hwnd.addr();
    // Reentrancy guard: prevent concurrent or reentrant drop processing on the same HWND
    {
        let mut targets = lock_drop_targets();
        let Some(target) = targets.get_mut(&hwnd_key) else {
            return;
        };
        if target.processing {
            return;
        }
        target.processing = true;
    }

    let _guard = ReentrancyGuard(hwnd_key);

    if let Err(error) = handler(hwnd, drop_guard.as_raw()) {
        tracing::warn!(?error, "Ignoring Windows file drop event");
    }
}

fn handle_drop_message(hwnd: HWND, message: u32, drop_handle: HDROP) -> Result<(), DropError> {
    if message != WM_DROPFILES {
        return Err(DropError::UnexpectedMessage(message));
    }

    // SAFETY: For WM_DROPFILES, Windows supplies a live HDROP owned by the caller's HdropGuard.
    // Null output buffer with size zero requests only item count and writes through no pointer.
    let count = unsafe { DragQueryFileW(drop_handle, u32::MAX, std::ptr::null_mut(), 0) };
    if count > MAX_DROP_FILES {
        return Err(DropError::TooManyFiles(count));
    }
    let capacity = usize::try_from(count).map_err(|_| DropError::TooManyFiles(count))?;
    let mut paths = Vec::new();
    paths
        .try_reserve(capacity)
        .map_err(|_| DropError::Allocation)?;
    for index in 0..count {
        // SAFETY: `index` is below count reported for this still-live HDROP. Null output buffer and
        // zero size request length only; no pointer is written and callback thread is unchanged.
        let length = unsafe { DragQueryFileW(drop_handle, index, std::ptr::null_mut(), 0) };
        let length = usize::try_from(length).map_err(|_| DropError::InvalidPathLength)?;
        let buffer_len = length
            .checked_add(1)
            .filter(|len| *len <= MAX_DROP_PATH_UNITS)
            .ok_or(DropError::InvalidPathLength)?;
        let mut buffer = Vec::new();
        buffer
            .try_reserve_exact(buffer_len)
            .map_err(|_| DropError::Allocation)?;
        buffer.resize(buffer_len, 0);
        let buffer_len_u32 =
            u32::try_from(buffer.len()).map_err(|_| DropError::InvalidPathLength)?;
        // SAFETY: `buffer` is live and writable for exactly `buffer_len_u32` UTF-16 units. `index`
        // belongs to this live HDROP; no alias accesses the buffer during the owner-thread call.
        let copied =
            unsafe { DragQueryFileW(drop_handle, index, buffer.as_mut_ptr(), buffer_len_u32) };
        let copied = usize::try_from(copied).map_err(|_| DropError::InvalidPathLength)?;
        if copied != length {
            return Err(DropError::PathLengthMismatch {
                expected: length,
                actual: copied,
            });
        }
        buffer.truncate(length);
        paths.push(PathBuf::from(String::from_utf16_lossy(&buffer)));
    }
    let sender = {
        let targets = lock_existing_drop_targets().ok_or(DropError::TargetsUnavailable)?;
        targets
            .get(&hwnd.addr())
            .ok_or(DropError::TargetMissing)?
            .sender
            .clone()
    };
    sender.try_send(paths).map_err(|error| match error {
        mpsc::TrySendError::Full(_) => DropError::QueueFull,
        mpsc::TrySendError::Disconnected(_) => DropError::ChannelDisconnected,
    })
}

unsafe fn forward_window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let previous_window_proc = lock_existing_drop_targets().and_then(|targets| {
        targets
            .get(&hwnd.addr())
            .map(|target| target.previous_window_proc)
    });
    // SAFETY: Caller is the active Windows callback for this HWND on its dispatch thread. Stored
    // procedure was captured from the same HWND and remains valid while registry entry is present.
    unsafe { forward_previous_or_default(previous_window_proc, hwnd, message, wparam, lparam) }
}

fn take_previous_window_proc(hwnd: HWND) -> Option<isize> {
    lock_existing_drop_targets().and_then(|mut targets| {
        targets
            .remove(&hwnd.addr())
            .map(|target| target.previous_window_proc)
    })
}

/// Converts a stored `GWLP_WNDPROC` integer into a `WNDPROC`.
///
/// # Safety
/// If `raw != 0`, `raw` must be a valid window procedure pointer exposed by `SetWindowLongPtrW`
/// or `GetWindowLongPtrW` for the target window with `"system"` ABI and process lifetime.
unsafe fn as_wndproc(raw: isize) -> WNDPROC {
    const {
        assert!(std::mem::size_of::<isize>() == std::mem::size_of::<WNDPROC>());
    }
    if raw == 0 {
        return None;
    }
    let ptr = std::ptr::with_exposed_provenance::<()>(raw as usize);
    // SAFETY: Caller guarantees non-zero `raw` is a valid `WNDPROC` function pointer exposed by
    // `SetWindowLongPtrW`/`GetWindowLongPtrW`; `with_exposed_provenance` reconstructs the exposed
    // pointer provenance, size parity with `WNDPROC` is verified above, and `WNDPROC` is
    // `Option<unsafe extern "system" fn(...)>` with null-pointer representation for `None`.
    Some(unsafe {
        std::mem::transmute::<
            *const (),
            unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
        >(ptr)
    })
}

unsafe fn forward_previous_or_default(
    previous_window_proc: Option<isize>,
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let previous = previous_window_proc.and_then(|raw| {
        // SAFETY: `raw` came directly from `SetWindowLongPtrW` for this live HWND and remains
        // valid on the window's dispatch thread.
        unsafe { as_wndproc(raw) }
    });
    match previous {
        Some(previous) => {
            // SAFETY: Procedure identity and HWND/message/thread invariants are established above;
            // all arguments are forwarded unchanged from Windows.
            unsafe { CallWindowProcW(Some(previous), hwnd, message, wparam, lparam) }
        }
        None => {
            // SAFETY: Windows supplied this live HWND and message tuple to its callback on the
            // window's dispatch thread; no Rust pointers or references cross this call.
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
    }
}

fn wide_null(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::{non_null_hwnd, take_previous_window_proc, win32_hwnd, DropTarget, DROP_TARGETS};
    use raw_window_handle::{RawWindowHandle, WebWindowHandle};
    use std::sync::mpsc;

    #[test]
    fn null_window_handle_is_rejected() {
        assert!(non_null_hwnd(std::ptr::null_mut()).is_none());
    }

    #[test]
    fn non_windows_handle_is_rejected() {
        assert!(win32_hwnd(RawWindowHandle::Web(WebWindowHandle::new(1))).is_none());
    }

    #[test]
    fn taking_previous_window_proc_removes_its_registry_entry() {
        const TEST_HWND: usize = usize::MAX;
        let (sender, _receiver) = mpsc::sync_channel(1);
        let targets = DROP_TARGETS.get_or_init(Default::default);
        targets.lock().unwrap().insert(
            TEST_HWND,
            DropTarget {
                sender,
                previous_window_proc: 123,
                processing: false,
            },
        );

        assert_eq!(take_previous_window_proc(TEST_HWND as _), Some(123));
        assert_eq!(take_previous_window_proc(TEST_HWND as _), None);
    }

    #[test]
    fn double_registration_is_prevented() {
        const TEST_HWND: usize = 0x5555;
        let (sender, _receiver) = mpsc::sync_channel(1);
        let targets = DROP_TARGETS.get_or_init(Default::default);
        targets.lock().unwrap().insert(
            TEST_HWND,
            DropTarget {
                sender,
                previous_window_proc: 123,
                processing: false,
            },
        );

        // Attempting to register the same HWND that is already in DROP_TARGETS must fail (return None)
        // SAFETY: `TEST_HWND` is already present in `DROP_TARGETS`, so `register_file_drop` returns
        // `None` before invoking any Win32 API on the synthetic handle.
        assert!(unsafe { super::register_file_drop(TEST_HWND as _) }.is_none());

        // Clean up
        take_previous_window_proc(TEST_HWND as _);
    }

    #[test]
    fn drop_window_proc_catches_unwind_and_returns_safe_lresult() {
        // Calling drop_window_proc on a null HWND or invalid message must safely catch any panic and return 0
        // SAFETY: Testing that `drop_window_proc` handles an unregistered null HWND with `WM_DROPFILES`
        // without dereferencing invalid pointers or unwinding across the FFI boundary.
        let res = unsafe {
            super::drop_window_proc(std::ptr::null_mut(), 0x0233 /* WM_DROPFILES */, 0, 0)
        };
        assert_eq!(res, 0);
    }

    #[test]
    fn as_wndproc_rejects_zero_and_converts_valid_proc_pointer() {
        // SAFETY: Zero never represents a function pointer and returns `None` before conversion.
        assert!(unsafe { super::as_wndproc(0) }.is_none());

        let proc_raw = super::drop_window_proc as *const () as isize;
        // SAFETY: `drop_window_proc` is a static `"system"` ABI function pointer with `WNDPROC` signature.
        assert!(unsafe { super::as_wndproc(proc_raw) }.is_some());
    }

    #[test]
    fn read_fixed_file_info_reads_unaligned_buffer() {
        use std::mem::{align_of, size_of};
        use windows_sys::Win32::Storage::FileSystem::VS_FIXEDFILEINFO;

        let info_size = size_of::<VS_FIXEDFILEINFO>();
        let word_count = (info_size + 1).div_ceil(size_of::<u64>());
        let mut backing = vec![0_u64; word_count];
        // SAFETY: `backing` is at least `info_size + 1` bytes, so offset 1 fits `VS_FIXEDFILEINFO`.
        let unaligned_ptr = unsafe { backing.as_mut_ptr().cast::<u8>().add(1) };
        assert_ne!(
            (unaligned_ptr as usize) % align_of::<VS_FIXEDFILEINFO>(),
            0,
            "test pointer must be misaligned"
        );

        // SAFETY: Zeroed `VS_FIXEDFILEINFO` is a plain C aggregate.
        let mut info = unsafe { std::mem::zeroed::<VS_FIXEDFILEINFO>() };
        info.dwSignature = 0xFEEF_04BD;
        info.dwFileVersionMS = 0x0001_0002;
        info.dwFileVersionLS = 0x0003_0004;

        // SAFETY: `unaligned_ptr` has `info_size` writable bytes remaining in `backing`.
        unsafe {
            unaligned_ptr
                .cast::<VS_FIXEDFILEINFO>()
                .write_unaligned(info);
        }

        // SAFETY: `unaligned_ptr` points to a valid `VS_FIXEDFILEINFO` inside `backing`.
        let words = unsafe { super::read_fixed_file_info(unaligned_ptr.cast(), info_size) }
            .expect("unaligned VS_FIXEDFILEINFO should decode");
        assert_eq!(words, (0x0001_0002, 0x0003_0004));
    }

    #[test]
    fn read_fixed_file_info_rejects_null_truncated_and_bad_signature() {
        use std::mem::size_of;
        use windows_sys::Win32::Storage::FileSystem::VS_FIXEDFILEINFO;

        // SAFETY: Null pointer is rejected before any read occurs.
        assert!(unsafe { super::read_fixed_file_info(std::ptr::null(), 128) }.is_err());

        // SAFETY: Zeroed `VS_FIXEDFILEINFO` is a plain C aggregate.
        let bad = unsafe { std::mem::zeroed::<VS_FIXEDFILEINFO>() };
        let bad_ptr = (&raw const bad).cast();
        // SAFETY: `bad_ptr` points to `bad`, and truncated length is rejected before reading.
        let truncated_res =
            unsafe { super::read_fixed_file_info(bad_ptr, size_of::<VS_FIXEDFILEINFO>() - 1) };
        assert!(truncated_res.is_err());

        // SAFETY: `bad_ptr` points to a complete `VS_FIXEDFILEINFO` with invalid `dwSignature`.
        let bad_sig_res =
            unsafe { super::read_fixed_file_info(bad_ptr, size_of::<VS_FIXEDFILEINFO>()) };
        assert!(bad_sig_res.is_err());
    }

    #[test]
    fn hdrop_guard_finishes_on_missing_reentrant_and_normal_paths() {
        use std::cell::Cell;

        const TEST_HWND: usize = 0x7777;
        const FAKE_HDROP: usize = 0x1234;

        // 1. Missing target path still calls finish exactly once.
        let finished = Cell::new(0usize);
        let handled = Cell::new(false);
        super::handle_drop_message_guarded_with(
            TEST_HWND as _,
            FAKE_HDROP,
            |_| finished.set(finished.get() + 1),
            |_, _| {
                handled.set(true);
                Ok(())
            },
        );
        assert_eq!(finished.get(), 1);
        assert!(!handled.get());

        // 2. Reentrant (`processing == true`) path still calls finish exactly once.
        let (sender, _receiver) = mpsc::sync_channel(1);
        let targets = DROP_TARGETS.get_or_init(Default::default);
        targets.lock().unwrap().insert(
            TEST_HWND,
            DropTarget {
                sender,
                previous_window_proc: 123,
                processing: true,
            },
        );
        let finished = Cell::new(0usize);
        let handled = Cell::new(false);
        super::handle_drop_message_guarded_with(
            TEST_HWND as _,
            FAKE_HDROP,
            |_| finished.set(finished.get() + 1),
            |_, _| {
                handled.set(true);
                Ok(())
            },
        );
        assert_eq!(finished.get(), 1);
        assert!(!handled.get());

        // 3. Normal path runs handler and finishes exactly once, clearing `processing`.
        targets
            .lock()
            .unwrap()
            .get_mut(&TEST_HWND)
            .expect("entry present")
            .processing = false;
        let finished = Cell::new(0usize);
        let handled = Cell::new(false);
        super::handle_drop_message_guarded_with(
            TEST_HWND as _,
            FAKE_HDROP,
            |_| finished.set(finished.get() + 1),
            |_, _| {
                handled.set(true);
                Ok(())
            },
        );
        assert_eq!(finished.get(), 1);
        assert!(handled.get());
        assert!(
            !targets
                .lock()
                .unwrap()
                .get(&TEST_HWND)
                .expect("entry present")
                .processing
        );

        // 4. Null HDROP never invokes finish.
        let finished = Cell::new(0usize);
        super::handle_drop_message_guarded_with(
            TEST_HWND as _,
            0,
            |_| finished.set(finished.get() + 1),
            |_, _| Ok(()),
        );
        assert_eq!(finished.get(), 0);

        take_previous_window_proc(TEST_HWND as _);
    }

    #[test]
    fn handle_drop_message_rejects_unexpected_message() {
        let result = super::handle_drop_message(std::ptr::null_mut(), 0, std::ptr::null_mut());
        assert_eq!(result, Err(super::DropError::UnexpectedMessage(0)));
    }

    #[test]
    fn lock_targets_mutex_recovers_after_poison() {
        use std::collections::HashMap;
        use std::sync::Mutex;

        let targets = Mutex::new(HashMap::new());
        let (sender, _receiver) = mpsc::sync_channel(1);
        targets.lock().unwrap().insert(
            0x1111,
            DropTarget {
                sender,
                previous_window_proc: 42,
                processing: false,
            },
        );

        std::thread::scope(|s| {
            let _ = s
                .spawn(|| {
                    let _guard = targets.lock().unwrap();
                    panic!("intentional poison");
                })
                .join();
        });
        assert!(targets.is_poisoned());

        let (guard, was_poisoned) = super::lock_targets_mutex(&targets);
        assert!(was_poisoned);
        assert_eq!(guard.get(&0x1111).map(|t| t.previous_window_proc), Some(42));
    }

    #[test]
    fn reconcile_previous_window_proc_clears_stale_entry_on_poison_or_missing() {
        use std::collections::HashMap;
        use std::sync::Mutex;

        const TEST_KEY: usize = 0x2222;
        let targets = Mutex::new(HashMap::new());
        let (sender, _receiver) = mpsc::sync_channel(1);
        targets.lock().unwrap().insert(
            TEST_KEY,
            DropTarget {
                sender,
                previous_window_proc: 100,
                processing: false,
            },
        );

        // Healthy update overwrites stored procedure.
        assert!(super::reconcile_previous_window_proc(
            &targets, TEST_KEY, 200
        ));
        assert_eq!(
            targets
                .lock()
                .unwrap()
                .get(&TEST_KEY)
                .map(|t| t.previous_window_proc),
            Some(200)
        );

        // Missing entry returns false.
        assert!(!super::reconcile_previous_window_proc(
            &targets, 0x3333, 300
        ));

        // Poisoned mutex clears stale `hwnd_key` entry and returns false.
        std::thread::scope(|s| {
            let _ = s
                .spawn(|| {
                    let _guard = targets.lock().unwrap();
                    panic!("intentional poison");
                })
                .join();
        });
        assert!(!super::reconcile_previous_window_proc(
            &targets, TEST_KEY, 400
        ));
        let (guard, _) = super::lock_targets_mutex(&targets);
        assert!(!guard.contains_key(&TEST_KEY));
    }
}
