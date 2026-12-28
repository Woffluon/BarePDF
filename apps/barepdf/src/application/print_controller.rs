use super::ports::{PrintJobEvent, PrintJobRequest, PrintService, PrintServiceError};
use barepdf_core::SecretPassword;
use barepdf_platform::printing::{Copies, PrintJobId, PrintRange, PrinterSink};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, thiserror::Error)]
pub(crate) enum PrintControllerError {
    #[error("another print job is already active")]
    Busy,
    #[error("print job ID space is exhausted")]
    IdExhausted,
    #[error("print job is no longer active")]
    NotActive,
    #[error("print worker is stopped")]
    Stopped,
    #[error(transparent)]
    Worker(#[from] PrintServiceError),
}

struct ActivePrint {
    id: PrintJobId,
    cancel: Arc<AtomicBool>,
}

pub(crate) struct PrintController {
    worker: Box<dyn PrintService>,
    active: Option<ActivePrint>,
    next_id: u64,
    stopped: bool,
}

impl PrintController {
    pub(crate) fn new(worker: Box<dyn PrintService>) -> Self {
        Self {
            worker,
            active: None,
            next_id: 0,
            stopped: false,
        }
    }

    pub(crate) fn reserve_job(&mut self) -> Result<PrintJobId, PrintControllerError> {
        if self.stopped {
            return Err(PrintControllerError::Stopped);
        }
        if self.active.is_some() {
            return Err(PrintControllerError::Busy);
        }
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or(PrintControllerError::IdExhausted)?;
        let id = PrintJobId::new(self.next_id).ok_or(PrintControllerError::IdExhausted)?;
        self.active = Some(ActivePrint {
            id,
            cancel: Arc::new(AtomicBool::new(false)),
        });
        Ok(id)
    }

    pub(crate) fn release_reservation(&mut self, id: PrintJobId) {
        if self.active.as_ref().is_some_and(|active| active.id == id) {
            self.active = None;
        }
    }

    pub(crate) fn submit(
        &mut self,
        id: PrintJobId,
        path: PathBuf,
        title: String,
        range: PrintRange,
        copies: Copies,
        sink: Box<dyn PrinterSink>,
    ) -> Result<(), PrintControllerError> {
        self.submit_with_password(id, path, None, title, range, copies, sink)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn submit_with_password(
        &mut self,
        id: PrintJobId,
        path: PathBuf,
        password: Option<SecretPassword>,
        title: String,
        range: PrintRange,
        copies: Copies,
        sink: Box<dyn PrinterSink>,
    ) -> Result<(), PrintControllerError> {
        let cancel = self
            .active
            .as_ref()
            .filter(|active| active.id == id)
            .map(|active| active.cancel.clone())
            .ok_or(PrintControllerError::NotActive)?;
        let result = self.worker.submit(PrintJobRequest {
            id,
            path,
            password,
            title,
            range,
            copies,
            sink,
            cancel,
        });
        if result.is_err() {
            self.active = None;
        }
        result.map_err(Into::into)
    }

    pub(crate) fn cancel(&self) -> bool {
        self.active.as_ref().is_some_and(|active| {
            active.cancel.store(true, Ordering::Release);
            true
        })
    }

    #[must_use]
    pub(crate) fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub(crate) fn try_recv_event(&mut self) -> Option<PrintJobEvent> {
        loop {
            let event = self.worker.try_recv_event()?;
            let is_active = self
                .active
                .as_ref()
                .is_some_and(|active| active.id == event.job_id());
            if !is_active {
                continue;
            }
            if event.is_terminal() {
                self.active = None;
            }
            return Some(event);
        }
    }

    pub(crate) fn request_shutdown(&mut self) {
        let _ = self.cancel();
        self.active = None;
        self.stopped = true;
        self.worker.request_shutdown();
    }

    pub(crate) fn shutdown_until(
        &mut self,
        deadline: std::time::Instant,
    ) -> Result<(), PrintServiceError> {
        let _ = self.cancel();
        self.active = None;
        self.stopped = true;
        self.worker.shutdown_until(deadline)
    }

    #[cfg(test)]
    pub(crate) fn shutdown(&mut self) -> Result<(), PrintServiceError> {
        let _ = self.cancel();
        self.active = None;
        self.stopped = true;
        self.worker.shutdown()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::PrintWorker;

    #[test]
    fn concurrent_reservation_is_rejected_and_release_is_idempotent() {
        let worker = PrintWorker::spawn_fake_idle().expect("test worker should start");
        let mut controller = PrintController::new(Box::new(worker));
        let first = controller.reserve_job().expect("first job should reserve");

        assert!(matches!(
            controller.reserve_job(),
            Err(PrintControllerError::Busy)
        ));
        controller.release_reservation(first);
        controller.release_reservation(first);
        assert!(controller.reserve_job().is_ok());
        assert!(controller.shutdown().is_ok());
        assert!(matches!(
            controller.reserve_job(),
            Err(PrintControllerError::Stopped)
        ));
        assert!(controller.shutdown().is_ok());
    }

    #[test]
    fn submit_with_password_accepts_secret_password() {
        use barepdf_platform::printing::{PrintError, PrintPage};

        struct DummySink(PrintJobId);
        impl PrinterSink for DummySink {
            fn job_id(&self) -> PrintJobId {
                self.0
            }
            fn target_dpi(&self) -> u16 {
                300
            }
            fn begin(&mut self, _title: &str) -> Result<(), PrintError> {
                Ok(())
            }
            fn write_page(&mut self, _page: PrintPage<'_>) -> Result<(), PrintError> {
                Ok(())
            }
            fn finish(self: Box<Self>) -> Result<(), PrintError> {
                Ok(())
            }
        }

        let worker = PrintWorker::spawn_fake_idle().expect("test worker should start");
        let mut controller = PrintController::new(Box::new(worker));
        let id = controller.reserve_job().expect("job should reserve");
        let range = PrintRange::all(barepdf_core::PageCount::ONE);
        let result = controller.submit_with_password(
            id,
            PathBuf::from("secret.pdf"),
            Some(SecretPassword::new("top-secret".into())),
            "secret".into(),
            range,
            Copies::default(),
            Box::new(DummySink(id)),
        );
        assert!(result.is_ok());
        assert!(controller.shutdown().is_ok());
    }
}
