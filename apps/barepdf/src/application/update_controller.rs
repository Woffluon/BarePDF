use super::ports::VerifiedUpdate;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpdateConsent {
    Undecided,
    Disabled,
    Enabled,
}

impl From<Option<bool>> for UpdateConsent {
    fn from(persisted: Option<bool>) -> Self {
        match persisted {
            None => Self::Undecided,
            Some(false) => Self::Disabled,
            Some(true) => Self::Enabled,
        }
    }
}

impl UpdateConsent {
    pub(crate) const fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }
}

/// Exhaustive UI projection derived solely from [`UpdateLifecycle`] via
/// [`UpdateController::ui_state`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpdateUiState {
    Ready,
    Checking,
    Current,
    Available,
    Downloading,
    Installing,
    Verified,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DownloadProgress {
    pub(crate) downloaded: u64,
    pub(crate) total: u64,
    pub(crate) verifying: bool,
}

impl DownloadProgress {
    #[must_use]
    pub(crate) fn fraction(self) -> f32 {
        if self.verifying {
            return 1.0;
        }
        if self.total == 0 {
            return 0.0;
        }
        let permille = u16::try_from(
            u128::from(self.downloaded)
                .saturating_mul(1000)
                .checked_div(u128::from(self.total))
                .unwrap_or(0)
                .min(1000),
        )
        .unwrap_or(1000);
        f32::from(permille) / 1000.0
    }
}

enum UpdateLifecycle {
    Ready,
    Checking,
    Current,
    Available(VerifiedUpdate),
    Downloading {
        update: VerifiedUpdate,
        progress: DownloadProgress,
    },
    Installing(VerifiedUpdate),
    Verified {
        path: PathBuf,
        update: VerifiedUpdate,
    },
    Error,
}

pub(crate) struct UpdateController {
    lifecycle: UpdateLifecycle,
}

impl Default for UpdateController {
    fn default() -> Self {
        Self {
            lifecycle: UpdateLifecycle::Ready,
        }
    }
}

impl UpdateController {
    pub(crate) const fn is_busy(&self) -> bool {
        matches!(
            &self.lifecycle,
            UpdateLifecycle::Checking
                | UpdateLifecycle::Downloading { .. }
                | UpdateLifecycle::Installing(_)
        )
    }

    pub(crate) const fn ui_state(&self) -> UpdateUiState {
        match &self.lifecycle {
            UpdateLifecycle::Ready => UpdateUiState::Ready,
            UpdateLifecycle::Checking => UpdateUiState::Checking,
            UpdateLifecycle::Current => UpdateUiState::Current,
            UpdateLifecycle::Available(_) => UpdateUiState::Available,
            UpdateLifecycle::Downloading { .. } => UpdateUiState::Downloading,
            UpdateLifecycle::Installing(_) => UpdateUiState::Installing,
            UpdateLifecycle::Verified { .. } => UpdateUiState::Verified,
            UpdateLifecycle::Error => UpdateUiState::Error,
        }
    }

    pub(crate) fn begin_check(&mut self) -> bool {
        if self.is_busy() {
            return false;
        }
        self.lifecycle = UpdateLifecycle::Checking;
        true
    }

    pub(crate) fn mark_current(&mut self) {
        if matches!(self.lifecycle, UpdateLifecycle::Checking) {
            self.lifecycle = UpdateLifecycle::Current;
        }
    }

    pub(crate) fn mark_available(&mut self, update: VerifiedUpdate) {
        if matches!(self.lifecycle, UpdateLifecycle::Checking) {
            self.lifecycle = UpdateLifecycle::Available(update);
        }
    }

    pub(crate) fn mark_downloaded(&mut self, path: PathBuf, update: VerifiedUpdate) {
        if matches!(self.lifecycle, UpdateLifecycle::Downloading { .. }) {
            self.lifecycle = UpdateLifecycle::Verified { path, update };
        }
    }

    pub(crate) fn mark_failed(&mut self) {
        if matches!(
            self.lifecycle,
            UpdateLifecycle::Checking
                | UpdateLifecycle::Available(_)
                | UpdateLifecycle::Downloading { .. }
                | UpdateLifecycle::Installing(_)
                | UpdateLifecycle::Verified { .. }
        ) {
            self.lifecycle = UpdateLifecycle::Error;
        }
    }

    pub(crate) fn available_update(&self) -> Option<&VerifiedUpdate> {
        let UpdateLifecycle::Available(update) = &self.lifecycle else {
            return None;
        };
        Some(update)
    }

    pub(crate) fn allows_automatic_checks(&self, persisted_consent: Option<bool>) -> bool {
        !self.is_busy() && UpdateConsent::from(persisted_consent).is_enabled()
    }

    pub(crate) fn release_url(&self) -> Option<&str> {
        match &self.lifecycle {
            UpdateLifecycle::Available(update)
            | UpdateLifecycle::Downloading { update, .. }
            | UpdateLifecycle::Installing(update)
            | UpdateLifecycle::Verified { update, .. } => Some(update.release_url()),
            UpdateLifecycle::Ready
            | UpdateLifecycle::Checking
            | UpdateLifecycle::Current
            | UpdateLifecycle::Error => None,
        }
    }

    pub(crate) fn begin_download(&mut self) -> Option<VerifiedUpdate> {
        let UpdateLifecycle::Available(update) = &self.lifecycle else {
            return None;
        };
        let update = update.clone();
        self.lifecycle = UpdateLifecycle::Downloading {
            update: update.clone(),
            progress: DownloadProgress {
                downloaded: 0,
                total: 0,
                verifying: false,
            },
        };
        Some(update)
    }

    pub(crate) fn update_download_progress(
        &mut self,
        downloaded: u64,
        total: u64,
        verifying: bool,
    ) -> bool {
        let UpdateLifecycle::Downloading { progress, .. } = &mut self.lifecycle else {
            return false;
        };
        *progress = DownloadProgress {
            downloaded,
            total,
            verifying,
        };
        true
    }

    pub(crate) fn downloading_progress(&self) -> Option<(&VerifiedUpdate, DownloadProgress)> {
        let UpdateLifecycle::Downloading { update, progress } = &self.lifecycle else {
            return None;
        };
        Some((update, *progress))
    }

    pub(crate) fn begin_install(&mut self) -> Option<(PathBuf, VerifiedUpdate)> {
        let UpdateLifecycle::Verified { path, update } = &self.lifecycle else {
            return None;
        };
        let path = path.clone();
        let update = update.clone();
        self.lifecycle = UpdateLifecycle::Installing(update.clone());
        Some((path, update))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_maps_the_persisted_three_state_value_without_a_second_field() {
        assert_eq!(UpdateConsent::from(None), UpdateConsent::Undecided);
        assert_eq!(UpdateConsent::from(Some(false)), UpdateConsent::Disabled);
        assert_eq!(UpdateConsent::from(Some(true)), UpdateConsent::Enabled);
        assert!(!UpdateConsent::Undecided.is_enabled());
        assert!(!UpdateConsent::Disabled.is_enabled());
        assert!(UpdateConsent::Enabled.is_enabled());
    }

    #[test]
    fn lifecycle_keeps_busy_state_in_its_variant() {
        let mut updates = UpdateController::default();

        assert_eq!(updates.ui_state(), UpdateUiState::Ready);
        assert!(!updates.is_busy());
        assert!(updates.begin_check());
        assert_eq!(updates.ui_state(), UpdateUiState::Checking);
        assert!(updates.is_busy());
        assert!(!updates.begin_check());

        updates.mark_current();
        assert_eq!(updates.ui_state(), UpdateUiState::Current);
        assert!(!updates.is_busy());
    }

    #[test]
    fn failed_operations_leave_no_busy_flag_behind() {
        let mut updates = UpdateController::default();
        assert!(updates.begin_check());

        updates.mark_failed();

        assert_eq!(updates.ui_state(), UpdateUiState::Error);
        assert!(!updates.is_busy());
    }

    #[test]
    fn download_progress_tracks_bytes_verification_and_rejects_stale_updates() {
        let mut updates = UpdateController::default();
        assert!(!updates.update_download_progress(10, 100, false));
        assert!(updates.downloading_progress().is_none());

        let available = VerifiedUpdate::for_test("2.0.0", "a".repeat(64), 1024);
        assert!(updates.begin_check());
        updates.mark_available(available);
        assert!(updates.begin_download().is_some());
        assert_eq!(updates.ui_state(), UpdateUiState::Downloading);
        assert!(updates.is_busy());

        assert!(updates.update_download_progress(512, 1024, false));
        let (update, progress) = updates
            .downloading_progress()
            .expect("downloading progress is present");
        assert_eq!(update.version(), "2.0.0");
        assert!((progress.fraction() - 0.5).abs() < 1e-6);
        assert!(!progress.verifying);

        assert!(updates.update_download_progress(1024, 1024, true));
        let (_, verifying_progress) = updates
            .downloading_progress()
            .expect("verifying progress is present");
        assert!((verifying_progress.fraction() - 1.0).abs() < 1e-6);
        assert!(verifying_progress.verifying);

        updates.mark_failed();
        assert!(!updates.update_download_progress(1024, 1024, false));
        assert!(updates.downloading_progress().is_none());
    }

    #[test]
    fn release_url_and_ui_state_project_exclusively_from_lifecycle() {
        let mut updates = UpdateController::default();
        assert!(updates.release_url().is_none());
        assert_eq!(updates.ui_state(), UpdateUiState::Ready);

        assert!(updates.begin_check());
        assert!(updates.release_url().is_none());
        assert_eq!(updates.ui_state(), UpdateUiState::Checking);

        let available = VerifiedUpdate::for_test("2.1.0", "b".repeat(64), 2048);
        updates.mark_available(available.clone());
        assert_eq!(updates.ui_state(), UpdateUiState::Available);
        assert_eq!(updates.release_url(), Some(available.release_url()));

        assert!(updates.begin_download().is_some());
        assert_eq!(updates.ui_state(), UpdateUiState::Downloading);
        assert_eq!(updates.release_url(), Some(available.release_url()));

        updates.mark_downloaded(PathBuf::from("setup.exe"), available.clone());
        assert_eq!(updates.ui_state(), UpdateUiState::Verified);
        assert_eq!(updates.release_url(), Some(available.release_url()));

        assert!(updates.begin_install().is_some());
        assert_eq!(updates.ui_state(), UpdateUiState::Installing);
        assert_eq!(updates.release_url(), Some(available.release_url()));

        updates.mark_failed();
        assert_eq!(updates.ui_state(), UpdateUiState::Error);
        assert!(updates.release_url().is_none());
    }
}
