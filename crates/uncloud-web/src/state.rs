use std::cell::Cell;
use std::rc::Rc;

use chrono::{DateTime, Local};
use keepass::db::Database;
use serde::{Deserialize, Serialize};
use uncloud_common::{TrackResponse, UserResponse};

// ── Vault session (KeePass) ───────────────────────────────────────────────

/// A decrypted KeePass database with what is needed to save it again.
#[derive(Clone)]
pub struct VaultState {
    pub db: Database,
    pub file_id: String,
    pub file_name: String,
    pub master_password: String,
    /// SHA-256 of the stored file these contents came from, so a save can tell
    /// whether another device replaced it in the meantime.
    pub checksum: String,
    pub converted_from: Option<String>,
    revision: u64,
    saved_revision: u64,
    /// Revision and checksum of uploads without a confirmed result. The server
    /// may have stored one of them although the answer never arrived.
    unconfirmed: Vec<(u64, String)>,
}

impl VaultState {
    pub fn new(
        db: Database,
        file_id: String,
        file_name: String,
        master_password: String,
        checksum: String,
    ) -> Self {
        Self {
            db,
            file_id,
            file_name,
            master_password,
            checksum,
            converted_from: None,
            revision: 0,
            saved_revision: 0,
            unconfirmed: Vec::new(),
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.revision != self.saved_revision
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn mark_changed(&mut self) {
        self.revision += 1;
    }

    /// Record a finished save. Edits made while it ran keep the vault dirty.
    pub fn mark_saved(&mut self, revision: u64, checksum: String) {
        self.saved_revision = revision;
        self.checksum = checksum;
        self.converted_from = None;
        self.unconfirmed.clear();
    }

    pub fn upload_started(&mut self, revision: u64, checksum: String) {
        self.unconfirmed.push((revision, checksum));
    }

    pub fn has_unconfirmed(&self) -> bool {
        !self.unconfirmed.is_empty()
    }

    /// If the stored file is one of this vault's own unconfirmed uploads, go
    /// on from there instead of taking it for somebody else's change.
    pub fn adopt_upload(&mut self, stored: &str) -> bool {
        let Some((revision, checksum)) = self
            .unconfirmed
            .iter()
            .find(|(_, checksum)| checksum.eq_ignore_ascii_case(stored))
            .cloned()
        else {
            return false;
        };
        self.mark_saved(revision, checksum);
        true
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum VaultSaveError {
    /// The stored file is no longer the one that was opened.
    Conflict,
    Failed(String),
}

/// App-level state for the password vault. Lives at the app root so an
/// unlocked vault outlives a quick detour to another page.
#[derive(Clone, Default)]
pub struct VaultSession {
    pub vault: Option<VaultState>,
    /// The vault is hidden until the master password is entered again. Only a
    /// vault whose changes could not be saved stays in memory like this.
    pub locked: bool,
    /// Sign-out can cancel an active save even when another task started it.
    pub active_save: Option<futures::future::AbortHandle>,
    pub save_error: Option<VaultSaveError>,
    /// The signed-in user the vault belongs to.
    pub owner: Option<String>,
    // Not part of the reactive state: every key press updates it.
    last_active_at: Rc<Cell<Option<DateTime<Local>>>>,
}

impl VaultSession {
    pub fn open(&mut self, vault: VaultState, owner: Option<String>) {
        *self = Self {
            vault: Some(vault),
            owner,
            ..Self::default()
        };
        self.bump();
    }

    pub fn is_open(&self) -> bool {
        self.vault.is_some() && !self.locked
    }

    pub fn is_dirty(&self) -> bool {
        self.vault.as_ref().is_some_and(VaultState::is_dirty)
    }

    /// Hide the vault, and forget it unless that would lose changes.
    pub fn lock(&mut self) {
        if self.is_dirty() {
            self.locked = true;
        } else {
            self.clear();
        }
    }

    pub fn unlock(&mut self) {
        self.locked = false;
        self.bump();
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn bump(&self) {
        self.last_active_at.set(Some(Local::now()));
    }

    pub fn is_stale(&self, ttl: chrono::Duration) -> bool {
        self.is_open()
            && self
                .last_active_at
                .get()
                .is_some_and(|at| Local::now() - at > ttl)
    }
}

#[cfg(test)]
mod vault_session_tests {
    use super::*;

    fn session() -> VaultSession {
        let mut session = VaultSession::default();
        session.open(
            VaultState::new(
                Database::new(),
                "id".into(),
                "a.kdbx".into(),
                "pw".into(),
                "old".into(),
            ),
            Some("user".into()),
        );
        session
    }

    #[test]
    fn locking_forgets_a_saved_vault_but_keeps_unsaved_changes() {
        let mut saved = session();
        saved.lock();
        assert!(saved.vault.is_none());

        let mut dirty = session();
        dirty.vault.as_mut().unwrap().mark_changed();
        dirty.lock();
        assert!(!dirty.is_open());
        assert!(dirty.is_dirty());
        dirty.unlock();
        assert!(dirty.is_open());
    }

    #[test]
    fn edits_made_during_a_save_stay_unsaved() {
        let mut session = session();
        let vault = session.vault.as_mut().unwrap();
        vault.mark_changed();
        let saving = vault.revision();
        vault.mark_changed();
        vault.mark_saved(saving, "new".into());
        assert!(vault.is_dirty());
        assert_eq!(vault.checksum, "new");
        vault.mark_saved(vault.revision(), "newer".into());
        assert!(!vault.is_dirty());
    }

    #[test]
    fn an_unconfirmed_upload_is_recognised_but_a_foreign_change_is_not() {
        let mut session = session();
        let vault = session.vault.as_mut().unwrap();
        vault.mark_changed();
        vault.upload_started(vault.revision(), "first".into());
        assert!(!vault.adopt_upload("foreign"));
        assert_eq!(vault.checksum, "old");

        vault.mark_changed();
        assert!(vault.adopt_upload("first"));
        assert_eq!(vault.checksum, "first");
        assert!(vault.is_dirty(), "the later edit is not stored yet");
        assert!(!vault.has_unconfirmed());

        vault.upload_started(vault.revision(), "second".into());
        assert!(vault.adopt_upload("second"));
        assert!(!vault.is_dirty());
    }

    #[test]
    fn only_an_open_idle_vault_is_stale() {
        let mut session = session();
        let ttl = chrono::Duration::minutes(5);
        assert!(!session.is_stale(ttl));
        session
            .last_active_at
            .set(Some(Local::now() - chrono::Duration::minutes(6)));
        assert!(session.is_stale(ttl));
        session.clear();
        assert!(!session.is_stale(ttl));
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FontScale {
    Small,
    Default,
    Large,
    XLarge,
}

impl Default for FontScale {
    fn default() -> Self {
        FontScale::Default
    }
}

impl FontScale {
    /// Base font size in pixels applied to the document root.
    /// All Tailwind rem-based sizes scale from this.
    pub fn px(self) -> u32 {
        match self {
            FontScale::Small => 14,
            FontScale::Default => 16,
            FontScale::Large => 18,
            FontScale::XLarge => 20,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            FontScale::Small => "small",
            FontScale::Default => "default",
            FontScale::Large => "large",
            FontScale::XLarge => "xlarge",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "small" => Some(FontScale::Small),
            "default" => Some(FontScale::Default),
            "large" => Some(FontScale::Large),
            "xlarge" => Some(FontScale::XLarge),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ThemeState {
    pub dark: bool,
    pub font_scale: FontScale,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuthState {
    pub user: Option<UserResponse>,
    pub loading: bool,
}

impl AuthState {
    pub fn is_authenticated(&self) -> bool {
        self.user.is_some()
    }

    pub fn is_admin(&self) -> bool {
        self.user
            .as_ref()
            .map(|u| u.role == uncloud_common::UserRole::Admin)
            .unwrap_or(false)
    }

    pub fn feature_available(&self, feature: &str) -> bool {
        self.user
            .as_ref()
            .map(|u| {
                u.features_available
                    .iter()
                    .any(|enabled| enabled == feature)
            })
            .unwrap_or(false)
    }

    pub fn feature_enabled(&self, feature: &str) -> bool {
        self.user
            .as_ref()
            .map(|u| u.features_enabled.iter().any(|enabled| enabled == feature))
            .unwrap_or(false)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum ViewMode {
    #[default]
    Grid,
    List,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum RepeatMode {
    #[default]
    Off,
    All,
    One,
}

impl RepeatMode {
    pub fn cycle(self) -> Self {
        match self {
            RepeatMode::Off => RepeatMode::All,
            RepeatMode::All => RepeatMode::One,
            RepeatMode::One => RepeatMode::Off,
        }
    }
}

#[derive(Clone, PartialEq, Default)]
pub struct PlayerState {
    pub queue: Vec<TrackResponse>,
    pub current_index: usize,
    pub playing: bool,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    /// When shuffle is on, holds the pre-shuffle queue so we can restore order
    /// when shuffle is turned off.
    pub original_queue: Option<Vec<TrackResponse>>,
}

/// Set before navigation to make the target folder scroll-and-highlight a specific item.
/// FileBrowser reads and clears this after applying the highlight.
#[derive(Clone, Default, PartialEq)]
pub struct HighlightTarget {
    pub file_id: Option<String>,
}

/// Set before navigating to /passwords to auto-show an unlock card for a specific vault file.
/// The passwords page reads and clears this on mount.
#[derive(Clone, Default, PartialEq)]
pub struct VaultOpenTarget {
    pub file_id: Option<String>,
    pub file_name: Option<String>,
}

/// App-level live state for the admin storage rescan. Lifted out of the
/// Settings component so it survives navigation away from the settings
/// page — the SSE stream keeps updating it from anywhere.
#[derive(Clone, Default, PartialEq)]
pub struct RescanState {
    pub job: Option<crate::hooks::use_storages::RescanJob>,
    pub error: Option<String>,
    pub starting: bool,
}

/// ID of the playlist currently pinned to the right-side panel on Music
/// routes. `None` means no panel is shown. Persisted to localStorage so the
/// user's pin survives reloads.
#[derive(Clone, Default, PartialEq)]
pub struct PinnedPlaylistState(pub Option<String>);

/// Monotonic counter bumped whenever any playlist is mutated (track added,
/// removed, reordered). The pinned-playlist side panel listens to this and
/// re-fetches so the user sees their changes from any view immediately —
/// the server doesn't currently emit a playlist-specific SSE event.
#[derive(Clone, Default, PartialEq)]
pub struct PlaylistDirtyTick(pub u32);

/// Bumped whenever a music category is created, renamed, deleted, or its
/// folder membership changes. Sidebar + Library Categories dropdown listen
/// so the UI reflects new category state without a manual reload — there is
/// no server-side category SSE event.
#[derive(Clone, Default, PartialEq)]
pub struct MusicCategoryDirtyTick(pub u32);

/// Bumped whenever a mail account is created, updated, or deleted. The Mail
/// sidebar listens to this because mail account mutations happen inside the
/// Mail page, while the account list now lives in the global app sidebar.
#[derive(Clone, Default, PartialEq)]
pub struct MailAccountDirtyTick(pub u32);

impl PlayerState {
    pub fn current_track(&self) -> Option<&TrackResponse> {
        self.queue.get(self.current_index)
    }

    /// With repeat All or shuffle (and queue > 1), there's always a "next".
    pub fn has_next(&self) -> bool {
        if self.queue.is_empty() {
            return false;
        }
        if self.repeat == RepeatMode::All || self.shuffle && self.queue.len() > 1 {
            return true;
        }
        self.current_index + 1 < self.queue.len()
    }

    /// With repeat All or shuffle, "previous" is always available if queue > 1.
    pub fn has_prev(&self) -> bool {
        if self.queue.is_empty() {
            return false;
        }
        if self.repeat == RepeatMode::All || self.shuffle && self.queue.len() > 1 {
            return true;
        }
        self.current_index > 0
    }

    /// Picks the next track's index based on shuffle/repeat state.
    /// Used by both auto-advance (on track end) and the skip-forward button.
    /// `respect_repeat_one` is true only for auto-advance; skipping always moves on.
    pub fn next_index(&self, respect_repeat_one: bool) -> Option<usize> {
        if self.queue.is_empty() {
            return None;
        }
        if respect_repeat_one && self.repeat == RepeatMode::One {
            return Some(self.current_index);
        }
        if self.shuffle && self.queue.len() > 1 {
            return Some(pick_shuffle_index(self.queue.len(), self.current_index));
        }
        if self.current_index + 1 < self.queue.len() {
            return Some(self.current_index + 1);
        }
        if self.repeat == RepeatMode::All {
            return Some(0);
        }
        None
    }

    /// Picks the previous track's index. Mirrors `next_index` semantics.
    pub fn prev_index(&self) -> Option<usize> {
        if self.queue.is_empty() {
            return None;
        }
        if self.shuffle && self.queue.len() > 1 {
            return Some(pick_shuffle_index(self.queue.len(), self.current_index));
        }
        if self.current_index > 0 {
            return Some(self.current_index - 1);
        }
        if self.repeat == RepeatMode::All {
            return Some(self.queue.len().saturating_sub(1));
        }
        None
    }

    /// Toggle shuffle. Preserves the current track's position at index 0 of
    /// the reshuffled queue so the currently-playing song isn't interrupted.
    pub fn toggle_shuffle(&mut self) {
        if self.shuffle {
            // Turn OFF: restore the original order, move current_index to match
            // the currently playing track.
            if let Some(original) = self.original_queue.take() {
                let current_id = self
                    .queue
                    .get(self.current_index)
                    .map(|t| t.file.id.clone());
                self.queue = original;
                if let Some(cid) = current_id {
                    if let Some(pos) = self.queue.iter().position(|t| t.file.id == cid) {
                        self.current_index = pos;
                    }
                }
            }
            self.shuffle = false;
        } else {
            // Turn ON: save current order, shuffle the queue with current track first.
            if self.queue.len() <= 1 {
                self.shuffle = true;
                return;
            }
            self.original_queue = Some(self.queue.clone());
            let current = self.queue.remove(self.current_index);
            fisher_yates_shuffle(&mut self.queue);
            self.queue.insert(0, current);
            self.current_index = 0;
            self.shuffle = true;
        }
    }
}

/// Random index in [0, len) that is not `current`. Caller must ensure `len > 1`.
fn pick_shuffle_index(len: usize, current: usize) -> usize {
    let mut attempt = 0u32;
    loop {
        let r = (js_sys::Math::random() * len as f64).floor() as usize;
        let r = r.min(len - 1);
        if r != current || attempt > 8 {
            return r;
        }
        attempt += 1;
    }
}

fn fisher_yates_shuffle<T>(v: &mut [T]) {
    let len = v.len();
    if len < 2 {
        return;
    }
    for i in (1..len).rev() {
        let j = (js_sys::Math::random() * (i as f64 + 1.0)).floor() as usize;
        let j = j.min(i);
        v.swap(i, j);
    }
}
