use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/embedded_payload.rs"));
}

pub struct TempPayloadGuard {
    dir: PathBuf,
}

impl Drop for TempPayloadGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

pub struct ResolvedPayload {
    pub path: PathBuf,
    _guard: Option<TempPayloadGuard>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn extract_embedded_payload(version: &str) -> Result<Option<ResolvedPayload>, String> {
    let Some(bytes) = embedded::EMBEDDED_PAYLOAD else {
        return Ok(None);
    };
    if bytes.len() != embedded::EMBEDDED_PAYLOAD_LEN {
        return Err("Embedded installer payload size mismatch".to_string());
    }
    if sha256_hex(bytes) != embedded::EMBEDDED_PAYLOAD_SHA256 {
        return Err("Embedded installer payload SHA-256 verification failed".to_string());
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("barepdf-setup-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create temp directory: {e}"))?;
    let payload_path = dir.join(format!("BarePDF-Payload-x64-v{version}.exe"));
    let mut file = File::create(&payload_path)
        .map_err(|e| format!("Failed to create temp payload file: {e}"))?;
    file.write_all(bytes)
        .map_err(|e| format!("Failed to write embedded payload: {e}"))?;
    file.sync_all()
        .map_err(|e| format!("Failed to flush embedded payload: {e}"))?;
    drop(file);
    Ok(Some(ResolvedPayload {
        path: payload_path,
        _guard: Some(TempPayloadGuard { dir }),
    }))
}

pub fn resolve_payload(
    explicit: Option<&Path>,
    version: &str,
) -> Result<Option<ResolvedPayload>, String> {
    if let Some(path) = resolve_payload_path(explicit, version) {
        return Ok(Some(ResolvedPayload { path, _guard: None }));
    }
    extract_embedded_payload(version)
}

pub fn run_silent_passthrough(args: &[String], version: &str) -> i32 {
    let payload = match resolve_payload(None, version) {
        Ok(Some(payload)) => payload,
        Ok(None) | Err(_) => return 1,
    };
    match Command::new(&payload.path)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
    {
        Ok(status) => status.code().unwrap_or(1),
        Err(_) => 1,
    }
}

#[derive(Debug, Clone)]
pub struct ExistingInstall {
    pub has_exe: bool,
    pub has_uninstaller: bool,
}

impl ExistingInstall {
    #[must_use]
    pub const fn is_upgrade(&self) -> bool {
        self.has_exe || self.has_uninstaller
    }
}

#[derive(Debug, Clone)]
pub struct InstallRequest {
    pub payload_path: Option<PathBuf>,
    pub install_dir: PathBuf,
    pub create_desktop_icon: bool,
}

#[derive(Debug, Clone)]
pub enum RunnerEvent {
    Progress { percent: f32, stage: u8 },
    StoryStep { index: usize },
    Finished,
    PayloadMissing,
    SpawnFailed { message: String },
    ExitFailed { code: i32 },
}

#[must_use]
pub fn default_install_dir() -> PathBuf {
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local_app_data)
            .join("Programs")
            .join("BarePDF");
    }
    PathBuf::from(r"C:\Users\Public\Programs\BarePDF")
}

#[must_use]
pub fn detect_existing_installation(install_dir: &Path) -> ExistingInstall {
    let has_exe = install_dir.join("BarePDF.exe").is_file();
    let has_uninstaller = std::fs::read_dir(install_dir)
        .ok()
        .map(|entries| {
            entries.flatten().any(|entry| {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                entry.path().is_file() && name.starts_with("unins") && name.ends_with(".exe")
            })
        })
        .unwrap_or(false);

    ExistingInstall {
        has_exe,
        has_uninstaller,
    }
}

#[must_use]
pub fn resolve_payload_path(explicit: Option<&Path>, version: &str) -> Option<PathBuf> {
    if let Some(path) = explicit {
        if path.is_file() {
            return Some(path.to_path_buf());
        }
    }

    if let Some(env_path) = std::env::var_os("BAREPDF_INSTALLER_PAYLOAD") {
        let path = PathBuf::from(env_path);
        if path.is_file() {
            return Some(path);
        }
    }

    if let Ok(current_exe) = std::env::current_exe() {
        if let Some(dir) = current_exe.parent() {
            let candidates = [
                dir.join(format!("BarePDF-Payload-x64-v{version}.exe")),
                dir.join("BarePDF-Payload.exe"),
                dir.join("payload")
                    .join(format!("BarePDF-Payload-x64-v{version}.exe")),
            ];
            for candidate in candidates {
                if candidate.is_file() && candidate != current_exe {
                    return Some(candidate);
                }
            }
        }
    }

    None
}

#[must_use]
pub fn build_inno_silent_args(install_dir: &Path, create_desktop_icon: bool) -> Vec<String> {
    let tasks = if create_desktop_icon {
        "/TASKS=desktopicon".to_string()
    } else {
        "/TASKS=".to_string()
    };

    vec![
        "/VERYSILENT".to_string(),
        "/SUPPRESSMSGBOXES".to_string(),
        "/NORESTART".to_string(),
        "/CLOSEAPPLICATIONS".to_string(),
        "/NORESTARTAPPLICATIONS".to_string(),
        format!("/DIR={}", install_dir.display()),
        tasks,
    ]
}

pub fn spawn_install_worker(
    request: InstallRequest,
    version: &'static str,
    on_event: impl Fn(RunnerEvent) + Send + 'static,
) {
    thread::spawn(move || {
        on_event(RunnerEvent::Progress {
            percent: 0.08,
            stage: 0,
        });
        on_event(RunnerEvent::StoryStep { index: 0 });

        let payload = match resolve_payload(request.payload_path.as_deref(), version) {
            Ok(Some(payload)) => payload,
            Ok(None) => {
                on_event(RunnerEvent::PayloadMissing);
                return;
            }
            Err(message) => {
                on_event(RunnerEvent::SpawnFailed { message });
                return;
            }
        };

        let args = build_inno_silent_args(&request.install_dir, request.create_desktop_icon);
        let mut child = match Command::new(&payload.path)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(err) => {
                on_event(RunnerEvent::SpawnFailed {
                    message: err.to_string(),
                });
                return;
            }
        };

        let (done_tx, done_rx) = mpsc::channel();
        thread::spawn(move || {
            let status = child.wait();
            let _ = done_tx.send(status);
        });

        let mut progress: f32 = 0.14;
        let mut tick: u32 = 0;

        loop {
            match done_rx.recv_timeout(Duration::from_millis(180)) {
                Ok(Ok(status)) => {
                    if status.success() {
                        on_event(RunnerEvent::Progress {
                            percent: 1.0,
                            stage: 3,
                        });
                        on_event(RunnerEvent::Finished);
                    } else {
                        on_event(RunnerEvent::ExitFailed {
                            code: status.code().unwrap_or(-1),
                        });
                    }
                    return;
                }
                Ok(Err(err)) => {
                    on_event(RunnerEvent::SpawnFailed {
                        message: err.to_string(),
                    });
                    return;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    tick = tick.saturating_add(1);
                    progress = (progress + 0.035).min(0.92);
                    let stage = if progress < 0.35 {
                        0
                    } else if progress < 0.65 {
                        1
                    } else if progress < 0.85 {
                        2
                    } else {
                        3
                    };
                    on_event(RunnerEvent::Progress {
                        percent: progress,
                        stage,
                    });
                    if tick.is_multiple_of(18) {
                        on_event(RunnerEvent::StoryStep {
                            index: ((tick / 18) as usize) % 3,
                        });
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    on_event(RunnerEvent::ExitFailed { code: -1 });
                    return;
                }
            }
        }
    });
}

#[cfg(windows)]
pub fn launch_installed_app(install_dir: &Path) {
    let exe = install_dir.join("BarePDF.exe");
    if exe.is_file() {
        let _ = Command::new(exe).spawn();
    }
}

#[cfg(not(windows))]
pub fn launch_installed_app(_install_dir: &Path) {}

#[cfg(windows)]
pub fn open_default_apps_settings() {
    let _ = Command::new("cmd")
        .args([
            "/C",
            "start",
            "",
            "ms-settings:defaultapps?registeredAppUser=BarePDF",
        ])
        .spawn();
}

#[cfg(not(windows))]
pub fn open_default_apps_settings() {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("barepdf-installer-test-{label}-{nanos}"));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn builds_expected_silent_inno_args() {
        let dir = Path::new(r"C:\Users\Demo\AppData\Local\Programs\BarePDF");
        let with_icon = build_inno_silent_args(dir, true);
        assert!(with_icon.contains(&"/VERYSILENT".to_string()));
        assert!(with_icon.contains(&"/SUPPRESSMSGBOXES".to_string()));
        assert!(with_icon.contains(&"/NORESTART".to_string()));
        assert!(with_icon.contains(&"/CLOSEAPPLICATIONS".to_string()));
        assert!(with_icon.contains(&"/NORESTARTAPPLICATIONS".to_string()));
        assert!(with_icon.contains(&"/TASKS=desktopicon".to_string()));
        assert!(with_icon.contains(&format!("/DIR={}", dir.display())));

        let without_icon = build_inno_silent_args(dir, false);
        assert!(without_icon.contains(&"/TASKS=".to_string()));
    }

    #[test]
    fn detects_existing_install_from_exe_or_uninstaller() {
        let empty = unique_temp_dir("empty");
        assert!(!detect_existing_installation(&empty).is_upgrade());
        let _ = fs::remove_dir_all(&empty);

        let with_exe = unique_temp_dir("exe");
        fs::write(with_exe.join("BarePDF.exe"), b"").expect("write dummy exe");
        let detected_exe = detect_existing_installation(&with_exe);
        assert!(detected_exe.has_exe);
        assert!(detected_exe.is_upgrade());
        let _ = fs::remove_dir_all(&with_exe);

        let with_unins = unique_temp_dir("unins");
        fs::write(with_unins.join("unins001.exe"), b"").expect("write dummy unins");
        let detected_unins = detect_existing_installation(&with_unins);
        assert!(detected_unins.has_uninstaller);
        assert!(detected_unins.is_upgrade());
        let _ = fs::remove_dir_all(&with_unins);
    }

    #[test]
    fn resolves_explicit_payload_path_when_present() {
        let dir = unique_temp_dir("payload");
        let payload = dir.join("BarePDF-Payload-x64-v1.33.34.exe");
        fs::write(&payload, b"payload").expect("write dummy payload");
        assert_eq!(
            resolve_payload_path(Some(&payload), "1.33.34"),
            Some(payload.clone())
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
