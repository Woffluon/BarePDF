use super::TabSet;
use barepdf_core::{DocumentId, PageCount};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Debug, Clone)]
pub(crate) struct ReadyDocument {
    id: DocumentId,
    path: PathBuf,
    page_count: PageCount,
    started_at: Instant,
}

impl ReadyDocument {
    #[must_use]
    pub(crate) fn new(
        id: DocumentId,
        path: PathBuf,
        page_count: PageCount,
        started_at: Instant,
    ) -> Self {
        Self {
            id,
            path,
            page_count,
            started_at,
        }
    }

    #[must_use]
    pub(crate) const fn id(&self) -> DocumentId {
        self.id
    }

    #[must_use]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub(crate) const fn page_count(&self) -> PageCount {
        self.page_count
    }

    #[must_use]
    pub(crate) const fn started_at(&self) -> Instant {
        self.started_at
    }
}

#[derive(Debug, Clone)]
pub(crate) enum PendingDocumentOpen {
    Opening {
        id: DocumentId,
        path: PathBuf,
        started_at: Instant,
    },
    PasswordRequired {
        id: DocumentId,
        path: PathBuf,
        started_at: Instant,
    },
    Failed {
        path: PathBuf,
    },
}

#[derive(Debug, Clone, Default)]
pub(crate) struct TabDocumentSlot {
    pub(crate) active: Option<ReadyDocument>,
    pub(crate) pending: Option<PendingDocumentOpen>,
}

impl TabDocumentSlot {
    #[must_use]
    pub(crate) const fn is_loading(&self) -> bool {
        matches!(
            self.pending,
            Some(
                PendingDocumentOpen::Opening { .. } | PendingDocumentOpen::PasswordRequired { .. }
            )
        )
    }

    #[must_use]
    pub(crate) const fn pending_id(&self) -> Option<DocumentId> {
        match &self.pending {
            Some(
                PendingDocumentOpen::Opening { id, .. }
                | PendingDocumentOpen::PasswordRequired { id, .. },
            ) => Some(*id),
            Some(PendingDocumentOpen::Failed { .. }) | None => None,
        }
    }

    #[must_use]
    pub(crate) fn pending_path(&self) -> Option<&Path> {
        match &self.pending {
            Some(
                PendingDocumentOpen::Opening { path, .. }
                | PendingDocumentOpen::PasswordRequired { path, .. },
            ) => Some(path),
            Some(PendingDocumentOpen::Failed { .. }) | None => None,
        }
    }

    #[must_use]
    pub(crate) fn failed_path(&self) -> Option<&Path> {
        match &self.pending {
            Some(PendingDocumentOpen::Failed { path }) => Some(path),
            Some(
                PendingDocumentOpen::Opening { .. } | PendingDocumentOpen::PasswordRequired { .. },
            )
            | None => None,
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Application {
    pub(crate) tabs: TabSet,
}

impl Application {
    #[must_use]
    pub(crate) fn ready_document(&self) -> Option<&ReadyDocument> {
        self.tabs.active()?.document.active.as_ref()
    }
}
