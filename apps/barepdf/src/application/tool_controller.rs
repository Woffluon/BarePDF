use super::ports::{
    ToolControllerError, ToolEvent, ToolJobKey, ToolOperation, ToolRequest, ToolService,
    ToolServiceError,
};
use barepdf_core::SecretPassword;
use barepdf_pdf::conversion::CancellationToken;
use std::path::PathBuf;
use std::time::Instant;

pub(crate) struct ActiveToolJob {
    pub(crate) key: ToolJobKey,
    pub(crate) cancellation: CancellationToken,
}

pub(crate) struct ToolController {
    worker: Box<dyn ToolService>,
    active_job: Option<ActiveToolJob>,
    stopped: bool,
}

impl ToolController {
    pub(crate) fn new(worker: Box<dyn ToolService>) -> Self {
        Self {
            worker,
            active_job: None,
            stopped: false,
        }
    }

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
    ) -> Result<(), ToolControllerError> {
        if self.stopped {
            return Err(ToolControllerError::Stopped);
        }
        if self.active_job.is_some() {
            return Err(ToolControllerError::Busy);
        }
        let cancellation = self.worker.submit(ToolRequest::new(key, operation))?;
        self.active_job = Some(ActiveToolJob { key, cancellation });
        Ok(())
    }

    pub(crate) fn cancel(&self) -> bool {
        let Some(active) = self.active_job.as_ref() else {
            return false;
        };
        self.worker.cancel(active.key, &active.cancellation);
        true
    }

    pub(crate) fn provide_password(
        &self,
        source: PathBuf,
        mut password: SecretPassword,
    ) -> Result<bool, ToolControllerError> {
        if self.stopped {
            password.clear();
            return Err(ToolControllerError::Stopped);
        }
        let Some(active) = self.active_job.as_ref() else {
            password.clear();
            return Ok(false);
        };
        self.worker.provide_password(active.key, source, password)?;
        Ok(true)
    }

    #[must_use]
    pub(crate) fn try_recv_event(&self) -> Option<ToolEvent> {
        self.worker.try_recv_event()
    }

    pub(crate) fn request_shutdown(&mut self) {
        let _ = self.cancel();
        self.active_job = None;
        self.stopped = true;
        self.worker.request_shutdown();
    }

    pub(crate) fn shutdown_until(&mut self, deadline: Instant) -> Result<(), ToolServiceError> {
        let _ = self.cancel();
        self.active_job = None;
        self.stopped = true;
        self.worker.shutdown_until(deadline)
    }

    #[cfg(test)]
    pub(crate) fn shutdown(&mut self) -> Result<(), ToolServiceError> {
        let _ = self.cancel();
        self.active_job = None;
        self.stopped = true;
        self.worker.shutdown()
    }

    #[cfg(test)]
    pub(crate) fn set_active_for_test(&mut self, active_job: Option<ActiveToolJob>) {
        self.active_job = active_job;
    }

    #[cfg(test)]
    pub(crate) fn install_worker_for_test(
        &mut self,
        worker: Box<dyn ToolService>,
        active_job: ActiveToolJob,
    ) {
        self.worker = worker;
        self.active_job = Some(active_job);
        self.stopped = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    struct MockToolService {
        cancelled: Arc<AtomicBool>,
        shutdown_requested: Arc<AtomicBool>,
        submitted: Arc<Mutex<Vec<ToolJobKey>>>,
        passwords: Arc<Mutex<Vec<(ToolJobKey, PathBuf)>>>,
        events: Arc<Mutex<Vec<ToolEvent>>>,
    }

    impl MockToolService {
        fn new() -> Self {
            Self {
                cancelled: Arc::new(AtomicBool::new(false)),
                shutdown_requested: Arc::new(AtomicBool::new(false)),
                submitted: Arc::new(Mutex::new(Vec::new())),
                passwords: Arc::new(Mutex::new(Vec::new())),
                events: Arc::new(Mutex::new(Vec::new())),
            }
        }
    }

    impl ToolService for MockToolService {
        fn submit(&self, request: ToolRequest) -> Result<CancellationToken, ToolServiceError> {
            self.submitted.lock().expect("test mutex").push(request.key);
            Ok(request.cancellation())
        }

        fn provide_password(
            &self,
            key: ToolJobKey,
            source: PathBuf,
            mut password: SecretPassword,
        ) -> Result<(), ToolServiceError> {
            password.clear();
            self.passwords
                .lock()
                .expect("test mutex")
                .push((key, source));
            Ok(())
        }

        fn cancel(&self, _key: ToolJobKey, cancellation: &CancellationToken) {
            cancellation.cancel();
            self.cancelled.store(true, Ordering::Release);
        }

        fn try_recv_event(&self) -> Option<ToolEvent> {
            let mut guard = self.events.lock().expect("test mutex");
            if guard.is_empty() {
                None
            } else {
                Some(guard.remove(0))
            }
        }

        fn request_shutdown(&mut self) {
            self.shutdown_requested.store(true, Ordering::Release);
        }

        fn shutdown_until(&mut self, _deadline: Instant) -> Result<(), ToolServiceError> {
            self.shutdown_requested.store(true, Ordering::Release);
            Ok(())
        }

        #[cfg(test)]
        fn shutdown(&mut self) -> Result<(), ToolServiceError> {
            self.shutdown_requested.store(true, Ordering::Release);
            Ok(())
        }
    }

    #[test]
    fn submit_rejects_busy_and_stopped_and_forwards_password_and_cancel() {
        let mock = MockToolService::new();
        let cancelled = mock.cancelled.clone();
        let shutdown_requested = mock.shutdown_requested.clone();
        let mut controller = ToolController::new(Box::new(mock));

        let key = ToolJobKey::new(1, 2, 3);
        assert!(controller.submit(key, ToolOperation::Test).is_ok());
        assert!(controller.is_busy());
        assert_eq!(controller.active_key(), Some(key));
        assert!(matches!(
            controller.submit(ToolJobKey::new(2, 2, 3), ToolOperation::Test),
            Err(ToolControllerError::Busy)
        ));

        assert!(matches!(
            controller.provide_password(
                PathBuf::from("secret.pdf"),
                SecretPassword::new("pw".into())
            ),
            Ok(true)
        ));
        assert!(controller.cancel());
        assert!(cancelled.load(Ordering::Acquire));

        controller.clear_active();
        assert!(!controller.is_busy());
        assert!(matches!(
            controller.provide_password(
                PathBuf::from("secret.pdf"),
                SecretPassword::new("pw".into())
            ),
            Ok(false)
        ));

        assert!(controller.shutdown().is_ok());
        assert!(shutdown_requested.load(Ordering::Acquire));
        assert!(matches!(
            controller.submit(ToolJobKey::new(3, 2, 3), ToolOperation::Test),
            Err(ToolControllerError::Stopped)
        ));
        assert!(matches!(
            controller.provide_password(
                PathBuf::from("secret.pdf"),
                SecretPassword::new("pw".into())
            ),
            Err(ToolControllerError::Stopped)
        ));
    }
}
