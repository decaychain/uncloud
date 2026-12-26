use std::future::Future;

use dioxus::prelude::*;
use uncloud_common::TrackResponse;

use super::use_library_changes::use_library_changes;
use super::use_playlists;
use crate::state::PlaylistDirtyTick;

/// One playlist, kept up to date while on screen.
#[derive(Clone, Copy, PartialEq)]
pub struct Playlist {
    pub name: Signal<String>,
    pub description: Signal<Option<String>>,
    pub tracks: Signal<Vec<TrackResponse>>,
    pub loading: Signal<bool>,
    /// Why there is nothing to show.
    pub load_error: Signal<Option<String>>,
    /// Why the last change was not saved.
    pub problem: Signal<Option<String>>,
    /// The playlist does not exist any more.
    pub gone: Signal<bool>,
    id: Signal<Option<String>>,
    retries: Signal<u32>,
    dirty: Signal<PlaylistDirtyTick>,
    pub saving: Signal<bool>,
    revision: Signal<u32>,
}

pub fn use_playlist(id: Option<String>) -> Playlist {
    let mut this = Playlist {
        name: use_signal(String::new),
        description: use_signal(|| None),
        tracks: use_signal(Vec::new),
        loading: use_signal(|| true),
        load_error: use_signal(|| None),
        problem: use_signal(|| None),
        gone: use_signal(|| false),
        id: use_signal(|| id.clone()),
        retries: use_signal(|| 0),
        dirty: use_context::<Signal<PlaylistDirtyTick>>(),
        saving: use_signal(|| false),
        revision: use_signal(|| 0),
    };
    let changes = use_library_changes();
    let mut last_request = use_signal(|| 0u32);

    if *this.id.peek() != id {
        this.id.set(id);
        this.revision += 1;
        this.saving.set(false);
        this.name.set(String::new());
        this.description.set(None);
        this.tracks.write().clear();
        this.loading.set(true);
        this.load_error.set(None);
        this.problem.set(None);
        this.gone.set(false);
    }

    use_effect(move || {
        let _ = (this.dirty)();
        let _ = (this.retries)();
        let _ = changes();
        let Some(id) = (this.id)() else {
            return;
        };
        if *this.saving.peek() {
            return;
        }
        let revision = *this.revision.peek();
        let request = *last_request.peek() + 1;
        last_request.set(request);
        spawn(async move {
            let result = use_playlists::get_playlist(&id).await;
            // With changes on their way this answer is already out of date.
            // They ask again when they are through.
            if *last_request.peek() != request || *this.revision.peek() != revision {
                return;
            }
            match result {
                Ok(playlist) => {
                    this.name.set(playlist.name);
                    this.description.set(playlist.description);
                    this.tracks.set(playlist.tracks);
                    this.load_error.set(None);
                }
                Err(e) => {
                    if e == use_playlists::NOT_FOUND {
                        this.gone.set(true);
                    }
                    // A refresh that fails leaves what is on screen.
                    if *this.loading.peek() || *this.gone.peek() {
                        this.load_error.set(Some(e));
                    }
                }
            }
            this.loading.set(false);
        });
    });
    this
}

impl Playlist {
    pub fn retry(mut self) {
        self.loading.set(true);
        self.problem.set(None);
        self.load_error.set(None);
        self.retries += 1;
    }

    pub fn remove(mut self, file_id: String) {
        let Some(id) = self.id.peek().clone() else {
            return;
        };
        if *self.saving.peek() {
            return;
        }
        let before = self.tracks.peek().clone();
        self.tracks.write().retain(|t| t.file.id != file_id);
        self.save(before, async move {
            use_playlists::remove_from_playlist(&id, &[&file_id]).await
        });
    }

    /// Move the track at `from` to the place of the one at `to`.
    pub fn reorder(mut self, from: usize, to: usize) {
        let Some(id) = self.id.peek().clone() else {
            return;
        };
        if *self.saving.peek() || from == to || from >= self.tracks.peek().len() {
            return;
        }
        let before = self.tracks.peek().clone();
        let ids: Vec<String> = {
            let mut tracks = self.tracks.write();
            let track = tracks.remove(from);
            let to = to.min(tracks.len());
            tracks.insert(to, track);
            tracks.iter().map(|t| t.file.id.clone()).collect()
        };
        self.save(before, async move {
            let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
            use_playlists::reorder_playlist(&id, &ids).await
        });
    }

    /// One edit at a time so rollback never discards a later edit. A failed
    /// write must be reversible even when the subsequent refresh also fails.
    fn save(
        mut self,
        before: Vec<TrackResponse>,
        request: impl Future<Output = Result<(), String>> + 'static,
    ) {
        self.revision += 1;
        let revision = *self.revision.peek();
        self.saving.set(true);
        self.problem.set(None);
        spawn(async move {
            let result = request.await;
            if *self.revision.peek() == revision {
                if let Err(e) = result {
                    self.tracks.set(before);
                    self.problem.set(Some(e));
                }
                self.saving.set(false);
            }
            let next = self.dirty.peek().0.wrapping_add(1);
            self.dirty.set(PlaylistDirtyTick(next));
        });
    }
}
