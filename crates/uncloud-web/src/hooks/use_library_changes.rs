use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use uncloud_common::ServerEvent;

/// Goes up when images or tracks may have changed. Uploads and their
/// processing arrive in bursts, so all changes within a second count as one.
pub fn use_library_changes() -> Signal<u32> {
    let mut changes = use_signal(|| 0u32);
    let mut scheduled = use_signal(|| false);
    let sse_event = use_context::<Signal<Option<ServerEvent>>>();
    use_effect(move || {
        let relevant = match &*sse_event.read() {
            // Dates of photos and tags of tracks come from processing.
            Some(ServerEvent::ProcessingCompleted {
                task_type, success, ..
            }) => *success && matches!(task_type.as_str(), "thumbnail" | "audio_metadata"),
            Some(event) => matches!(
                event,
                ServerEvent::FileCreated { .. }
                    | ServerEvent::FileUpdated { .. }
                    | ServerEvent::FileDeleted { .. }
                    | ServerEvent::FileRestored { .. }
                    | ServerEvent::FolderUpdated { .. }
                    | ServerEvent::FolderDeleted { .. }
                    | ServerEvent::FolderShared { .. }
                    | ServerEvent::FolderShareRevoked { .. }
                    | ServerEvent::RescanFinished { .. }
            ),
            None => false,
        };
        if !relevant || *scheduled.peek() {
            return;
        }
        scheduled.set(true);
        spawn(async move {
            TimeoutFuture::new(1_000).await;
            scheduled.set(false);
            changes += 1;
        });
    });
    changes
}
