use super::track_list::TrackList;
use crate::components::icons::{IconMusic, IconPlay};
use crate::components::load_error::LoadError;
use crate::hooks::use_music::LibraryScope;
use crate::hooks::{api, use_music, use_player};
use crate::state::PlayerState;
use dioxus::prelude::*;
use uncloud_common::TrackResponse;

#[component]
pub fn AlbumView(
    artist: String,
    album: String,
    #[props(default = LibraryScope::All)] scope: LibraryScope,
    on_back: EventHandler<()>,
) -> Element {
    let player = use_context::<Signal<PlayerState>>();
    let mut tracks: Signal<Vec<TrackResponse>> = use_signal(Vec::new);
    let mut loading = use_signal(|| true);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut retries = use_signal(|| 0u32);
    let mut last_request = use_signal(|| 0u32);

    let artist_effect = artist.clone();
    let album_effect = album.clone();
    let scope_effect = scope.clone();
    use_effect(use_reactive!(|(
        artist_effect,
        album_effect,
        scope_effect,
    )| {
        let a = artist_effect;
        let b = album_effect;
        let s = scope_effect;
        let _ = retries();
        let request = *last_request.peek() + 1;
        last_request.set(request);
        loading.set(true);
        error.set(None);
        spawn(async move {
            let result = use_music::list_album_tracks_scoped(&a, &b, &s).await;
            if *last_request.peek() != request {
                return;
            }
            match result {
                Ok(t) => tracks.set(t),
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
                title: "Error loading album",
                message: err,
                on_retry: move |_| retries += 1,
            }
        };
    }

    let track_list = tracks();
    let total_tracks = track_list.len();
    let cover_src = track_list
        .iter()
        .find(|t| t.audio.has_cover_art)
        .map(|t| api::authenticated_media_url(&format!("/files/{}/thumb", t.file.id)));
    let year_str = track_list
        .first()
        .and_then(|t| t.audio.year)
        .map(|y| format!("{}", y));

    let tracks_for_play_all = track_list.clone();
    let tracks_for_row = track_list.clone();

    rsx! {
        div {
            div { class: "flex items-center gap-3 mb-4",
                button {
                    class: "btn btn-ghost btn-sm",
                    onclick: move |_| on_back.call(()),
                    "← Back"
                }
            }

            // Album header
            div { class: "flex gap-4 mb-6",
                if let Some(src) = cover_src {
                    img {
                        class: "w-32 h-32 object-cover rounded-xl shadow",
                        src: "{src}",
                    }
                } else {
                    div { class: "w-32 h-32 flex items-center justify-center bg-base-200 rounded-xl shadow",
                        IconMusic { class: "w-12 h-12 text-base-content/40".to_string() }
                    }
                }
                div { class: "flex flex-col justify-center",
                    h2 { class: "text-xl font-bold", "{album}" }
                    p { class: "text-base-content/70", "{artist}" }
                    div { class: "flex gap-2 text-sm text-base-content/50 mt-1",
                        if let Some(y) = &year_str {
                            span { "{y}" }
                            span { "·" }
                        }
                        span { "{total_tracks} tracks" }
                    }
                    button {
                        class: "btn btn-primary btn-sm mt-2 w-fit",
                        onclick: move |_| {
                            use_player::play_queue(player, tracks_for_play_all.clone(), 0);
                        },
                        IconPlay { class: "w-4 h-4".to_string() }
                        "Play All"
                    }
                }
            }

            TrackList {
                tracks: tracks_for_row,
                show_artist: false,
                show_album: false,
                on_play: move |idx: usize| {
                    use_player::play_queue(player, tracks().clone(), idx);
                },
            }
        }
    }
}
