use super::Application;
use barepdf_core::DocumentId;
use barepdf_render::RenderGeneration;

#[must_use]
pub(crate) fn accepts_render_event(
    application: &Application,
    document_id: DocumentId,
    event_generation: Option<RenderGeneration>,
    current_generation: RenderGeneration,
) -> bool {
    application
        .ready_document()
        .is_some_and(|document| document.id() == document_id)
        && event_generation.is_none_or(|generation| generation == current_generation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::OpenTransition;
    use std::path::PathBuf;
    use std::time::Instant;

    fn doc_id(raw: u64) -> DocumentId {
        DocumentId::new(raw).expect("non-zero test document id")
    }

    #[test]
    fn rejects_stale_document_and_generation() {
        let mut application = Application::default();
        let id = doc_id(7);
        application.begin_open(id, PathBuf::from("fixture.pdf"), Instant::now());
        assert!(matches!(
            application.opened(id, 2, 10_000),
            OpenTransition::Ready(_)
        ));

        let gen4 = RenderGeneration::new(4);
        let gen3 = RenderGeneration::new(3);
        assert!(accepts_render_event(&application, id, Some(gen4), gen4));
        assert!(!accepts_render_event(&application, id, Some(gen3), gen4));
        assert!(!accepts_render_event(&application, doc_id(8), None, gen4));
    }

    #[test]
    fn event_after_active_tab_close_is_rejected() {
        let mut application = Application::default();
        let id = doc_id(1);
        application.begin_open(id, PathBuf::from("fixture.pdf"), Instant::now());
        assert!(matches!(
            application.opened(id, 1, 10_000),
            OpenTransition::Ready(_)
        ));
        let active_tab = application.tabs.active_id();
        assert!(active_tab.is_some_and(|tab| application.tabs.close(tab)));

        let gen1 = RenderGeneration::new(1);
        assert!(!accepts_render_event(&application, id, Some(gen1), gen1));
    }
}
