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
    unsaved: Signal<u32>,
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
        unsaved: use_signal(|| 0),
    };
    let changes = use_library_changes();
    let mut last_request = use_signal(|| 0u32);

    if *this.id.peek() != id {
        this.id.set(id);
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
        let request = *last_request.peek() + 1;
        last_request.set(request);
        let Some(id) = (this.id)() else {
            return;
        };
        spawn(async move {
            let result = use_playlists::get_playlist(&id).await;
            // With changes on their way this answer is already out of date.
            // They ask again when they are through.
            if *last_request.peek() != request || *this.unsaved.peek() > 0 {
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
        self.load_error.set(None);
        self.retries += 1;
    }

    pub fn remove(mut self, file_id: String) {
        let Some(id) = self.id.peek().clone() else {
            return;
        };
        self.tracks.write().retain(|t| t.file.id != file_id);
        self.save(async move { use_playlists::remove_from_playlist(&id, &[&file_id]).await });
    }

    /// Move the track at `from` to the place of the one at `to`.
    pub fn reorder(mut self, from: usize, to: usize) {
        let Some(id) = self.id.peek().clone() else {
            return;
        };
        if from == to || from >= self.tracks.peek().len() {
            return;
        }
        let ids: Vec<String> = {
            let mut tracks = self.tracks.write();
            let track = tracks.remove(from);
            let to = to.min(tracks.len());
            tracks.insert(to, track);
            tracks.iter().map(|t| t.file.id.clone()).collect()
        };
        self.save(async move {
            let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
            use_playlists::reorder_playlist(&id, &ids).await
        });
    }

    /// Everybody showing playlists reloads afterwards, and so does this one,
    /// which also takes back what could not be saved.
    fn save(mut self, request: impl Future<Output = Result<(), String>> + 'static) {
        self.unsaved += 1;
        self.problem.set(None);
        spawn(async move {
            if let Err(e) = request.await {
                self.problem.set(Some(e));
            }
            self.unsaved -= 1;
            if *self.unsaved.peek() == 0 {
                let next = self.dirty.peek().0.wrapping_add(1);
                self.dirty.set(PlaylistDirtyTick(next));
            }
        });
    }
}
