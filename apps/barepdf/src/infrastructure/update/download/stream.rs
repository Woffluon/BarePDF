use super::super::manifest::VerifiedUpdate;
use super::super::transport::{check_cancelled, get_with_redirects, RequestTarget};
use super::super::UpdateFailure;
use super::sha256_hex_digest;
use super::verify::validate_download_size;
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
use tempfile::{Builder, TempPath};
use ureq::Agent;

const INSTALLER_TIMEOUT: Duration = Duration::from_mins(30);
const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;
const UI_PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(80);
#[cfg(windows)]
pub(super) const FILE_SHARE_READ: u32 = 0x0000_0001;

fn bytes_to_mb(bytes: u64) -> f64 {
    let whole_mib = u32::try_from(bytes >> 20).unwrap_or(u32::MAX);
    let remainder = u32::try_from(bytes & ((1_u64 << 20) - 1)).unwrap_or(0);
    f64::from(whole_mib) + f64::from(remainder) / BYTES_PER_MIB
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct DownloadMilestone {
    pub(super) percent: u64,
    pub(super) downloaded_mb: f64,
    pub(super) total_mb: f64,
    pub(super) elapsed_ms: u64,
    pub(super) elapsed_secs: f64,
    pub(super) speed_mb_s: f64,
}

pub(super) struct DownloadProgressTracker {
    total_bytes: u64,
    started_at: Instant,
    last_milestone_at: Instant,
    last_milestone_bytes: u64,
    next_milestone_percent: u64,
}

impl DownloadProgressTracker {
    pub(super) fn new(total_bytes: u64, started_at: Instant) -> Self {
        Self {
            total_bytes,
            started_at,
            last_milestone_at: started_at,
            last_milestone_bytes: 0,
            next_milestone_percent: 10,
        }
    }

    pub(super) fn record(&mut self, downloaded: u64, now: Instant) -> Option<DownloadMilestone> {
        if self.total_bytes == 0 || self.next_milestone_percent > 100 {
            return None;
        }
        let percent = u64::try_from(
            u128::from(downloaded).saturating_mul(100) / u128::from(self.total_bytes),
        )
        .unwrap_or(100);
        let bucket = (percent / 10).saturating_mul(10).min(100);
        if bucket < self.next_milestone_percent {
            return None;
        }
        let elapsed = now.saturating_duration_since(self.started_at);
        let delta_bytes = downloaded.saturating_sub(self.last_milestone_bytes);
        let delta_secs = now
            .saturating_duration_since(self.last_milestone_at)
            .as_secs_f64();
        let speed_mb_s = if delta_secs > 1e-6 {
            bytes_to_mb(delta_bytes) / delta_secs
        } else {
            0.0
        };
        self.next_milestone_percent = bucket + 10;
        self.last_milestone_at = now;
        self.last_milestone_bytes = downloaded;
        Some(DownloadMilestone {
            percent: bucket,
            downloaded_mb: bytes_to_mb(downloaded),
            total_mb: bytes_to_mb(self.total_bytes),
            elapsed_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
            elapsed_secs: elapsed.as_secs_f64(),
            speed_mb_s,
        })
    }
}

pub(super) struct PartialTempFile {
    // Field order is load-bearing on Windows: `file` (held with `FILE_SHARE_READ`)
    // must be dropped before `TempPath` attempts to unlink the file on drop.
    file: File,
    path: TempPath,
}

impl PartialTempFile {
    pub(super) fn as_file_mut(&mut self) -> &mut File {
        &mut self.file
    }

    #[cfg(any(windows, test))]
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn into_parts(self) -> (File, TempPath) {
        (self.file, self.path)
    }
}

fn reject_oversized_download(actual: u64, expected: u64) -> Result<(), UpdateFailure> {
    if actual > expected {
        return Err(UpdateFailure::Rejected(
            "Downloaded installer exceeds the declared size",
        ));
    }
    Ok(())
}

pub(super) fn create_unique_partial(
    directory: &Path,
    version: &str,
) -> Result<PartialTempFile, UpdateFailure> {
    let prefix = format!(".BarePDF-Setup-x64-v{version}-{}-", std::process::id());
    let mut builder = Builder::new();
    builder.prefix(&prefix).suffix(".partial");
    let named = builder
        .make_in(directory, |path| {
            let mut options = OpenOptions::new();
            options.read(true).write(true).create_new(true);
            #[cfg(windows)]
            options.share_mode(FILE_SHARE_READ);
            options.open(path)
        })
        .map_err(|source| UpdateFailure::Io {
            operation: "Could not create update file",
            source,
        })?;
    let (file, path) = named.into_parts();
    Ok(PartialTempFile { file, path })
}

pub(super) fn download_to_partial<F>(
    agent: &Agent,
    update: &VerifiedUpdate,
    file: &mut File,
    cancelled: &AtomicBool,
    on_progress: &mut F,
) -> Result<(), UpdateFailure>
where
    F: FnMut(u64, u64, bool),
{
    let (mut response, _) = get_with_redirects(
        agent,
        update.installer_url(),
        RequestTarget::Installer(update.version()),
        INSTALLER_TIMEOUT,
        cancelled,
    )?;
    let mut reader = response
        .body_mut()
        .with_config()
        .limit(update.installer_size().saturating_add(1))
        .reader();
    stream_reader_to_partial(&mut reader, update, file, cancelled, on_progress)
}

pub(super) fn stream_reader_to_partial<R, F>(
    reader: &mut R,
    update: &VerifiedUpdate,
    file: &mut File,
    cancelled: &AtomicBool,
    on_progress: &mut F,
) -> Result<(), UpdateFailure>
where
    R: Read,
    F: FnMut(u64, u64, bool),
{
    let started_at = Instant::now();
    let mut tracker = DownloadProgressTracker::new(update.installer_size(), started_at);
    let mut last_ui_emit = started_at;
    let mut hasher = Sha256::new();
    let mut downloaded = 0_u64;
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        check_cancelled(cancelled)?;
        let read = reader
            .read(&mut buffer)
            .map_err(|source| UpdateFailure::Io {
                operation: "Could not download update",
                source,
            })?;
        if read == 0 {
            break;
        }
        downloaded = downloaded
            .checked_add(read as u64)
            .ok_or(UpdateFailure::Rejected("Installer size overflow"))?;
        reject_oversized_download(downloaded, update.installer_size())?;
        hasher.update(&buffer[..read]);
        file.write_all(&buffer[..read])
            .map_err(|source| UpdateFailure::Io {
                operation: "Could not write update file",
                source,
            })?;
        let now = Instant::now();
        if let Some(milestone) = tracker.record(downloaded, now) {
            tracing::info!(
                event = "update_download_progress",
                version = %update.version(),
                percent = milestone.percent,
                downloaded_mb = format_args!("{:.2}", milestone.downloaded_mb),
                total_mb = format_args!("{:.2}", milestone.total_mb),
                elapsed_ms = milestone.elapsed_ms,
                elapsed_s = format_args!("{:.2}", milestone.elapsed_secs),
                speed_mb_s = format_args!("{:.2}", milestone.speed_mb_s),
                "Update download progress"
            );
        }
        if downloaded == update.installer_size()
            || now.saturating_duration_since(last_ui_emit) >= UI_PROGRESS_EMIT_INTERVAL
        {
            on_progress(downloaded, update.installer_size(), false);
            last_ui_emit = now;
        }
    }
    check_cancelled(cancelled)?;
    file.sync_all().map_err(|source| UpdateFailure::Io {
        operation: "Could not flush update file",
        source,
    })?;
    validate_download_size(downloaded, update.installer_size())?;
    if sha256_hex_digest(hasher.finalize().as_ref()) != update.installer_sha256() {
        tracing::warn!(
            event = "update_sha256_mismatch",
            stage = "download_stream",
            version = %update.version(),
            "Downloaded installer SHA-256 verification failed"
        );
        return Err(UpdateFailure::Rejected(
            "Downloaded installer SHA-256 does not match metadata",
        ));
    }
    tracing::info!(
        event = "update_sha256_verified",
        stage = "download_stream",
        version = %update.version(),
        bytes = downloaded,
        "Downloaded installer SHA-256 verified"
    );
    Ok(())
}
