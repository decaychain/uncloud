//! Text typed into the file editor that is not saved yet. It is kept outside
//! the editor, because the Back button, a new sign-in or a reload take the
//! editor away without asking.

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use serde::{Deserialize, Serialize};
use uncloud_common::FileResponse;

use super::tauri::is_tauri;
use super::use_before_unload::use_before_unload;
use crate::state::AuthState;

const STORAGE_KEY: &str = "uncloud_text_drafts";
/// Writing waits for a pause in the typing.
const STORE_DELAY_MS: u32 = 400;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextDraft {
    /// The account that typed it.
    pub owner: String,
    pub file: FileResponse,
    pub text: String,
    /// Names the stored content the text is based on.
    pub checksum: Option<String>,
    pub crlf: bool,
}

#[derive(Debug, Clone, Default)]
pub struct TextDrafts {
    drafts: Vec<TextDraft>,
    /// The file whose editor is on screen.
    open: Option<String>,
}

impl TextDrafts {
    /// The drafts from before a reload.
    pub fn stored() -> Self {
        Self {
            drafts: read_storage().unwrap_or_default(),
            open: None,
        }
    }

    pub fn get(&self, file_id: &str) -> Option<&TextDraft> {
        self.drafts.iter().find(|draft| draft.file.id == file_id)
    }

    pub fn put(&mut self, draft: TextDraft) {
        match self.drafts.iter_mut().find(|d| d.file.id == draft.file.id) {
            Some(existing) => *existing = draft,
            None => self.drafts.push(draft),
        }
    }

    pub fn remove(&mut self, file_id: &str) {
        self.drafts.retain(|draft| draft.file.id != file_id);
    }

    pub fn opened(&mut self, file_id: &str) {
        self.open = Some(file_id.to_string());
    }

    pub fn closed(&mut self, file_id: &str) {
        if self.open.as_deref() == Some(file_id) {
            self.open = None;
        }
    }

    /// Files with a draft whose editor is not on screen.
    pub fn waiting(&self) -> Vec<FileResponse> {
        self.drafts
            .iter()
            .filter(|draft| self.open.as_ref() != Some(&draft.file.id))
            .map(|draft| draft.file.clone())
            .collect()
    }

    fn has_other_owner(&self, user_id: &str) -> bool {
        self.drafts.iter().any(|draft| draft.owner != user_id)
    }

    fn keep_owner(&mut self, user_id: &str) {
        self.drafts.retain(|draft| draft.owner == user_id);
    }
}

/// A browser may be shared, so there the text goes with the tab. The apps
/// belong to one person, and Android ends them in the background.
fn storage() -> Option<web_sys::Storage> {
    let window = web_sys::window()?;
    if is_tauri() {
        window.local_storage().ok()?
    } else {
        window.session_storage().ok()?
    }
}

fn read_storage() -> Option<Vec<TextDraft>> {
    serde_json::from_str(&storage()?.get_item(STORAGE_KEY).ok()??).ok()
}

fn write_storage(drafts: &[TextDraft]) -> bool {
    let Some(storage) = storage() else {
        return drafts.is_empty();
    };
    if drafts.is_empty() {
        storage.remove_item(STORAGE_KEY).is_ok()
    } else {
        serde_json::to_string(drafts).is_ok_and(|json| storage.set_item(STORAGE_KEY, &json).is_ok())
    }
}

#[derive(Clone, Copy)]
pub struct DraftStorageFailed(pub Signal<bool>);

/// Mounted once at the app root.
pub fn use_text_drafts_guard(mut drafts: Signal<TextDrafts>, auth: Signal<AuthState>) {
    // The same person may sign in again and go on; anybody else must not see it.
    use_effect(move || {
        let user = auth.read().user.as_ref().map(|user| user.id.clone());
        if let Some(user) = user {
            if drafts.peek().has_other_owner(&user) {
                drafts.write().keep_owner(&user);
            }
        }
    });

    let DraftStorageFailed(mut failed) =
        use_context_provider(|| DraftStorageFailed(Signal::new(false)));
    let mut last_change = use_signal(|| 0u32);
    use_effect(move || {
        let _ = drafts.read();
        let change = last_change.peek().wrapping_add(1);
        last_change.set(change);
        spawn(async move {
            TimeoutFuture::new(STORE_DELAY_MS).await;
            // Only the latest snapshot retries, even when storage stays full.
            while *last_change.peek() == change {
                let write_failed = !write_storage(&drafts.peek().drafts);
                if *failed.peek() != write_failed {
                    failed.set(write_failed);
                }
                if !write_failed {
                    break;
                }
                TimeoutFuture::new(5000).await;
            }
        });
    });

    use_before_unload(move || {
        let drafts = drafts.peek();
        write_storage(&drafts.drafts);
        !drafts.drafts.is_empty()
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(owner: &str, id: &str, text: &str) -> TextDraft {
        TextDraft {
            owner: owner.into(),
            file: serde_json::from_value(serde_json::json!({
                "id": id, "name": "notes.txt", "mime_type": "text/plain", "size_bytes": 1,
                "parent_id": null, "created_at": "", "updated_at": "",
            }))
            .unwrap(),
            text: text.into(),
            checksum: None,
            crlf: false,
        }
    }

    #[test]
    fn only_drafts_without_an_open_editor_are_waiting() {
        let mut drafts = TextDrafts::default();
        drafts.put(draft("alice", "a", "one"));
        drafts.put(draft("alice", "a", "two"));
        drafts.put(draft("alice", "b", "three"));
        assert_eq!(drafts.get("a").unwrap().text, "two");
        let waiting = |drafts: &TextDrafts| -> Vec<String> {
            drafts.waiting().into_iter().map(|file| file.id).collect()
        };
        drafts.opened("a");
        assert_eq!(waiting(&drafts), ["b"]);
        drafts.closed("b");
        assert_eq!(waiting(&drafts), ["b"]);
        drafts.closed("a");
        assert_eq!(waiting(&drafts), ["a", "b"]);
    }

    #[test]
    fn another_account_does_not_get_the_drafts() {
        let mut drafts = TextDrafts::default();
        drafts.put(draft("alice", "a", "one"));
        assert!(!drafts.has_other_owner("alice"));
        assert!(drafts.has_other_owner("bob"));
        drafts.keep_owner("bob");
        assert!(drafts.get("a").is_none());
    }
}
