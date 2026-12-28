use super::{Application, PendingDocumentOpen, ReadyDocument};
use barepdf_core::{DocumentId, PageCount, PageIndex};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Debug, Clone)]
pub(crate) enum OpenTransition {
    Ready(ReadyDocument),
    InvalidPageCount,
    Stale,
}

impl Application {
    pub(crate) fn begin_open(&mut self, id: DocumentId, path: PathBuf, started_at: Instant) {
        let title = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("document.pdf")
            .to_string();
        let target_tab_id = if self.tabs.active().and_then(|tab| tab.path.as_ref()) == Some(&path) {
            self.tabs.active_id()
        } else {
            match self.tabs.open(path.clone(), title) {
                super::OpenTab::Existing(tab_id) | super::OpenTab::Created(tab_id) => Some(tab_id),
                super::OpenTab::Full => return,
            }
        };
        let Some(tab_id) = target_tab_id else {
            return;
        };
        if let Some(tab) = self.tabs.tabs_mut().iter_mut().find(|tab| tab.id == tab_id) {
            tab.document.pending = Some(PendingDocumentOpen::Opening {
                id,
                path,
                started_at,
            });
        }
    }

    #[must_use]
    pub(crate) fn opened(
        &mut self,
        id: DocumentId,
        raw_page_count: u32,
        max_page_count: u32,
    ) -> OpenTransition {
        let Some(tab) = self.find_tab_by_pending_id_mut(id) else {
            return OpenTransition::Stale;
        };
        let pending = tab.document.pending.take();
        let (path, started_at) = match pending {
            Some(
                PendingDocumentOpen::Opening {
                    path, started_at, ..
                }
                | PendingDocumentOpen::PasswordRequired {
                    path, started_at, ..
                },
            ) => (path, started_at),
            Some(failed @ PendingDocumentOpen::Failed { .. }) => {
                tab.document.pending = Some(failed);
                return OpenTransition::Stale;
            }
            None => return OpenTransition::Stale,
        };
        let Some(page_count) =
            PageCount::new(raw_page_count).filter(|page_count| page_count.get() <= max_page_count)
        else {
            tab.document.pending = Some(PendingDocumentOpen::Failed { path });
            return OpenTransition::InvalidPageCount;
        };
        let ready = ReadyDocument::new(id, path, page_count, started_at);
        tab.document.active = Some(ready.clone());
        OpenTransition::Ready(ready)
    }

    #[must_use]
    pub(crate) fn require_password(&mut self, id: DocumentId) -> bool {
        let Some(tab) = self.find_tab_by_pending_id_mut(id) else {
            return false;
        };
        let pending = tab.document.pending.take();
        match pending {
            Some(
                PendingDocumentOpen::Opening {
                    path, started_at, ..
                }
                | PendingDocumentOpen::PasswordRequired {
                    path, started_at, ..
                },
            ) => {
                tab.document.pending = Some(PendingDocumentOpen::PasswordRequired {
                    id,
                    path,
                    started_at,
                });
                true
            }
            Some(failed @ PendingDocumentOpen::Failed { .. }) => {
                tab.document.pending = Some(failed);
                false
            }
            None => false,
        }
    }

    #[must_use]
    pub(crate) fn fail(&mut self, id: DocumentId) -> Option<PathBuf> {
        let tab = self.find_tab_by_pending_id_mut(id)?;
        let pending = tab.document.pending.take();
        match pending {
            Some(
                PendingDocumentOpen::Opening { path, .. }
                | PendingDocumentOpen::PasswordRequired { path, .. },
            ) => {
                tab.document.pending = Some(PendingDocumentOpen::Failed { path: path.clone() });
                Some(path)
            }
            Some(failed @ PendingDocumentOpen::Failed { .. }) => {
                tab.document.pending = Some(failed);
                None
            }
            None => None,
        }
    }

    pub(crate) fn cancel_open(&mut self, id: DocumentId) {
        if let Some(tab) = self.find_tab_by_pending_id_mut(id) {
            tab.document.pending = None;
        }
    }

    pub(crate) fn fail_active_path(&mut self, path: PathBuf) {
        if let Some(tab) = self.tabs.active_mut() {
            tab.document.active = None;
            tab.document.pending = Some(PendingDocumentOpen::Failed { path });
        }
    }

    #[must_use]
    pub(crate) fn pending_path(&self) -> Option<&Path> {
        self.tabs.active()?.document.pending_path()
    }

    #[must_use]
    pub(crate) fn is_pending(&self, id: DocumentId) -> bool {
        self.tabs
            .tabs()
            .iter()
            .any(|tab| tab.document.pending_id() == Some(id))
    }

    #[must_use]
    pub(crate) fn failed_path(&self) -> Option<&Path> {
        self.tabs.active()?.document.failed_path()
    }

    #[must_use]
    pub(crate) fn page_index(&self, raw: u32) -> Option<PageIndex> {
        PageIndex::new(raw, self.ready_document()?.page_count())
    }

    fn find_tab_by_pending_id_mut(&mut self, id: DocumentId) -> Option<&mut super::tabs::TabState> {
        self.tabs
            .tabs_mut()
            .iter_mut()
            .find(|tab| tab.document.pending_id() == Some(id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc_id(raw: u64) -> DocumentId {
        DocumentId::new(raw).expect("non-zero test document id")
    }

    fn opening() -> (Application, DocumentId, PathBuf) {
        let mut application = Application::default();
        let id = doc_id(7);
        let path = PathBuf::from("fixture.pdf");
        application.begin_open(id, path.clone(), Instant::now());
        (application, id, path)
    }

    #[test]
    fn stale_open_event_does_not_replace_pending_document() {
        let (mut application, _, path) = opening();

        assert!(matches!(
            application.opened(doc_id(8), 3, 10_000),
            OpenTransition::Stale
        ));
        assert_eq!(application.pending_path(), Some(path.as_path()));
    }

    #[test]
    fn password_flow_preserves_pending_document_until_opened() {
        let (mut application, id, path) = opening();

        assert!(application.require_password(id));
        assert_eq!(application.pending_path(), Some(path.as_path()));
        assert!(matches!(
            application.opened(id, 3, 10_000),
            OpenTransition::Ready(_)
        ));
        assert!(application.pending_path().is_none());
        assert_eq!(
            application.ready_document().map(ReadyDocument::path),
            Some(path.as_path())
        );
    }

    #[test]
    fn invalid_page_count_becomes_retryable_failure() {
        let (mut application, id, path) = opening();

        assert!(matches!(
            application.opened(id, 10_001, 10_000),
            OpenTransition::InvalidPageCount
        ));
        assert_eq!(application.failed_path(), Some(path.as_path()));
        assert!(application.ready_document().is_none());
    }

    #[test]
    fn page_index_is_bounded_by_ready_document() {
        let (mut application, id, _) = opening();
        assert!(matches!(
            application.opened(id, 2, 10_000),
            OpenTransition::Ready(_)
        ));

        assert_eq!(application.page_index(1).map(PageIndex::get), Some(1));
        assert!(application.page_index(2).is_none());
    }

    #[test]
    fn opening_replacement_keeps_previous_tab_ready() {
        let (mut application, id, original_path) = opening();
        assert!(matches!(
            application.opened(id, 2, 10_000),
            OpenTransition::Ready(_)
        ));

        application.begin_open(doc_id(8), PathBuf::from("replacement.pdf"), Instant::now());

        assert!(application.tabs.tabs().iter().any(|tab| {
            tab.path.as_deref() == Some(original_path.as_path()) && tab.document.active.is_some()
        }));
    }

    #[test]
    fn cancel_open_clears_only_pending_and_preserves_active_document() {
        let (mut application, first_id, path) = opening();
        assert!(matches!(
            application.opened(first_id, 2, 10_000),
            OpenTransition::Ready(_)
        ));

        let reload_id = doc_id(9);
        application.begin_open(reload_id, path.clone(), Instant::now());
        assert!(application.is_pending(reload_id));
        assert_eq!(
            application.ready_document().map(ReadyDocument::id),
            Some(first_id)
        );

        application.cancel_open(reload_id);
        assert!(!application.is_pending(reload_id));
        assert!(application.pending_path().is_none());
        assert_eq!(
            application.ready_document().map(ReadyDocument::id),
            Some(first_id)
        );
    }

    #[test]
    fn event_from_background_tab_is_stale() {
        let (mut application, first_id, _) = opening();
        assert!(matches!(
            application.opened(first_id, 2, 10_000),
            OpenTransition::Ready(_)
        ));
        let second_id = doc_id(8);
        application.begin_open(second_id, PathBuf::from("second.pdf"), Instant::now());

        assert!(matches!(
            application.opened(first_id, 2, 10_000),
            OpenTransition::Stale
        ));
    }

    #[test]
    fn missing_dormant_path_becomes_failed_without_active_document() {
        let (mut application, id, path) = opening();
        assert!(matches!(
            application.opened(id, 1, 10_000),
            OpenTransition::Ready(_)
        ));

        application.fail_active_path(path.clone());

        assert_eq!(application.failed_path(), Some(path.as_path()));
        assert!(application.ready_document().is_none());
    }

    #[test]
    fn background_tab_opening_transitions_to_ready_independently() {
        let mut application = Application::default();
        let first_id = doc_id(10);
        let first_path = PathBuf::from("first.pdf");
        application.begin_open(first_id, first_path.clone(), Instant::now());

        let second_id = doc_id(20);
        let second_path = PathBuf::from("second.pdf");
        application.begin_open(second_id, second_path.clone(), Instant::now());

        assert_eq!(
            application.tabs.active().and_then(|t| t.path.as_ref()),
            Some(&second_path)
        );

        assert!(matches!(
            application.opened(first_id, 5, 10_000),
            OpenTransition::Ready(_)
        ));

        let tab1 = application
            .tabs
            .tabs()
            .iter()
            .find(|t| t.path.as_ref() == Some(&first_path))
            .expect("first tab exists");
        assert!(tab1.document.active.is_some());
        assert!(tab1.document.pending.is_none());

        let tab2 = application
            .tabs
            .tabs()
            .iter()
            .find(|t| t.path.as_ref() == Some(&second_path))
            .expect("second tab exists");
        assert!(matches!(
            tab2.document.pending,
            Some(PendingDocumentOpen::Opening { id, .. }) if id == second_id
        ));
    }

    #[test]
    fn background_tab_require_password_and_failure_work_independently() {
        let mut application = Application::default();
        let first_id = doc_id(30);
        let first_path = PathBuf::from("pwd_bg.pdf");
        application.begin_open(first_id, first_path.clone(), Instant::now());

        let second_id = doc_id(40);
        let second_path = PathBuf::from("active.pdf");
        application.begin_open(second_id, second_path.clone(), Instant::now());

        assert!(application.require_password(first_id));
        let tab1 = application
            .tabs
            .tabs()
            .iter()
            .find(|t| t.path.as_ref() == Some(&first_path))
            .expect("first tab exists");
        assert!(matches!(
            tab1.document.pending,
            Some(PendingDocumentOpen::PasswordRequired { id, .. }) if id == first_id
        ));

        assert_eq!(application.fail(first_id), Some(first_path.clone()));
        let tab1 = application
            .tabs
            .tabs()
            .iter()
            .find(|t| t.path.as_ref() == Some(&first_path))
            .expect("first tab exists");
        assert!(matches!(
            tab1.document.pending,
            Some(PendingDocumentOpen::Failed { ref path }) if path == &first_path
        ));
    }
}
