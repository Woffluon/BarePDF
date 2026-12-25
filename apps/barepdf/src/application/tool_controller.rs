use crate::infrastructure::{
    CancellationToken, ToolEvent, ToolJobKey, ToolOperation, ToolRequest, ToolWorker,
};
use barepdf_core::SecretPassword;
use std::path::PathBuf;

pub(crate) struct ActiveToolJob {
    pub(crate) key: ToolJobKey,
    pub(crate) cancellation: CancellationToken,
}

#[derive(Default)]
pub(crate) struct ToolController {
    worker: Option<ToolWorker>,
    active_job: Option<ActiveToolJob>,
}

impl ToolController {
    #[must_use]
    pub(crate) const fn is_busy(&self) -> bool {
        self.active_job.is_some()
    }

    #[must_use]
    pub(crate) fn active_key(&self) -> Option<ToolJobKey> {
        self.active_job.as_ref().map(|job| job.key)
    }

    pub(crate) fn clear_active(&mut self) {
        self.active_job = None;
    }

    pub(crate) fn submit(
        &mut self,
        key: ToolJobKey,
        operation: ToolOperation,
    ) -> Result<(), String> {
        if self.active_job.is_some() {
            return Err("busy".to_owned());
        }
        if self.worker.is_none() {
            self.worker = Some(ToolWorker::spawn().map_err(|error| error.to_string())?);
        }
        let Some(worker) = self.worker.as_ref() else {
            return Err("PDF tool worker is unavailable".to_owned());
        };
        let cancellation = worker
            .submit(ToolRequest::new(key, operation))
            .map_err(|error| error.to_string())?;
        self.active_job = Some(ActiveToolJob { key, cancellation });
        Ok(())
    }

    pub(crate) fn cancel(&self) -> bool {
        let Some(active) = self.active_job.as_ref() else {
            return false;
        };
        if let Some(worker) = self.worker.as_ref() {
            worker.cancel(active.key, &active.cancellation);
        }
        true
    }

    pub(crate) fn provide_password(
        &self,
        source: PathBuf,
        mut password: SecretPassword,
    ) -> Result<bool, String> {
        let Some(active) = self.active_job.as_ref() else {
            password.clear();
            return Ok(false);
        };
        let Some(worker) = self.worker.as_ref() else {
            password.clear();
            return Ok(false);
        };
        worker
            .provide_password(active.key, source, password)
            .map(|()| true)
            .map_err(|error| error.to_string())
    }

    #[must_use]
    pub(crate) fn try_recv_event(&self) -> Option<ToolEvent> {
        self.worker.as_ref().and_then(ToolWorker::try_recv_event)
    }

    #[cfg(test)]
    pub(crate) fn set_active_for_test(&mut self, active_job: Option<ActiveToolJob>) {
        self.active_job = active_job;
    }

    #[cfg(test)]
    pub(crate) fn install_worker_for_test(
        &mut self,
        worker: ToolWorker,
        active_job: ActiveToolJob,
    ) {
        self.worker = Some(worker);
        self.active_job = Some(active_job);
    }
}
