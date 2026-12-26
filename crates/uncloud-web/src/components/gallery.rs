use crate::components::icons::IconImage;
use crate::components::lightbox::Lightbox;
use crate::components::load_error::LoadError;
use crate::components::scroll_sentinel::ScrollSentinel;
use crate::hooks::use_library_changes::use_library_changes;
use crate::hooks::{api, use_files};
use crate::router::Route;
use dioxus::prelude::*;
use std::collections::{HashMap, HashSet};
use uncloud_common::{AlbumResponse, FileResponse, GalleryResponse, ServerEvent};

// ── Date grouping ────────────────────────────────────────────────────────────

/// Gallery date = EXIF `captured_at` when known, else upload `created_at`.
/// This matches the server's sort order.
fn gallery_date(file: &FileResponse) -> &str {
    file.captured_at.as_deref().unwrap_or(&file.created_at)
}

/// Groups files by date label. Returns `(label, indices_into_files)`.
fn group_by_date(files: &[FileResponse]) -> Vec<(String, Vec<usize>)> {
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    let mut current_label = String::new();

    for (i, file) in files.iter().enumerate() {
        let label = format_date_label(gallery_date(file));
        if label != current_label {
            current_label = label.clone();
            groups.push((label, vec![i]));
        } else if let Some(last) = groups.last_mut() {
            last.1.push(i);
        }
    }
    groups
}

/// Format an ISO 8601 date string as "14 March 2026".
fn format_date_label(iso: &str) -> String {
    if iso.len() < 10 {
        return iso.to_string();
    }
    let date_part = &iso[..10];
    let parts: Vec<&str> = date_part.split('-').collect();
    if parts.len() != 3 {
        return date_part.to_string();
    }
    let year = parts[0];
    let month = match parts[1] {
        "01" => "January",
        "02" => "February",
        "03" => "March",
        "04" => "April",
        "05" => "May",
        "06" => "June",
        "07" => "July",
        "08" => "August",
        "09" => "September",
        "10" => "October",
        "11" => "November",
        "12" => "December",
        _ => parts[1],
    };
    let day = parts[2].trim_start_matches('0');
    format!("{} {} {}", day, month, year)
}

// ── GalleryThumbnail ─────────────────────────────────────────────────────────

#[component]
fn GalleryThumbnail(
    id: String,
    name: String,
    thumb_ver: u32,
    on_click: EventHandler<()>,
) -> Element {
    // Track which version last 404'd so a bumped `thumb_ver` (from an SSE
    // ProcessingCompleted event) triggers a retry automatically.
    let mut ver_when_failed: Signal<Option<u32>> = use_signal(|| None);
    let show_thumb = ver_when_failed() != Some(thumb_ver);
    let src = api::authenticated_media_url(&format!("/files/{}/thumb?v={}", id, thumb_ver));

    rsx! {
        div {
            class: "aspect-square cursor-pointer overflow-hidden rounded bg-base-200 hover:ring-2 hover:ring-primary transition-all",
            title: "{name}",
            onclick: move |_| on_click.call(()),
            if show_thumb {
                img {
                    class: "w-full h-full object-cover",
                    src: "{src}",
                    loading: "lazy",
                    onerror: move |_| ver_when_failed.set(Some(thumb_ver)),
                }
            } else {
                div { class: "flex items-center justify-center w-full h-full text-base-content/30",
                    IconImage { class: "w-8 h-8".to_string() }
                }
            }
        }
    }
}

// ── Shared states ────────────────────────────────────────────────────────────

#[component]
fn Loading() -> Element {
    rsx! {
        div { class: "flex items-center justify-center py-20",
            span { class: "loading loading-spinner loading-lg" }
        }
    }
}

#[component]
fn NothingIncluded(title: String) -> Element {
    rsx! {
        div { class: "flex flex-col items-center justify-center py-20 gap-3",
            IconImage { class: "w-12 h-12 text-base-content/30".to_string() }
            h3 { class: "text-lg font-semibold", "{title}" }
            p { class: "text-base-content/60 text-center max-w-md",
                "Right-click a folder in Files, open \"Properties\" and include it on the Gallery tab."
            }
        }
    }
}

// ── ImageFeed ────────────────────────────────────────────────────────────────

/// The time limit is per page: a long list may take many of them.
async fn read_page(
    cursor: Option<&str>,
    limit: Option<u32>,
    folder_id: Option<&str>,
    file_id: Option<&str>,
) -> Result<GalleryResponse, String> {
    bounded(use_files::list_gallery(cursor, limit, folder_id, file_id)).await
}

async fn bounded<T>(
    read: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    use futures::future::{select, Either};
    let timeout = gloo_timers::future::TimeoutFuture::new(30_000);
    futures::pin_mut!(read);
    match select(read, timeout).await {
        Either::Left((result, _)) => result,
        Either::Right(_) => Err("Loading images timed out.".into()),
    }
}

/// An image whose date changed between two reads can be on both pages. The
/// later page has its current place.
fn append_page(shown: &mut Vec<FileResponse>, page: Vec<FileResponse>) {
    let added: HashSet<&str> = page.iter().map(|f| f.id.as_str()).collect();
    shown.retain(|f| !added.contains(f.id.as_str()));
    shown.extend(page);
}

/// Keep the latest occurrence of each ID without rescanning earlier pages.
/// Vacated slots are compacted once, when the reload is ready to display.
#[derive(Default)]
struct ReloadImages {
    slots: Vec<Option<FileResponse>>,
    positions: HashMap<String, usize>,
}

impl ReloadImages {
    fn extend(&mut self, files: Vec<FileResponse>) {
        for file in files {
            if let Some(old) = self.positions.insert(file.id.clone(), self.slots.len()) {
                self.slots[old] = None;
            }
            self.slots.push(Some(file));
        }
    }

    fn finish(self) -> Vec<FileResponse> {
        self.slots.into_iter().flatten().collect()
    }
}

enum PhotoLocation {
    Missing,
    InFeed,
    // Older servers can confirm existence but not timeline inclusion.
    Legacy(chrono::DateTime<chrono::FixedOffset>),
}

fn photo_date(file: &FileResponse) -> Result<chrono::DateTime<chrono::FixedOffset>, String> {
    chrono::DateTime::parse_from_rfc3339(gallery_date(file)).map_err(|e| e.to_string())
}

async fn locate_photo(folder_id: Option<&str>, id: &str) -> Result<PhotoLocation, String> {
    let check = read_page(None, Some(1), folder_id, Some(id)).await?;
    if check.files.is_empty() {
        return Ok(PhotoLocation::Missing);
    }
    if check.files.iter().any(|file| file.id == id) {
        return Ok(PhotoLocation::InFeed);
    }

    // An unrelated image means the server ignored file_id. Use the current
    // capture date to bound the search, and only display actual gallery rows.
    let Some(file) = bounded(use_files::find_file(id)).await? else {
        return Ok(PhotoLocation::Missing);
    };
    if file.id != id
        || !file.mime_type.starts_with("image/")
        || folder_id.is_some_and(|folder| file.parent_id.as_deref() != Some(folder))
    {
        return Ok(PhotoLocation::Missing);
    }
    Ok(PhotoLocation::Legacy(photo_date(&file)?))
}

/// Recheck the visible range after every await. Scrolling and lightbox
/// navigation can advance while a replacement list is being assembled.
async fn load_newest(
    folder_id: Option<&str>,
    images: Signal<Vec<FileResponse>>,
    open_image: Signal<Option<String>>,
) -> Result<GalleryResponse, String> {
    let limit = (!images.peek().is_empty()).then_some(200);
    let mut loaded = ReloadImages::default();
    let mut cursor = None;
    let mut following: Option<(String, PhotoLocation)> = None;
    'pages: loop {
        let page = read_page(cursor.as_deref(), limit, folder_id, None).await?;
        loaded.extend(page.files);
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }

        // Passing the previous capture date doesn't prove the image was
        // deleted. Check membership in this exact feed before following it
        // into older pages. A removed image shouldn't trigger a full scan.
        while loaded.positions.len() >= images.peek().len() {
            let open = open_image.peek().clone();
            let Some(id) = open else {
                break 'pages;
            };
            if loaded.positions.contains_key(&id) {
                break 'pages;
            }
            let Some((_, location)) = following.as_ref().filter(|(target, _)| target == &id) else {
                let location = locate_photo(folder_id, &id).await?;
                following = Some((id, location));
                continue; // scrolling or navigation may have changed the target
            };
            match location {
                PhotoLocation::Missing => break 'pages,
                PhotoLocation::InFeed => break,
                PhotoLocation::Legacy(date) => {
                    // The server sorts by descending date, then descending ID.
                    if let Some(Some(last)) = loaded.slots.last() {
                        if (photo_date(last)?, &last.id) <= (*date, &id) {
                            break 'pages;
                        }
                    }
                    break;
                }
            }
        }
    }
    Ok(GalleryResponse {
        files: loaded.finish(),
        next_cursor: cursor,
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Reload {
    Idle,
    Running,
    Queued,
}

/// All images of the gallery, or those of one folder.
#[component]
fn ImageFeed(folder_id: Option<String>, by_date: bool) -> Element {
    let mut images: Signal<Vec<FileResponse>> = use_signal(Vec::new);
    let mut next_cursor: Signal<Option<String>> = use_signal(|| None);
    let mut loading = use_signal(|| true);
    let mut loading_more = use_signal(|| false);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut more_error: Signal<Option<String>> = use_signal(|| None);
    let mut thumb_vers: Signal<HashMap<String, u32>> = use_signal(HashMap::new);
    let mut lightbox_index: Signal<Option<usize>> = use_signal(|| None);
    // Follows the viewer. Not read while rendering, so that going to the next
    // image does not render the whole grid again.
    let mut open_image: Signal<Option<String>> = use_signal(|| None);
    let mut retries = use_signal(|| 0u32);
    let mut reload = use_signal(|| Reload::Idle);
    let mut page_epoch = use_signal(|| 0u32);
    let changes = use_library_changes();
    // AlbumView keys this feed by folder so navigation drops pending reads.
    let folder = use_signal(|| folder_id);

    let sse_event = use_context::<Signal<Option<ServerEvent>>>();
    use_effect(move || {
        if let Some(ServerEvent::ProcessingCompleted {
            file_id,
            task_type,
            success: true,
        }) = sse_event()
        {
            if task_type == "thumbnail" {
                *thumb_vers.write().entry(file_id).or_insert(0) += 1;
            }
        }
    });

    use_effect(move || {
        let _ = changes();
        let _ = retries();
        if *reload.peek() != Reload::Idle {
            reload.set(Reload::Queued);
            return;
        }
        reload.set(Reload::Running);
        let folder = folder.peek().clone();
        spawn(async move {
            loop {
                let result = load_newest(folder.as_deref(), images, open_image).await;
                match result {
                    Ok(page) => {
                        let gone = open_image
                            .peek()
                            .as_ref()
                            .is_some_and(|id| page.files.iter().all(|f| f.id != *id));
                        if gone {
                            lightbox_index.set(None);
                            open_image.set(None);
                        }
                        // A pending page can contain older metadata even when
                        // the boundary is unchanged. Re-arm the sentinel only
                        // on success so a stalled reload never blocks scrolling.
                        if *loading_more.peek() || *next_cursor.peek() != page.next_cursor {
                            page_epoch += 1;
                            loading_more.set(false);
                            more_error.set(None);
                            next_cursor.set(page.next_cursor);
                        }
                        images.set(page.files);
                        error.set(None);
                    }
                    Err(e) if images.peek().is_empty() => error.set(Some(e)),
                    Err(_) => {}
                }
                loading.set(false);
                if *reload.peek() != Reload::Queued {
                    reload.set(Reload::Idle);
                    break;
                }
                reload.set(Reload::Running);
            }
        });
    });

    let mut load_more = move || {
        if *loading_more.peek() {
            return;
        }
        let Some(cursor) = next_cursor.peek().clone() else {
            return;
        };
        let folder = folder.peek().clone();
        let mine = *page_epoch.peek();
        loading_more.set(true);
        more_error.set(None);
        spawn(async move {
            let result = read_page(Some(&cursor), None, folder.as_deref(), None).await;
            if *page_epoch.peek() != mine {
                return;
            }
            match result {
                Ok(page) => {
                    append_page(&mut images.write(), page.files);
                    next_cursor.set(page.next_cursor);
                }
                Err(e) => more_error.set(Some(e)),
            }
            loading_more.set(false);
        });
    };

    if loading() {
        return rsx! { Loading {} };
    }
    if let Some(err) = error() {
        return rsx! {
            LoadError {
                title: "Error loading images",
                message: err,
                on_retry: move |_| {
                    loading.set(true);
                    retries += 1;
                },
            }
        };
    }
    let imgs = images();
    if imgs.is_empty() {
        return if folder.read().is_none() {
            rsx! { NothingIncluded { title: "No images in your Gallery yet" } }
        } else {
            rsx! {
                div { class: "flex flex-col items-center justify-center py-20 gap-3",
                    IconImage { class: "w-12 h-12 text-base-content/30".to_string() }
                    h3 { class: "text-lg font-semibold", "No images in this album" }
                }
            }
        };
    }

    let groups = if by_date {
        group_by_date(&imgs)
    } else {
        vec![(String::new(), (0..imgs.len()).collect())]
    };

    rsx! {
        div { class: "space-y-1",
            for (date_label, indices) in groups {
                div {
                    if !date_label.is_empty() {
                        div { class: "sticky top-16 z-10 bg-base-100/90 backdrop-blur-sm py-2 -mx-4 px-4",
                            h2 { class: "text-sm font-semibold text-base-content/70 uppercase tracking-wide", "{date_label}" }
                        }
                    }
                    div { class: "grid grid-cols-3 sm:grid-cols-4 md:grid-cols-5 lg:grid-cols-6 xl:grid-cols-8 gap-1 mt-2",
                        for idx in indices {
                            GalleryThumbnail {
                                key: "{imgs[idx].id}",
                                id: imgs[idx].id.clone(),
                                name: imgs[idx].name.clone(),
                                thumb_ver: thumb_vers.read().get(&imgs[idx].id).copied().unwrap_or(0),
                                on_click: {
                                    let id = imgs[idx].id.clone();
                                    move |_| {
                                        open_image.set(Some(id.clone()));
                                        lightbox_index.set(Some(idx));
                                    }
                                },
                            }
                        }
                    }
                }
            }

            if let Some(err) = more_error() {
                div { class: "flex flex-wrap items-center justify-center gap-3 py-6 text-sm",
                    span { class: "text-error break-words", "{err}" }
                    button { class: "btn btn-sm", onclick: move |_| load_more(), "Retry" }
                }
            } else {
                for cursor in next_cursor() {
                    div { key: "{cursor}-{page_epoch}", class: "flex justify-center py-6",
                        if loading_more() {
                            span { class: "loading loading-spinner loading-sm" }
                        }
                        ScrollSentinel { on_visible: move |_| load_more() }
                    }
                }
            }
        }

        if let Some(idx) = lightbox_index() {
            Lightbox {
                images: imgs.clone(),
                initial_index: idx,
                on_navigate: move |id| open_image.set(Some(id)),
                on_close: move |_| {
                    lightbox_index.set(None);
                    open_image.set(None);
                },
            }
        }
    }
}

// ── AlbumsGrid ───────────────────────────────────────────────────────────────

#[component]
fn AlbumsGrid(on_select: EventHandler<AlbumResponse>) -> Element {
    let mut albums: Signal<Vec<AlbumResponse>> = use_signal(Vec::new);
    let mut loading = use_signal(|| true);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut retries = use_signal(|| 0u32);
    let mut generation = use_signal(|| 0u32);
    let changes = use_library_changes();

    use_effect(move || {
        let _ = changes();
        let _ = retries();
        let mine = *generation.peek() + 1;
        generation.set(mine);
        spawn(async move {
            let result = use_files::list_gallery_albums().await;
            if *generation.peek() != mine {
                return;
            }
            match result {
                Ok(a) => {
                    albums.set(a);
                    error.set(None);
                }
                Err(e) if albums.peek().is_empty() => error.set(Some(e)),
                Err(_) => {}
            }
            loading.set(false);
        });
    });

    if loading() {
        return rsx! { Loading {} };
    }

    if let Some(err) = error() {
        return rsx! {
            LoadError {
                title: "Error loading albums",
                message: err,
                on_retry: move |_| {
                    loading.set(true);
                    retries += 1;
                },
            }
        };
    }

    let album_list = albums();
    if album_list.is_empty() {
        return rsx! { NothingIncluded { title: "No albums yet" } };
    }

    rsx! {
        div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 gap-4",
            for album in album_list {
                {
                    let album_clone = album.clone();
                    let cover_src = album.cover_image_id.as_ref()
                        .map(|id| api::authenticated_media_url(&format!("/files/{}/thumb", id)));
                    let count = match album.image_count {
                        1 => "1 image".to_string(),
                        n => format!("{n} images"),
                    };
                    rsx! {
                        div {
                            key: "{album.folder_id}",
                            class: "card bg-base-100 shadow-sm border border-base-300 cursor-pointer hover:shadow-md hover:ring-2 hover:ring-primary transition-all",
                            onclick: move |_| on_select.call(album_clone.clone()),
                            div { class: "card-body p-0 gap-0",
                                if let Some(src) = cover_src {
                                    img {
                                        class: "w-full h-32 object-cover rounded-t-xl",
                                        src: "{src}",
                                    }
                                } else {
                                    div { class: "flex items-center justify-center h-32 bg-base-200 rounded-t-xl",
                                        IconImage { class: "w-10 h-10 text-base-content/30".to_string() }
                                    }
                                }
                                div { class: "p-3 text-center",
                                    div { class: "text-sm font-medium truncate", "{album.name}" }
                                    div { class: "text-xs text-base-content/50", "{count}" }
                                    div { class: "text-xs text-base-content/40 truncate", "{album.path}" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

// ── AlbumView ────────────────────────────────────────────────────────────────

#[component]
fn AlbumView(album: AlbumResponse, on_back: EventHandler<()>) -> Element {
    rsx! {
        div {
            div { class: "flex items-center gap-3 mb-4",
                button {
                    class: "btn btn-ghost btn-sm",
                    onclick: move |_| on_back.call(()),
                    "← Back"
                }
                h2 { class: "text-xl font-bold truncate", "{album.name}" }
                span { class: "text-sm text-base-content/50 truncate", "{album.path}" }
            }
            for id in [album.folder_id] {
                ImageFeed { key: "{id}", folder_id: id, by_date: false }
            }
        }
    }
}

// ── Gallery views enum ───────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq)]
enum GalleryView {
    Timeline,
    Albums,
}

// ── Gallery (main component) ─────────────────────────────────────────────────

#[component]
pub fn Gallery() -> Element {
    let mut view = use_signal(|| GalleryView::Timeline);
    let mut active_album: Signal<Option<AlbumResponse>> = use_signal(|| None);

    rsx! {
        div { class: "p-4 space-y-4",
            div { class: "flex items-center justify-between",
                h1 { class: "text-2xl font-bold", "Gallery" }
                div { class: "tabs tabs-boxed",
                    a {
                        class: if view() == GalleryView::Timeline && active_album().is_none() { "tab tab-active" } else { "tab" },
                        onclick: move |_| { view.set(GalleryView::Timeline); active_album.set(None); },
                        "Timeline"
                    }
                    a {
                        class: if view() == GalleryView::Albums || active_album().is_some() { "tab tab-active" } else { "tab" },
                        onclick: move |_| { view.set(GalleryView::Albums); active_album.set(None); },
                        "Albums"
                    }
                }
            }

            if let Some(album) = active_album() {
                AlbumView { album, on_back: move |_| active_album.set(None) }
            } else {
                match view() {
                    GalleryView::Timeline => rsx! { ImageFeed { folder_id: None, by_date: true } },
                    GalleryView::Albums => rsx! { AlbumsGrid { on_select: move |a| active_album.set(Some(a)) } },
                }
            }
        }
    }
}

// ── GalleryAlbum (route component) ───────────────────────────────────────────

#[component]
pub fn GalleryAlbum(id: String) -> Element {
    // The answer together with the album it is for
    let mut answer: Signal<Option<(String, Result<Option<AlbumResponse>, String>)>> =
        use_signal(|| None);
    let mut retries = use_signal(|| 0u32);
    let nav = use_navigator();

    let mut wanted = use_signal(|| id.clone());
    if *wanted.peek() != id {
        wanted.set(id.clone());
    }
    use_effect(move || {
        let _ = retries();
        let target = wanted();
        spawn(async move {
            let found = use_files::list_gallery_albums()
                .await
                .map(|albums| albums.into_iter().find(|a| a.folder_id == target));
            if *wanted.peek() == target {
                answer.set(Some((target, found)));
            }
        });
    });

    let album = match answer() {
        Some((for_id, result)) if for_id == id => result,
        _ => return rsx! { Loading {} },
    };
    let album = match album {
        Ok(album) => album,
        Err(err) => {
            return rsx! {
                LoadError {
                    title: "Error loading album",
                    message: err,
                    on_retry: move |_| {
                        answer.set(None);
                        retries += 1;
                    },
                }
            };
        }
    };

    if let Some(a) = album {
        rsx! {
            div { class: "p-4",
                AlbumView {
                    album: a,
                    on_back: move |_| { let _ = nav.push(Route::Gallery {}); },
                }
            }
        }
    } else {
        rsx! {
            div { class: "p-4",
                div { class: "alert alert-error", "Album not found" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_reload_keeps_the_last_position_and_metadata_of_each_image() {
        let template: FileResponse = serde_json::from_value(serde_json::json!({
            "id": "", "name": "", "mime_type": "image/png", "size_bytes": 1,
            "created_at": "", "updated_at": "", "processing_tasks": []
        }))
        .unwrap();
        let mut loaded = ReloadImages::default();
        for page in 0..50 {
            let files = (0..200)
                .map(|i| FileResponse {
                    id: (page * 199 + i).to_string(),
                    name: format!("page-{page}"),
                    ..template.clone()
                })
                .collect();
            loaded.extend(files);
        }
        let files = loaded.finish();
        assert_eq!(files.len(), 9951);
        for (i, file) in files.iter().enumerate() {
            assert_eq!(file.id, i.to_string());
            assert_eq!(file.name, format!("page-{}", (i / 199).min(49)));
        }
    }
}
