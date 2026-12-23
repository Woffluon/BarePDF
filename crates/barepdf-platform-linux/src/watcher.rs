use barepdf_platform::watcher::{
    DocumentFileWatcher as DocumentFileWatcherTrait, FileChangeEvent, DEFAULT_DEBOUNCE_DURATION,
};
use barepdf_platform::PlatformError;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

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

struct StopSignal {
    requested: AtomicBool,
    state: Mutex<()>,
    condvar: Condvar,
}

impl StopSignal {
    fn new() -> Self {
        Self {
            requested: AtomicBool::new(false),
            state: Mutex::new(()),
            condvar: Condvar::new(),
        }
    }

    fn is_stopped(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }

    fn request_stop(&self) {
        self.requested.store(true, Ordering::Release);
        let _guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.condvar.notify_all();
    }
}

/// Linux file watcher monitoring a target document file for external modifications.
///
/// Uses a background watcher thread synchronized with a `Condvar` (zero-latency wake on stop)
/// and write-completion debouncing.
pub struct LinuxDocumentFileWatcher {
    watched_path: Arc<Mutex<Option<PathBuf>>>,
    debounce: Duration,
    lifecycle: Mutex<()>,
    stop_signal: Mutex<Option<Arc<StopSignal>>>,
    thread_handle: Mutex<Option<JoinHandle<()>>>,
    notify_callback: Arc<dyn Fn(FileChangeEvent) + Send + Sync + 'static>,
}

impl LinuxDocumentFileWatcher {
    /// Starts watching `path` with [`DEFAULT_DEBOUNCE_DURATION`].
    ///
    /// # Errors
    ///
    /// Returns [`PlatformError`] if the parent directory does not exist or spawning fails.
    pub fn new(path: impl AsRef<Path>) -> Result<(Self, Receiver<FileChangeEvent>), PlatformError> {
        Self::with_debounce(path, DEFAULT_DEBOUNCE_DURATION)
    }

    /// Starts watching `path` with a custom debounce duration.
    ///
    /// # Errors
    ///
    /// Returns [`PlatformError`] if the parent directory does not exist or spawning fails.
    pub fn with_debounce(
        path: impl AsRef<Path>,
        debounce: Duration,
    ) -> Result<(Self, Receiver<FileChangeEvent>), PlatformError> {
        let (tx, rx) = mpsc::channel();
        let callback = Arc::new(move |event| {
            let _ = tx.send(event);
        });
        let watcher = Self::with_callback_internal(path.as_ref(), debounce, callback)?;
        Ok((watcher, rx))
    }

    /// Starts watching `path` with a callback invoked on external modification.
    ///
    /// # Errors
    ///
    /// Returns [`PlatformError`] if the parent directory does not exist or spawning fails.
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
            lifecycle: Mutex::new(()),
            stop_signal: Mutex::new(None),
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

        let stop_signal = Arc::new(StopSignal::new());
        let debounce = self.debounce;
        let thread_target = target_path.clone();
        let thread_stop = Arc::clone(&stop_signal);
        let thread_callback = Arc::clone(&self.notify_callback);
        let initial_snapshot = FileSnapshot::capture(&target_path);

        let handle = std::thread::Builder::new()
            .name("barepdf-linux-file-watcher".into())
            .spawn(move || {
                run_watcher_loop(
                    &thread_target,
                    &thread_stop,
                    debounce,
                    &thread_callback,
                    initial_snapshot,
                );
            })
            .map_err(|source| PlatformError::Io {
                operation: "Could not spawn file watcher thread",
                source,
            })?;

        {
            let mut wp = self
                .watched_path
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *wp = Some(target_path);
        }
        let prev_signal = self
            .stop_signal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(stop_signal);
        let prev_thread = self
            .thread_handle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(handle);

        if let Some(signal) = prev_signal {
            signal.request_stop();
        }
        if let Some(th) = prev_thread {
            let _ = th.join();
        }

        Ok(())
    }

    /// Changes the target file being watched.
    ///
    /// # Errors
    ///
    /// Returns [`PlatformError`] if the new target cannot be watched.
    pub fn watch(&self, path: impl AsRef<Path>) -> Result<(), PlatformError> {
        let _lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.stop_locked();
        self.start_watching(path.as_ref())
    }

    /// Stops watching the current file.
    pub fn stop(&self) {
        let _lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.stop_locked();
    }

    fn stop_locked(&self) {
        {
            let mut wp = self
                .watched_path
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *wp = None;
        }

        let stop_signal = self
            .stop_signal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let thread = self
            .thread_handle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();

        if let Some(signal) = stop_signal {
            signal.request_stop();
        }
        if let Some(th) = thread {
            let _ = th.join();
        }
    }
}

fn wait_for_stop_or_timeout(signal: &StopSignal, timeout: Duration) -> bool {
    if signal.is_stopped() {
        return true;
    }
    let Ok(guard) = signal.state.lock() else {
        return true;
    };
    if signal.is_stopped() {
        return true;
    }
    let Ok((_guard, _)) = signal.condvar.wait_timeout(guard, timeout) else {
        return true;
    };
    signal.is_stopped()
}

fn run_watcher_loop(
    target_path: &Path,
    stop_signal: &StopSignal,
    debounce_duration: Duration,
    callback: &Arc<dyn Fn(FileChangeEvent) + Send + Sync + 'static>,
    mut last_snapshot: FileSnapshot,
) {
    let poll_interval =
        debounce_duration.clamp(Duration::from_millis(25), Duration::from_millis(250));

    loop {
        if wait_for_stop_or_timeout(stop_signal, poll_interval) {
            break;
        }

        let mut latest_snapshot = FileSnapshot::capture(target_path);
        if !latest_snapshot.has_changed_from(&last_snapshot) {
            continue;
        }

        // Debounce rapid consecutive writes before notifying.
        let start = Instant::now();
        let max_deadline = start + Duration::from_millis(2500).max(debounce_duration);
        let mut quiet_deadline = Instant::now() + debounce_duration;
        let step = debounce_duration.clamp(Duration::from_millis(15), Duration::from_millis(50));

        while Instant::now() < quiet_deadline && Instant::now() < max_deadline {
            let remaining = quiet_deadline.saturating_duration_since(Instant::now());
            if wait_for_stop_or_timeout(stop_signal, remaining.min(step)) {
                return;
            }
            let current = FileSnapshot::capture(target_path);
            if current != latest_snapshot {
                latest_snapshot = current;
                quiet_deadline = Instant::now() + debounce_duration;
            }
        }

        // Verify the file is readable after atomic rename or compiler flush.
        if latest_snapshot.exists {
            for _ in 0..6 {
                if std::fs::File::open(target_path).is_ok() {
                    break;
                }
                if wait_for_stop_or_timeout(stop_signal, Duration::from_millis(50)) {
                    return;
                }
                latest_snapshot = FileSnapshot::capture(target_path);
            }
        }

        if latest_snapshot.has_changed_from(&last_snapshot) {
            last_snapshot = latest_snapshot;
            callback(FileChangeEvent::Modified(target_path.to_path_buf()));
        }
    }
}

impl Drop for LinuxDocumentFileWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

impl DocumentFileWatcherTrait for LinuxDocumentFileWatcher {
    fn watched_path(&self) -> Option<PathBuf> {
        self.watched_path
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn stop(&mut self) {
        LinuxDocumentFileWatcher::stop(self);
    }
}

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

        let (watcher, rx) = LinuxDocumentFileWatcher::new(&file_path).expect("create watcher");
        assert_eq!(watcher.watched_path(), Some(file_path));
        drop(watcher);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn watcher_fails_on_nonexistent_parent_dir() {
        let nonexistent = Path::new("/nonexistent_dir_12345_barepdf/sub/doc.pdf");
        let result = LinuxDocumentFileWatcher::new(nonexistent);
        assert!(result.is_err());
    }

    #[test]
    fn watcher_detects_in_place_file_modification() {
        let dir = tempdir().expect("tempdir");
        let file_path = dir.path().join("paper.pdf");
        fs::write(&file_path, b"%PDF-1.4 version 1").expect("write initial");

        let debounce = Duration::from_millis(60);
        let (watcher, rx) =
            LinuxDocumentFileWatcher::with_debounce(&file_path, debounce).expect("watcher");

        std::thread::sleep(Duration::from_millis(40));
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
            .recv_timeout(Duration::from_millis(3000))
            .expect("should receive modification event");
        assert_eq!(event.path(), &file_path);
        drop(watcher);
    }

    #[test]
    fn watcher_detects_atomic_file_replacement_and_ignores_siblings() {
        let dir = tempdir().expect("tempdir");
        let file_path = dir.path().join("thesis.pdf");
        let aux_file = dir.path().join("thesis.aux");
        fs::write(&file_path, b"%PDF-1.4 old thesis").expect("write initial");
        fs::write(&aux_file, b"aux1").expect("write aux");

        let debounce = Duration::from_millis(60);
        let (watcher, rx) =
            LinuxDocumentFileWatcher::with_debounce(&file_path, debounce).expect("watcher");

        std::thread::sleep(Duration::from_millis(40));
        fs::write(&aux_file, b"aux2_updated").expect("update aux");
        std::thread::sleep(Duration::from_millis(120));
        assert!(rx.try_recv().is_err());

        let temp_build = dir.path().join("thesis.pdf.tmp");
        fs::write(&temp_build, b"%PDF-1.4 newly compiled thesis").expect("compile temp");
        fs::rename(&temp_build, &file_path).expect("atomic rename");

        let event = rx
            .recv_timeout(Duration::from_millis(3000))
            .expect("should receive replacement event");
        assert_eq!(event.path(), &file_path);
        drop(watcher);
    }

    #[test]
    fn watcher_stop_cleanly_terminates_worker() {
        let dir = tempdir().expect("tempdir");
        let file_path = dir.path().join("stop_test.pdf");
        fs::write(&file_path, b"%PDF-1.4 initial").expect("write");

        let debounce = Duration::from_millis(50);
        let (mut watcher, rx) =
            LinuxDocumentFileWatcher::with_debounce(&file_path, debounce).expect("watcher");

        DocumentFileWatcherTrait::stop(&mut watcher);
        assert_eq!(watcher.watched_path(), None);

        fs::write(&file_path, b"%PDF-1.4 modified after stop").expect("write after stop");
        std::thread::sleep(Duration::from_millis(120));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn watcher_stop_joins_worker_even_when_mutexes_are_poisoned() {
        let dir = tempdir().expect("tempdir");
        let file_path = dir.path().join("poison_test.pdf");
        fs::write(&file_path, b"%PDF-1.4 initial").expect("write");

        let (watcher, rx) =
            LinuxDocumentFileWatcher::with_debounce(&file_path, Duration::from_millis(50))
                .expect("watcher");

        // Poison internal mutexes simulating a panic while holding locks.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _wp = watcher.watched_path.lock().expect("wp lock");
            panic!("poison watched_path");
        }));
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ss = watcher.stop_signal.lock().expect("ss lock");
            panic!("poison stop_signal");
        }));
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _th = watcher.thread_handle.lock().expect("th lock");
            panic!("poison thread_handle");
        }));

        watcher.stop();
        assert_eq!(watcher.watched_path(), None);
        assert!(watcher
            .thread_handle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none());
        assert!(watcher
            .stop_signal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none());

        fs::write(&file_path, b"%PDF-1.4 modified after poisoned stop").expect("write");
        std::thread::sleep(Duration::from_millis(120));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn stop_signal_requests_stop_even_when_state_mutex_is_poisoned() {
        let signal = Arc::new(StopSignal::new());
        let signal_clone = Arc::clone(&signal);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = signal_clone.state.lock().expect("state lock");
            panic!("poison signal state");
        }));

        signal.request_stop();
        assert!(signal.is_stopped());
        assert!(wait_for_stop_or_timeout(&signal, Duration::from_secs(5)));
    }
}
