//! Right-side playlist panel rendered alongside the Music browse routes on
//! wide screens. Shows the currently pinned playlist's tracks so users can
//! see additions in real time while browsing the library.

use dioxus::prelude::*;

use crate::components::icons::{IconExternalLink, IconMusic, IconPause, IconPlay, IconX};
use crate::hooks::{use_player, use_playlist::use_playlist};
use crate::router::Route;
use crate::state::{PinnedPlaylistState, PlayerState};

#[component]
pub fn PlaylistSidePanel() -> Element {
    let mut pinned = use_context::<Signal<PinnedPlaylistState>>();
    let mut player = use_context::<Signal<PlayerState>>();
    // Layout renders the panel only while something is pinned.
    let playlist = use_playlist(pinned().0);
    use_effect(move || {
        if (playlist.gone)() {
            pinned.set(PinnedPlaylistState(None));
        }
    });
    let Some(panel_pid) = pinned().0 else {
        return rsx! {};
    };
    let name = playlist.name;

    let current_playing_id = player().current_track().map(|t| t.file.id.clone());
    let is_playing = player().playing;
    let track_list = (playlist.tracks)();
    let track_count = track_list.len();
    let tracks_for_play_all = track_list.clone();

    rsx! {
        div { class: "card bg-base-100 border border-base-300 sticky top-4",
            // Header
            div { class: "p-3 border-b border-base-300 flex items-center justify-between gap-2",
                div { class: "min-w-0 flex-1",
                    div { class: "text-xs uppercase tracking-wide text-base-content/50", "Pinned playlist" }
                    div { class: "font-semibold truncate", title: "{name}", "{name}" }
                }
                div { class: "flex items-center gap-1 shrink-0",
                    Link {
                        to: Route::MusicPlaylist { id: panel_pid.clone() },
                        class: "btn btn-ghost btn-xs btn-circle",
                        title: "Open playlist",
                        IconExternalLink { class: "w-4 h-4".to_string() }
                    }
                    button {
                        class: "btn btn-ghost btn-xs btn-circle",
                        title: "Unpin",
                        onclick: move |_| pinned.set(PinnedPlaylistState(None)),
                        IconX { class: "w-4 h-4".to_string() }
                    }
                }
            }

            // Body
            div { class: "p-2 max-h-[60vh] overflow-y-auto",
                if let Some(problem) = (playlist.problem)() {
                    div { class: "text-sm text-error p-2 break-words", "{problem}"
                        button { class: "btn btn-xs", onclick: move |_| playlist.retry(), "Reload" }
                    }
                }
                if (playlist.loading)() {
                    div { class: "flex items-center justify-center py-8",
                        span { class: "loading loading-spinner loading-md" }
                    }
                } else if let Some(err) = (playlist.load_error)() {
                    div { class: "text-sm text-error p-3",
                        p { class: "break-words", "{err}" }
                        button { class: "btn btn-xs mt-2", onclick: move |_| playlist.retry(), "Retry" }
                    }
                } else if track_list.is_empty() {
                    div { class: "flex flex-col items-center justify-center py-8 gap-2 text-center",
                        IconMusic { class: "w-8 h-8 text-base-content/30".to_string() }
                        p { class: "text-xs text-base-content/60",
                            "No tracks yet. Add some from the music library."
                        }
                    }
                } else {
                    ul { class: "menu menu-sm w-full p-0 gap-0.5",
                        for (idx, track) in track_list.iter().enumerate() {
                            {
                                let title = track.audio.title.as_deref()
                                    .unwrap_or(&track.file.name).to_string();
                                let artist = track.audio.artist.as_deref()
                                    .unwrap_or("Unknown").to_string();
                                let file_id = track.file.id.clone();
                                let is_current = current_playing_id.as_deref() == Some(&track.file.id);
                                let tracks_for_play = track_list.clone();

                                let row_class = if is_current && is_playing {
                                    "flex items-center gap-2 px-2 py-1 rounded bg-primary/10 group"
                                } else {
                                    "flex items-center gap-2 px-2 py-1 rounded hover:bg-base-200 group"
                                };

                                rsx! {
                                    li { key: "{file_id}",
                                        div { class: "{row_class}",
                                            // Play / pause
                                            button {
                                                class: "btn btn-ghost btn-xs btn-circle shrink-0",
                                                onclick: move |_| {
                                                    if is_current {
                                                        player.write().playing = !is_playing;
                                                    } else {
                                                        use_player::play_queue(player, tracks_for_play.clone(), idx);
                                                    }
                                                },
                                                if is_current && is_playing {
                                                    IconPause { class: "w-3 h-3".to_string() }
                                                } else {
                                                    IconPlay { class: "w-3 h-3".to_string() }
                                                }
                                            }
                                            // Title + artist
                                            div { class: "flex-1 min-w-0",
                                                div {
                                                    class: if is_current && is_playing { "text-sm font-medium truncate text-primary" } else { "text-sm font-medium truncate" },
                                                    title: "{title}",
                                                    "{title}"
                                                }
                                                div { class: "text-xs text-base-content/60 truncate", title: "{artist}", "{artist}" }
                                            }
                                            // Remove
                                            button {
                                                class: "btn btn-ghost btn-xs btn-circle shrink-0 text-error uc-reveal",
                                                title: "Remove from playlist",
                                                disabled: (playlist.saving)(),
                                                onclick: move |_| playlist.remove(file_id.clone()),
                                                IconX { class: "w-3 h-3".to_string() }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Footer with Play All
            if !track_list.is_empty() {
                div { class: "p-2 border-t border-base-300",
                    button {
                        class: "btn btn-primary btn-sm btn-block",
                        onclick: move |_| use_player::play_queue(player, tracks_for_play_all.clone(), 0),
                        IconPlay { class: "w-4 h-4".to_string() }
                        "Play all ({track_count})"
                    }
                }
            }
        }
    }
}
