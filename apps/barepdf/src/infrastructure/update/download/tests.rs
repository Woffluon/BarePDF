use super::stream::{create_unique_partial, stream_reader_to_partial, DownloadProgressTracker};
use super::verify::{
    finalize_partial_download, finalize_partial_download_with, persist_verified_partial,
    release_verified_installer_lock, retain_verified_installer_lock, verify_download,
    verify_file_integrity,
};
use super::*;
use sha2::{Digest, Sha256};
use std::fs;
#[cfg(windows)]
use std::fs::OpenOptions;
use std::io::{Read, Write};
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn temporary_directory() -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "barepdf-update-test-{}-{}-{}",
        std::process::id(),
        seq,
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos())
    ))
}

fn sha256_hex(bytes: &[u8]) -> String {
    sha256_hex_digest(Sha256::digest(bytes).as_ref())
}

struct ChunkedReader<'a> {
    data: &'a [u8],
    chunk_size: usize,
    offset: usize,
}

impl Read for ChunkedReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.offset >= self.data.len() {
            return Ok(0);
        }
        let remaining = self.data.len() - self.offset;
        let count = remaining.min(self.chunk_size).min(buf.len());
        buf[..count].copy_from_slice(&self.data[self.offset..self.offset + count]);
        self.offset += count;
        Ok(count)
    }
}

#[test]
fn partial_update_files_are_unique_and_created_exclusively() {
    let directory = temporary_directory();
    assert!(fs::create_dir_all(&directory).is_ok());
    let first = create_unique_partial(&directory, "1.2.0");
    let second = create_unique_partial(&directory, "1.2.0");
    assert!(matches!(
        (&first, &second),
        (Ok(first_file), Ok(second_file))
            if first_file.path() != second_file.path()
                && first_file.path().is_file()
                && second_file.path().is_file()
    ));
    drop((first, second));
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn file_integrity_enforces_declared_size_and_hash() {
    let directory = temporary_directory();
    assert!(fs::create_dir_all(&directory).is_ok());
    let path = directory.join("update.exe");
    let bytes = b"abc";
    assert!(fs::write(&path, bytes).is_ok());
    let hash = sha256_hex(bytes);

    assert!(verify_file_integrity(&path, 2, &hash).is_err());
    assert!(verify_file_integrity(&path, 3, &hash).is_ok());
    assert!(verify_file_integrity(&path, 4, &hash).is_err());
    assert!(matches!(
        verify_file_integrity(&path, 3, &"0".repeat(64)),
        Err(UpdateFailure::Rejected(
            "Downloaded installer changed after verification"
        ))
    ));
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn modified_installer_is_rejected_before_launch() {
    let directory = temporary_directory();
    assert!(fs::create_dir_all(&directory).is_ok());
    let path = directory.join("update.exe");
    let original = b"abc";
    assert!(fs::write(&path, original).is_ok());
    let update = VerifiedUpdate::for_test("1.2.3", sha256_hex(original), 3);
    assert!(fs::write(&path, b"xyz").is_ok());

    assert!(matches!(
        verify_download(&path, &update),
        Err(UpdateFailure::Rejected(
            "Downloaded installer changed after verification"
        ))
    ));
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn failed_download_cleanup_removes_partial_file() {
    let directory = temporary_directory();
    assert!(fs::create_dir_all(&directory).is_ok());
    let final_path = directory.join("installer.exe");
    assert!(fs::write(&final_path, b"existing-installer").is_ok());

    let mut partial = create_unique_partial(&directory, "1.2.3").expect("partial file");
    let partial_path = partial.path().to_path_buf();
    assert!(partial_path.is_file());
    assert!(partial.as_file_mut().write_all(b"tampered").is_ok());

    let update = VerifiedUpdate::for_test("1.2.3", sha256_hex(b"expected"), 8);
    let cancelled = AtomicBool::new(false);
    assert!(finalize_partial_download(partial, &update, &final_path, &cancelled).is_err());

    assert!(!partial_path.exists());
    assert_eq!(
        fs::read(&final_path).expect("existing installer remains intact"),
        b"existing-installer"
    );
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn persist_verified_partial_atomically_replaces_existing_file() {
    let directory = temporary_directory();
    assert!(fs::create_dir_all(&directory).is_ok());
    let final_path = directory.join("installer.exe");
    assert!(fs::write(&final_path, b"old-installer").is_ok());

    let mut partial = create_unique_partial(&directory, "1.2.4").expect("partial file");
    let partial_path = partial.path().to_path_buf();
    assert!(partial.as_file_mut().write_all(b"new-installer").is_ok());
    let (file, temp_path) = partial.into_parts();
    drop(file);

    assert!(persist_verified_partial(temp_path, &final_path, "1.2.4").is_ok());
    assert!(!partial_path.exists());
    assert_eq!(
        fs::read(&final_path).expect("updated installer persisted"),
        b"new-installer"
    );
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn create_update_directory_creates_directory() {
    let root = temporary_directory();
    let nested = root.join("barepdf").join("updates");
    assert!(create_update_directory(&nested).is_ok());
    assert!(nested.is_dir());
    let _ = fs::remove_dir_all(root);
}

#[cfg(windows)]
#[test]
fn create_update_directory_rejects_windows_reparse_point_junctions() {
    let root = temporary_directory();
    let target = root.join("target");
    let parent_dir = root.join("BarePDF");
    let junction_dir = parent_dir.join("Updates");
    assert!(fs::create_dir_all(&target).is_ok());
    assert!(fs::create_dir_all(&parent_dir).is_ok());

    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction_dir)
        .arg(&target)
        .status()
        .expect("invoke mklink /J");
    assert!(status.success(), "mklink /J failed with {status}");

    let result = create_update_directory(&junction_dir);
    assert!(
        matches!(
            result,
            Err(UpdateFailure::Rejected(
                "Update directory must not be a reparse point or symlink"
            ))
        ),
        "expected reparse point rejection for junction dir, got {result:?}"
    );

    let _ = fs::remove_dir(&junction_dir);

    // Also verify parent directory reparse point is rejected before creating child.
    let parent_junction = root.join("BarePDFJunction");
    let nested_under_junction = parent_junction.join("Updates");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&parent_junction)
        .arg(&target)
        .status()
        .expect("invoke parent mklink /J");
    assert!(status.success(), "parent mklink /J failed with {status}");

    let parent_result = create_update_directory(&nested_under_junction);
    assert!(
        matches!(
            parent_result,
            Err(UpdateFailure::Rejected(
                "Update directory must not be a reparse point or symlink"
            ))
        ),
        "expected reparse point rejection for parent junction, got {parent_result:?}"
    );
    assert!(
        !target.join("Updates").exists(),
        "create_dir_all must not write inside a reparse-point parent"
    );

    let _ = fs::remove_dir(&parent_junction);
    let _ = fs::remove_dir_all(root);
}

#[cfg(windows)]
#[test]
fn verified_installer_lock_prevents_concurrent_modification_and_rejects_open_writers() {
    let directory = temporary_directory();
    assert!(fs::create_dir_all(&directory).is_ok());
    let path = directory.join("update-toctou.exe");
    let bytes = b"verified-installer-bytes";
    assert!(fs::write(&path, bytes).is_ok());
    let hash = sha256_hex(bytes);

    let locked_file = verify_file_integrity(&path, bytes.len() as u64, &hash)
        .expect("integrity check locks file with FILE_SHARE_READ");
    retain_verified_installer_lock(&path, locked_file);

    assert!(
        OpenOptions::new().write(true).open(&path).is_err(),
        "modifying verified installer must fail while lock is retained"
    );
    assert!(
        fs::remove_file(&path).is_err(),
        "deleting verified installer must fail while lock is retained"
    );

    release_verified_installer_lock(&path);

    let active_writer = OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("writer opens once lock is released");
    assert!(
        verify_file_integrity(&path, bytes.len() as u64, &hash).is_err(),
        "integrity check must fail if another handle has write access"
    );
    drop(active_writer);
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn download_progress_tracker_emits_only_10_percent_milestones_with_speed() {
    let start = Instant::now();
    let total = 10 * 1024 * 1024_u64;
    let mut tracker = DownloadProgressTracker::new(total, start);

    // 5% does not trigger
    assert!(tracker
        .record(total / 20, start + Duration::from_millis(50))
        .is_none());

    // 10% triggers first milestone
    let m10 = tracker
        .record(total / 10, start + Duration::from_millis(100))
        .expect("10% milestone");
    assert_eq!(m10.percent, 10);
    assert!((m10.downloaded_mb - 1.0).abs() < 1e-6);
    assert!((m10.total_mb - 10.0).abs() < 1e-6);
    assert_eq!(m10.elapsed_ms, 100);
    assert!((m10.speed_mb_s - 10.0).abs() < 0.05);

    // Duplicate read inside 10-19% bucket does not emit again
    assert!(tracker
        .record((total * 19) / 100, start + Duration::from_millis(150))
        .is_none());

    // Remaining 10% buckets up to 100%
    let mut percents = vec![m10.percent];
    for pct in (20..=100).step_by(10) {
        let milestone = tracker
            .record((total * pct) / 100, start + Duration::from_millis(pct * 10))
            .expect("expected milestone");
        percents.push(milestone.percent);
    }
    assert_eq!(percents, vec![10, 20, 30, 40, 50, 60, 70, 80, 90, 100]);
    assert!(tracker
        .record(total, start + Duration::from_millis(1100))
        .is_none());
}

#[test]
fn stream_reader_to_partial_logs_milestones_and_sha256_verification() {
    let directory = temporary_directory();
    assert!(fs::create_dir_all(&directory).is_ok());
    let log_path = directory.join("update-stream.log");
    let log_file = crate::diagnostics::open_log_file_at(&log_path).expect("open log");
    let payload = vec![0x5A_u8; 20 * 1024];
    let update = VerifiedUpdate::for_test(
        "2.1.0",
        sha256_hex(&payload),
        u64::try_from(payload.len()).expect("payload len"),
    );
    let mut partial = create_unique_partial(&directory, update.version()).expect("create partial");
    let cancelled = AtomicBool::new(false);
    let mut reader = ChunkedReader {
        data: &payload,
        chunk_size: 2048,
        offset: 0,
    };
    let mut progress_events = Vec::new();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(std::sync::Mutex::new(log_file))
        .finish();

    tracing::subscriber::with_default(subscriber, || {
        stream_reader_to_partial(
            &mut reader,
            &update,
            partial.as_file_mut(),
            &cancelled,
            &mut |downloaded, total, verifying| {
                progress_events.push((downloaded, total, verifying));
            },
        )
        .expect("stream download succeeds");
    });
    drop(partial);

    assert_ne!(progress_events.len(), 0);
    assert_eq!(
        progress_events.last().copied(),
        Some((payload.len() as u64, payload.len() as u64, false))
    );
    let logs = fs::read_to_string(&log_path).expect("read log");
    for pct in (10..=100).step_by(10) {
        assert!(
            logs.contains(&format!("percent={pct} ")),
            "missing percent={pct} in logs:\n{logs}"
        );
    }
    assert!(logs.contains("downloaded_mb="));
    assert!(logs.contains("total_mb="));
    assert!(logs.contains("elapsed_ms="));
    assert!(logs.contains("speed_mb_s="));
    assert!(logs.contains("update_sha256_verified"));

    let _ = fs::remove_dir_all(directory);
}

#[cfg(windows)]
#[test]
fn create_unique_partial_blocks_concurrent_writers_on_windows() {
    let directory = temporary_directory();
    assert!(fs::create_dir_all(&directory).is_ok());
    let partial = create_unique_partial(&directory, "1.9.0").expect("partial file");
    let partial_path = partial.path().to_path_buf();

    assert!(
        OpenOptions::new().write(true).open(&partial_path).is_err(),
        "concurrent writer must be blocked by FILE_SHARE_READ on partial file"
    );
    assert!(
        fs::remove_file(&partial_path).is_err(),
        "concurrent delete must be blocked by FILE_SHARE_READ on partial file"
    );
    drop(partial);
    assert!(!partial_path.exists());
    let _ = fs::remove_dir_all(directory);
}

#[cfg(windows)]
#[test]
fn stream_verified_finalize_rejects_non_pe_before_replacing_final_file() {
    let directory = temporary_directory();
    assert!(fs::create_dir_all(&directory).is_ok());
    let final_path = directory.join("BarePDF-Setup-x64-v1.9.0.exe");
    assert!(fs::write(&final_path, b"existing-installer").is_ok());

    let payload = b"not-a-valid-pe";
    let mut partial = create_unique_partial(&directory, "1.9.0").expect("partial file");
    assert!(partial.as_file_mut().write_all(payload).is_ok());
    let update = VerifiedUpdate::for_test("1.9.0", sha256_hex(payload), payload.len() as u64);
    let cancelled = AtomicBool::new(false);
    let mut verify_calls = 0_usize;

    let result = finalize_partial_download_with(
        partial,
        &update,
        &final_path,
        &cancelled,
        true,
        |_path, _update| {
            verify_calls += 1;
            Ok(())
        },
    );
    assert!(result.is_err());
    assert_eq!(verify_calls, 0);
    assert_eq!(
        fs::read(&final_path).expect("existing installer untouched"),
        b"existing-installer"
    );
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn cleanup_old_installers_removes_stale_matches_and_keeps_active_and_unrelated() {
    let directory = temporary_directory();
    assert!(fs::create_dir_all(&directory).is_ok());

    let active = directory.join("BarePDF-Setup-x64-v1.34.0.exe");
    let old_1 = directory.join("BarePDF-Setup-x64-v1.33.26.exe");
    let old_2 = directory.join("BarePDF-Setup-x64-v1.33.27.exe");
    let empty_ver = directory.join("BarePDF-Setup-x64-v.exe");
    let unrelated = directory.join("notes.txt");
    let other_exe = directory.join("other-tool.exe");
    let dir_match = directory.join("BarePDF-Setup-x64-v1.0.0.exe");

    for path in [&active, &old_1, &old_2, &empty_ver, &unrelated, &other_exe] {
        fs::write(path, b"stub").expect("write test file");
    }
    fs::create_dir_all(&dir_match).expect("create dir matching installer pattern");

    let (removed, skipped) = cleanup_old_installers(&directory, &active);
    assert_eq!(removed, 2);
    assert_eq!(skipped, 1);

    assert!(active.exists(), "active installer must be preserved");
    assert!(!old_1.exists(), "stale installer 1 must be removed");
    assert!(!old_2.exists(), "stale installer 2 must be removed");
    assert!(
        empty_ver.exists(),
        "empty version pattern must not be removed"
    );
    assert!(unrelated.exists(), "unrelated file must be preserved");
    assert!(other_exe.exists(), "other exe must be preserved");
    assert!(
        dir_match.is_dir(),
        "directory matching installer pattern must not be removed"
    );

    let _ = fs::remove_dir_all(directory);
}

#[test]
fn cleanup_old_installers_handles_missing_directory_without_error() {
    let missing_dir = temporary_directory().join("does-not-exist");
    let active = missing_dir.join("BarePDF-Setup-x64-v1.34.0.exe");
    let (removed, skipped) = cleanup_old_installers(&missing_dir, &active);
    assert_eq!((removed, skipped), (0, 0));
}

#[cfg(windows)]
#[test]
fn cleanup_old_installers_skips_locked_stale_installer_and_symlink() {
    let directory = temporary_directory();
    assert!(fs::create_dir_all(&directory).is_ok());

    let active = directory.join("BarePDF-Setup-x64-v1.34.0.exe");
    let locked_old = directory.join("BarePDF-Setup-x64-v1.33.25.exe");
    let removable_old = directory.join("BarePDF-Setup-x64-v1.33.26.exe");
    let target = directory.join("target.bin");
    let link_old = directory.join("BarePDF-Setup-x64-v1.33.24.exe");

    fs::write(&active, b"active").expect("write active");
    fs::write(&locked_old, b"locked").expect("write locked old");
    fs::write(&removable_old, b"removable").expect("write removable old");
    fs::write(&target, b"target").expect("write target");

    let symlink_created = std::os::windows::fs::symlink_file(&target, &link_old).is_ok();

    let lock = OpenOptions::new()
        .read(true)
        .share_mode(super::stream::FILE_SHARE_READ)
        .open(&locked_old)
        .expect("hold read lock without share delete");

    let (removed, skipped) = cleanup_old_installers(&directory, &active);
    drop(lock);

    assert_eq!(removed, 1);
    assert_eq!(skipped, if symlink_created { 2 } else { 1 });
    assert!(active.exists());
    assert!(locked_old.exists());
    assert!(!removable_old.exists());
    assert!(target.exists());

    let _ = fs::remove_dir_all(directory);
}
