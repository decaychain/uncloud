use super::album_grid::AlbumGrid;
use crate::components::load_error::LoadError;
use crate::hooks::use_music::LibraryScope;
use crate::hooks::{use_music, use_player};
use crate::state::PlayerState;
use dioxus::prelude::*;
use uncloud_common::MusicAlbumResponse;

#[component]
pub fn ArtistView(
    name: String,
    #[props(default = LibraryScope::All)] scope: LibraryScope,
    on_back: EventHandler<()>,
    on_album_select: EventHandler<MusicAlbumResponse>,
) -> Element {
    let player = use_context::<Signal<PlayerState>>();
    let mut albums: Signal<Vec<MusicAlbumResponse>> = use_signal(Vec::new);
    let mut loading = use_signal(|| true);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut play_error: Signal<Option<String>> = use_signal(|| None);
    let mut retries = use_signal(|| 0u32);
    let mut last_request = use_signal(|| 0u32);

    let name_effect = name.clone();
    let scope_effect = scope.clone();
    use_effect(use_reactive!(|(name_effect, scope_effect)| {
        let artist_name = name_effect;
        let scope = scope_effect;
        let _ = retries();
        let request = *last_request.peek() + 1;
        last_request.set(request);
        loading.set(true);
        error.set(None);
        spawn(async move {
            let result = use_music::list_artist_albums_scoped(&artist_name, &scope).await;
            if *last_request.peek() != request {
                return;
            }
            match result {
                Ok(a) => albums.set(a),
                Err(e) => error.set(Some(e)),
            }
            loading.set(false);
        });
    }));

    if loading() {
        return rsx! {
            div { class: "flex items-center justify-center py-20",
                span { class: "loading loading-spinner loading-lg" }
            }
        };
    }

    if let Some(err) = error() {
        return rsx! {
            LoadError {
                title: "Error loading albums",
                message: err,
                on_retry: move |_| retries += 1,
            }
        };
    }

    let scope_for_play = scope.clone();
    rsx! {
        div {
            div { class: "flex items-center gap-3 mb-4",
                button {
                    class: "btn btn-ghost btn-sm",
                    onclick: move |_| on_back.call(()),
                    "← Back"
                }
                h2 { class: "text-xl font-bold", "{name}" }
            }
            if let Some(err) = play_error() {
                div { class: "alert alert-error text-sm mb-3 break-words", "{err}" }
            }
            AlbumGrid {
                albums: albums(),
                on_select: on_album_select,
                on_play: move |album: MusicAlbumResponse| {
                    let player_sig = player;
                    let scope = scope_for_play.clone();
                    spawn(async move {
                        play_error.set(None);
                        match use_music::list_album_tracks_scoped(&album.artist, &album.name, &scope)
                            .await
                        {
                            Ok(tracks) => use_player::play_queue(player_sig, tracks, 0),
                            Err(e) => play_error.set(Some(e)),
                        }
                    });
                },
            }
        }
    }
}
