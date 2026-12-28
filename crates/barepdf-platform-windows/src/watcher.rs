use barepdf_platform::watcher::{
    DocumentFileWatcher as DocumentFileWatcherTrait, FileChangeEvent, DEFAULT_DEBOUNCE_DURATION,
};
use barepdf_platform::PlatformError;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_FAILED, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
    FILE_NOTIFY_CHANGE_CREATION, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE,
};

const WAIT_OBJECT_0: u32 = 0;
const WATCHER_EVENT_QUEUE_CAPACITY: usize = 8;
const WATCHER_STOP_TIMEOUT: Duration = Duration::from_secs(2);

struct OwnedEventHandle(HANDLE);

// SAFETY: Windows manual-reset event handles are thread-safe to signal, wait on, and close.
unsafe impl Send for OwnedEventHandle {}
// SAFETY: Access to Windows kernel event operations is thread-safe.
unsafe impl Sync for OwnedEventHandle {}

impl OwnedEventHandle {
    fn new_manual_reset() -> Result<Self, PlatformError> {
        // SAFETY: `CreateEventW` creates an anonymous manual-reset event initially nonsignaled.
        let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if handle.is_null() {
            // SAFETY: `GetLastError` has no preconditions and is called immediately upon failure.
            let code = unsafe { GetLastError() };
            return Err(PlatformError::Windows {
                operation: "Could not create watcher stop event",
                code,
            });
        }
        Ok(Self(handle))
    }

    fn as_raw(&self) -> HANDLE {
        self.0
    }

    fn signal(&self) {
        // SAFETY: `self.0` is a live Win32 event handle kept open until all owners drop.
        unsafe {
            SetEvent(self.0);
        }
    }
}

impl Drop for OwnedEventHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` was created by `CreateEventW` and is closed once after all owners drop.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

struct OwnedChangeNotificationHandle(HANDLE);

// SAFETY: Change notification handles can be moved to the watcher thread that waits on and
// closes them exclusively.
unsafe impl Send for OwnedChangeNotificationHandle {}

impl OwnedChangeNotificationHandle {
    fn open(dir_wide: &[u16], notify_filter: u32) -> Result<Self, PlatformError> {
        // SAFETY: `dir_wide` is a valid null-terminated UTF-16 string buffer.
        let handle = unsafe {
            FindFirstChangeNotificationW(
                dir_wide.as_ptr(),
                0, // watch only immediate directory, not recursive subtree
                notify_filter,
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            // SAFETY: `GetLastError` has no preconditions and is called immediately upon failure.
            let code = unsafe { GetLastError() };
            return Err(PlatformError::Windows {
                operation: "Could not create directory change notification handle",
                code,
            });
        }
        Ok(Self(handle))
    }

    fn as_raw(&self) -> HANDLE {
        self.0
    }

    fn reset(&self) -> bool {
        // SAFETY: `self.0` is a valid notification handle owned by this wrapper.
        unsafe { FindNextChangeNotification(self.0) != 0 }
    }
}

impl Drop for OwnedChangeNotificationHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` was created by `FindFirstChangeNotificationW` and is closed once on Drop.
        unsafe {
            FindCloseChangeNotification(self.0);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileSnapshot {
    exists: bool,
    modified: Option<std::time::SystemTime>,
    len: u64,
}

impl FileSnapshot {
    fn capture(path: &Path) -> Self {
        match std::fs::metadata(path) {
            Ok(metadata) => Self {
                exists: true,
                modified: metadata.modified().ok(),
                len: metadata.len(),
            },
            Err(_) => Self {
                exists: false,
                modified: None,
                len: 0,
            },
        }
    }

    fn has_changed_from(&self, previous: &Self) -> bool {
        if !self.exists {
            return false;
        }
        if !previous.exists {
            return true;
        }
        self.modified != previous.modified || self.len != previous.len
    }
}

fn wide_null(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

/// Windows file watcher monitoring a target document file for external modifications.
///
/// Uses Win32 directory change notifications with kernel event waiting (0% CPU at idle)
/// and configurable write-completion debouncing.
pub struct WindowsDocumentFileWatcher {
    watched_path: Arc<Mutex<Option<PathBuf>>>,
    debounce: Duration,
    shutdown: Arc<AtomicBool>,
    stop_event: Mutex<Option<Arc<OwnedEventHandle>>>,
    done_receiver: Mutex<Option<Receiver<()>>>,
    thread_handle: Mutex<Option<JoinHandle<()>>>,
    notify_callback: Arc<dyn Fn(FileChangeEvent) + Send + Sync + 'static>,
}

impl WindowsDocumentFileWatcher {
    /// Starts watching `path` with the default debounce duration ([`DEFAULT_DEBOUNCE_DURATION`]).
    /// Returns the watcher instance and a receiver delivering [`FileChangeEvent`]s.
    ///
    /// # Errors
    ///
    /// Returns [`PlatformError`] if the parent directory does not exist or Windows handle
    /// creation fails.
    pub fn new(path: impl AsRef<Path>) -> Result<(Self, Receiver<FileChangeEvent>), PlatformError> {
        Self::with_debounce(path, DEFAULT_DEBOUNCE_DURATION)
    }

    /// Starts watching `path` with a custom debounce duration.
    /// Returns the watcher instance and a receiver delivering [`FileChangeEvent`]s.
    ///
    /// # Errors
    ///
    /// Returns [`PlatformError`] if the parent directory does not exist or Windows handle
    /// creation fails.
    pub fn with_debounce(
        path: impl AsRef<Path>,
        debounce: Duration,
    ) -> Result<(Self, Receiver<FileChangeEvent>), PlatformError> {
        let (tx, rx) = mpsc::sync_channel(WATCHER_EVENT_QUEUE_CAPACITY);
        let callback = Arc::new(move |event| {
            dispatch_watcher_event(&tx, event);
        });
        let watcher = Self::with_callback_internal(path.as_ref(), debounce, callback)?;
        Ok((watcher, rx))
    }

    /// Starts watching `path` with a callback invoked on external modification.
    ///
    /// # Errors
    ///
    /// Returns [`PlatformError`] if the parent directory does not exist or Windows handle
    /// creation fails.
    pub fn with_callback<F>(
        path: impl AsRef<Path>,
        debounce: Duration,
        callback: F,
    ) -> Result<Self, PlatformError>
    where
        F: Fn(FileChangeEvent) + Send + Sync + 'static,
    {
        Self::with_callback_internal(path.as_ref(), debounce, Arc::new(callback))
    }

    fn with_callback_internal(
        path: &Path,
        debounce: Duration,
        callback: Arc<dyn Fn(FileChangeEvent) + Send + Sync + 'static>,
    ) -> Result<Self, PlatformError> {
        let watcher = Self {
            watched_path: Arc::new(Mutex::new(None)),
            debounce,
            shutdown: Arc::new(AtomicBool::new(false)),
            stop_event: Mutex::new(None),
            done_receiver: Mutex::new(None),
            thread_handle: Mutex::new(None),
            notify_callback: callback,
        };

        watcher.start_watching(path)?;
        Ok(watcher)
    }

    fn start_watching(&self, target_path: &Path) -> Result<(), PlatformError> {
        let target_path = if target_path.is_absolute() {
            target_path.to_path_buf()
        } else {
            std::env::current_dir()
                .map_or_else(|_| target_path.to_path_buf(), |cwd| cwd.join(target_path))
        };

        let parent_dir = target_path.parent().ok_or(PlatformError::InvalidData {
            operation: "Watch document",
            reason: "Target path has no valid parent directory",
        })?;

        if !parent_dir.is_dir() {
            return Err(PlatformError::InvalidData {
                operation: "Watch document",
                reason: "Parent directory does not exist or is not a directory",
            });
        }

        let dir_wide = wide_null(parent_dir.as_os_str());
        let notify_filter = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_LAST_WRITE
            | FILE_NOTIFY_CHANGE_SIZE
            | FILE_NOTIFY_CHANGE_CREATION;

        let change_handle = OwnedChangeNotificationHandle::open(&dir_wide, notify_filter)?;
        let stop_event = Arc::new(OwnedEventHandle::new_manual_reset()?);
        self.shutdown.store(false, Ordering::Release);

        let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);
        let debounce = self.debounce;
        let thread_target = target_path.clone();
        let thread_shutdown = Arc::clone(&self.shutdown);
        let thread_stop = Arc::clone(&stop_event);
        let thread_callback = Arc::clone(&self.notify_callback);
        let initial_snapshot = FileSnapshot::capture(&target_path);

        struct DoneSignal(mpsc::SyncSender<()>);
        impl Drop for DoneSignal {
            fn drop(&mut self) {
                let _ = self.0.try_send(());
            }
        }

        let handle = std::thread::Builder::new()
            .name("barepdf-file-watcher".into())
            .spawn(move || {
                let _done = DoneSignal(done_tx);
                run_watcher_loop(
                    &thread_target,
                    &thread_shutdown,
                    &thread_stop,
                    &change_handle,
                    debounce,
                    &thread_callback,
                    initial_snapshot,
                );
            })
            .map_err(|source| PlatformError::Io {
                operation: "Could not spawn file watcher thread",
                source,
            })?;

        // Recover from mutex poison on lifecycle state so newly spawned handles and threads
        // remain tracked and can be cleaned up deterministically during `stop()`.
        *self
            .watched_path
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(target_path);
        *self
            .stop_event
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(stop_event);
        *self
            .done_receiver
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(done_rx);
        *self
            .thread_handle
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(handle);

        Ok(())
    }

    /// Changes the target file being watched.
    ///
    /// # Errors
    ///
    /// Returns [`PlatformError`] if the new target cannot be watched.
    pub fn watch(&self, path: impl AsRef<Path>) -> Result<(), PlatformError> {
        self.stop();
        self.start_watching(path.as_ref())
    }

    /// Stops watching the current file.
    pub fn stop(&self) {
        self.shutdown.store(true, Ordering::Release);
        // Recover from mutex poison on shutdown so kernel handles and worker threads are always
        // signaled and joined/detached rather than leaked.
        *self
            .watched_path
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;

        let stop_handle = self
            .stop_event
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let done_rx = self
            .done_receiver
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let thread = self
            .thread_handle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();

        if let Some(event) = &stop_handle {
            event.signal();
        }
        stop_thread_bounded(done_rx, thread, WATCHER_STOP_TIMEOUT);
        drop(stop_handle);
    }
}

fn dispatch_watcher_event(tx: &mpsc::SyncSender<FileChangeEvent>, event: FileChangeEvent) {
    if let Err(mpsc::TrySendError::Full(_)) = tx.try_send(event) {
        tracing::warn!("Windows file watcher notification queue full; dropping event");
    }
}

fn stop_thread_bounded(
    done_rx: Option<Receiver<()>>,
    thread: Option<JoinHandle<()>>,
    timeout: Duration,
) {
    let Some(th) = thread else {
        return;
    };
    if let Some(rx) = done_rx {
        match rx.recv_timeout(timeout) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = th.join();
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                tracing::warn!(
                    timeout_ms = timeout.as_millis(),
                    "Timed out waiting for Windows file watcher thread to stop; detaching"
                );
            }
        }
    } else {
        let _ = th.join();
    }
}

fn debounce_wait_ms(remaining: Duration) -> u32 {
    u32::try_from(remaining.as_millis())
        .unwrap_or(u32::MAX - 1)
        .clamp(1, u32::MAX - 1)
}

fn run_watcher_loop(
    target_path: &Path,
    shutdown: &AtomicBool,
    stop_event: &OwnedEventHandle,
    change_handle: &OwnedChangeNotificationHandle,
    debounce_duration: Duration,
    callback: &Arc<dyn Fn(FileChangeEvent) + Send + Sync + 'static>,
    mut last_snapshot: FileSnapshot,
) {
    let handles = [stop_event.as_raw(), change_handle.as_raw()];

    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }

        // SAFETY: `handles` contains 2 valid kernel handles. INFINITE wait sleeps with 0% CPU.
        let wait_res = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };

        if wait_res == WAIT_OBJECT_0 || shutdown.load(Ordering::Acquire) {
            // stop_event signaled
            break;
        }
        if wait_res == WAIT_FAILED {
            // SAFETY: `GetLastError` has no preconditions and is read immediately upon failure.
            let code = unsafe { GetLastError() };
            tracing::warn!(error_code = code, "Windows file watcher wait failed");
            break;
        }
        if wait_res != WAIT_OBJECT_0 + 1 {
            tracing::warn!(
                wait_result = wait_res,
                "Windows file watcher exited unexpectedly"
            );
            break;
        }

        if !change_handle.reset() {
            break;
        }

        // Debounce phase: absorb multi-step writes (such as LaTeX/Typst compiler passes)
        let start = Instant::now();
        let max_debounce_deadline = start + Duration::from_millis(2500);
        let mut quiet_deadline = Instant::now() + debounce_duration;
        let mut stop_signaled = false;

        while Instant::now() < quiet_deadline && Instant::now() < max_debounce_deadline {
            if shutdown.load(Ordering::Acquire) {
                stop_signaled = true;
                break;
            }

            let remaining = quiet_deadline.saturating_duration_since(Instant::now());
            let wait_ms = debounce_wait_ms(remaining);

            // SAFETY: `handles` contains 2 valid kernel handles.
            let debounce_res = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, wait_ms) };

            if debounce_res == WAIT_OBJECT_0 || shutdown.load(Ordering::Acquire) {
                stop_signaled = true;
                break;
            } else if debounce_res == WAIT_OBJECT_0 + 1 {
                // Additional change during quiet window; reset quiet window
                let _ = change_handle.reset();
                quiet_deadline = Instant::now() + debounce_duration;
            } else if debounce_res == WAIT_TIMEOUT {
                // Quiet window elapsed without further changes
                break;
            } else if debounce_res == WAIT_FAILED {
                // SAFETY: `GetLastError` has no preconditions and is read immediately upon failure.
                let code = unsafe { GetLastError() };
                tracing::warn!(
                    error_code = code,
                    "Windows file watcher debounce wait failed"
                );
                stop_signaled = true;
                break;
            } else {
                tracing::warn!(
                    wait_result = debounce_res,
                    "Windows file watcher debounce exited unexpectedly"
                );
                stop_signaled = true;
                break;
            }
        }

        if stop_signaled || shutdown.load(Ordering::Acquire) {
            break;
        }

        // Write completion check: if file exists, verify it can be opened for reading
        let mut current_snapshot = FileSnapshot::capture(target_path);
        if current_snapshot.exists {
            for _ in 0..6 {
                if shutdown.load(Ordering::Acquire) {
                    return;
                }
                if std::fs::File::open(target_path).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
                current_snapshot = FileSnapshot::capture(target_path);
            }
        }

        if current_snapshot.has_changed_from(&last_snapshot) {
            last_snapshot = current_snapshot;
            callback(FileChangeEvent::Modified(target_path.to_path_buf()));
        }
    }
}

impl Drop for WindowsDocumentFileWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

impl DocumentFileWatcherTrait for WindowsDocumentFileWatcher {
    fn watched_path(&self) -> Option<PathBuf> {
        // Fail-closed on read if mutex was poisoned: avoid exposing a potentially stale path.
        self.watched_path
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
    }

    fn stop(&mut self) {
        WindowsDocumentFileWatcher::stop(self);
    }
}

pub use WindowsDocumentFileWatcher as DocumentFileWatcher;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use tempfile::tempdir;

    #[test]
    fn watcher_creation_succeeds_and_watched_path_matches() {
        let dir = tempdir().expect("tempdir");
        let file_path = dir.path().join("document.pdf");
        fs::write(&file_path, b"%PDF-1.4 initial content").expect("write file");

        let (watcher, rx) = WindowsDocumentFileWatcher::new(&file_path).expect("create watcher");
        assert_eq!(watcher.watched_path(), Some(file_path.clone()));
        drop(watcher);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn watcher_fails_on_nonexistent_parent_dir() {
        let nonexistent = Path::new("Z:\\nonexistent_dir_12345\\sub\\doc.pdf");
        let result = WindowsDocumentFileWatcher::new(nonexistent);
        assert!(result.is_err());
    }

    #[test]
    fn watcher_detects_in_place_file_modification() {
        let dir = tempdir().expect("tempdir");
        let file_path = dir.path().join("paper.pdf");
        fs::write(&file_path, b"%PDF-1.4 version 1").expect("write initial");

        let debounce = Duration::from_millis(80);
        let (watcher, rx) =
            WindowsDocumentFileWatcher::with_debounce(&file_path, debounce).expect("watcher");

        // Give background watcher thread a brief moment to enter kernel wait
        std::thread::sleep(Duration::from_millis(50));

        // Perform in-place write modification
        {
            let mut f = OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&file_path)
                .expect("open for write");
            f.write_all(b"%PDF-1.4 version 2 modified content")
                .expect("write updated");
            f.flush().expect("flush");
        }

        let event = rx
            .recv_timeout(Duration::from_millis(4000))
            .expect("should receive modification event");
        assert_eq!(event.path(), &file_path);

        drop(watcher);
    }

    #[test]
    fn watcher_detects_atomic_file_replacement() {
        // Typical LaTeX/Typst workflow: compiler generates temp file and renames over target PDF
        let dir = tempdir().expect("tempdir");
        let file_path = dir.path().join("thesis.pdf");
        fs::write(&file_path, b"%PDF-1.4 old thesis").expect("write initial");

        let debounce = Duration::from_millis(80);
        let (watcher, rx) =
            WindowsDocumentFileWatcher::with_debounce(&file_path, debounce).expect("watcher");

        std::thread::sleep(Duration::from_millis(50));

        let temp_build = dir.path().join("thesis.pdf.tmp");
        fs::write(&temp_build, b"%PDF-1.4 newly compiled thesis by typst").expect("compile temp");
        fs::rename(&temp_build, &file_path).expect("atomic rename");

        let event = rx
            .recv_timeout(Duration::from_millis(4000))
            .expect("should receive replacement event");
        assert_eq!(event.path(), &file_path);

        drop(watcher);
    }

    #[test]
    fn watcher_debounces_rapid_writes_into_single_notification() {
        let dir = tempdir().expect("tempdir");
        let file_path = dir.path().join("notes.pdf");
        fs::write(&file_path, b"%PDF-1.4 start").expect("write initial");

        let debounce = Duration::from_millis(150);
        let (watcher, rx) =
            WindowsDocumentFileWatcher::with_debounce(&file_path, debounce).expect("watcher");

        std::thread::sleep(Duration::from_millis(50));

        // Simulate multi-pass compiler writing 4 rapid bursts within debounce window
        for i in 1..=4 {
            fs::write(&file_path, format!("%PDF-1.4 pass {i}")).expect("pass write");
            std::thread::sleep(Duration::from_millis(20));
        }

        // Wait for debounce window to settle and yield notification
        let event = rx
            .recv_timeout(Duration::from_millis(4000))
            .expect("should receive debounced event");
        assert_eq!(event.path(), &file_path);

        // Verify no second notification was queued
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            rx.try_recv().is_err(),
            "rapid writes must coalesce into a single notification"
        );

        drop(watcher);
    }

    #[test]
    fn watcher_ignores_unrelated_files_in_same_directory() {
        let dir = tempdir().expect("tempdir");
        let target_pdf = dir.path().join("report.pdf");
        let aux_file = dir.path().join("report.aux");
        fs::write(&target_pdf, b"%PDF-1.4 report").expect("write target");
        fs::write(&aux_file, b"auxiliary compiler state").expect("write aux");

        let debounce = Duration::from_millis(80);
        let (watcher, rx) =
            WindowsDocumentFileWatcher::with_debounce(&target_pdf, debounce).expect("watcher");

        std::thread::sleep(Duration::from_millis(50));

        // Write to unrelated file in the same directory
        fs::write(&aux_file, b"updated auxiliary state").expect("update aux");

        // Give time for any spurious notification
        std::thread::sleep(Duration::from_millis(250));

        assert!(
            rx.try_recv().is_err(),
            "changes to unrelated files in the same directory must not trigger target watcher"
        );

        drop(watcher);
    }

    #[test]
    fn watcher_can_switch_watched_file() {
        let dir = tempdir().expect("tempdir");
        let file_a = dir.path().join("doc_a.pdf");
        let file_b = dir.path().join("doc_b.pdf");
        fs::write(&file_a, b"%PDF-1.4 doc a").expect("write a");
        fs::write(&file_b, b"%PDF-1.4 doc b").expect("write b");

        let debounce = Duration::from_millis(80);
        let (watcher, rx) =
            WindowsDocumentFileWatcher::with_debounce(&file_a, debounce).expect("watcher");

        std::thread::sleep(Duration::from_millis(50));

        // Switch to watching file_b
        watcher.watch(&file_b).expect("switch target");
        assert_eq!(watcher.watched_path(), Some(file_b.clone()));

        std::thread::sleep(Duration::from_millis(50));

        // Modify file_a (should be ignored now)
        fs::write(&file_a, b"%PDF-1.4 doc a updated").expect("modify a");
        std::thread::sleep(Duration::from_millis(150));
        assert!(rx.try_recv().is_err());

        // Modify file_b (should trigger notification)
        fs::write(&file_b, b"%PDF-1.4 doc b updated").expect("modify b");
        let event = rx
            .recv_timeout(Duration::from_millis(4000))
            .expect("should receive event for new target");
        assert_eq!(event.path(), &file_b);

        drop(watcher);
    }

    #[test]
    fn watcher_stop_cleanly_terminates_worker() {
        let dir = tempdir().expect("tempdir");
        let file_path = dir.path().join("stop_test.pdf");
        fs::write(&file_path, b"%PDF-1.4 initial").expect("write");

        let debounce = Duration::from_millis(80);
        let (watcher, rx) =
            WindowsDocumentFileWatcher::with_debounce(&file_path, debounce).expect("watcher");

        std::thread::sleep(Duration::from_millis(50));

        // Stop the watcher
        watcher.stop();
        assert_eq!(watcher.watched_path(), None);

        // Modifying after stop does not trigger notification
        fs::write(&file_path, b"%PDF-1.4 modified after stop").expect("write after stop");
        std::thread::sleep(Duration::from_millis(200));

        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn debounce_wait_ms_never_truncates_or_returns_infinite() {
        assert_eq!(debounce_wait_ms(Duration::ZERO), 1);
        assert_eq!(debounce_wait_ms(Duration::from_millis(1)), 1);
        assert_eq!(debounce_wait_ms(Duration::from_millis(250)), 250);
        assert_eq!(
            debounce_wait_ms(Duration::from_millis(u64::from(u32::MAX))),
            u32::MAX - 1
        );
        assert_eq!(debounce_wait_ms(Duration::MAX), u32::MAX - 1);
    }

    #[test]
    fn watcher_stop_joins_thread_when_mutexes_are_poisoned() {
        let dir = tempdir().expect("tempdir");
        let file_path = dir.path().join("poison_stop.pdf");
        fs::write(&file_path, b"%PDF-1.4 initial").expect("write");

        let (watcher, _rx) =
            WindowsDocumentFileWatcher::with_debounce(&file_path, Duration::from_millis(50))
                .expect("watcher");

        std::thread::scope(|s| {
            let _ = s
                .spawn(|| {
                    let _g = watcher.stop_event.lock().expect("lock stop_event");
                    panic!("poison stop_event");
                })
                .join();
            let _ = s
                .spawn(|| {
                    let _g = watcher.thread_handle.lock().expect("lock thread_handle");
                    panic!("poison thread_handle");
                })
                .join();
        });
        assert!(watcher.stop_event.is_poisoned());
        assert!(watcher.thread_handle.is_poisoned());

        watcher.stop();
        assert!(watcher.shutdown.load(Ordering::Acquire));
        assert!(watcher
            .stop_event
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none());
        assert!(watcher
            .thread_handle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none());
    }

    #[test]
    fn stop_thread_bounded_returns_after_timeout_when_worker_blocks() {
        let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);
        let (release_tx, release_rx) = mpsc::sync_channel::<()>(1);

        let handle = std::thread::spawn(move || {
            let _ = release_rx.recv();
            let _ = done_tx.try_send(());
        });

        let started = Instant::now();
        stop_thread_bounded(Some(done_rx), Some(handle), Duration::from_millis(40));
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "stop_thread_bounded must not block indefinitely on a hung thread"
        );

        let _ = release_tx.send(());
    }

    #[test]
    fn stop_thread_bounded_joins_when_done_signal_arrives() {
        let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);
        let completed = Arc::new(AtomicBool::new(false));
        let completed_clone = Arc::clone(&completed);

        let handle = std::thread::spawn(move || {
            completed_clone.store(true, Ordering::Release);
            let _ = done_tx.try_send(());
        });

        stop_thread_bounded(Some(done_rx), Some(handle), Duration::from_secs(2));
        assert!(completed.load(Ordering::Acquire));
    }

    #[test]
    fn dispatch_watcher_event_drops_excess_events_when_bounded_queue_is_full() {
        let (tx, rx) = mpsc::sync_channel(WATCHER_EVENT_QUEUE_CAPACITY);
        for i in 0..=WATCHER_EVENT_QUEUE_CAPACITY {
            dispatch_watcher_event(
                &tx,
                FileChangeEvent::Modified(PathBuf::from(format!("doc_{i}.pdf"))),
            );
        }

        for i in 0..WATCHER_EVENT_QUEUE_CAPACITY {
            let received = rx.try_recv().expect("queued event should be present");
            assert_eq!(
                received.path(),
                Path::new(&format!("doc_{i}.pdf")),
                "first {WATCHER_EVENT_QUEUE_CAPACITY} events must be retained in FIFO order"
            );
        }
        assert!(
            rx.try_recv().is_err(),
            "overflowing event beyond bounded capacity must be dropped without blocking"
        );
    }
}
