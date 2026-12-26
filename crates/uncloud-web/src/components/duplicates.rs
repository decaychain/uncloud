use std::collections::{HashMap, HashSet};

use dioxus::prelude::*;
use uncloud_common::{
    DeleteDuplicate, DuplicateFolder, DuplicateReport, MirrorCluster, StrayFile, StraySet,
    SubsetPair,
};

use crate::components::confirm_dialog::ConfirmDialog;
use crate::components::icons::{IconCopy, IconRefreshCw, IconTrash};
use crate::hooks::use_duplicates;

/// What a card reports back to the page after a successful resolve, so the
/// page can mutate the report locally without a full refetch (which would
/// blink and reset scroll position). `Refetch` is the fallback when the
/// card can't optimistically reconcile (e.g. partial-failure delete).
#[derive(Debug, Clone)]
enum Resolution {
    MirrorRemoved(String),
    SubsetRemoved(String),
    StrayFilesRemoved(String, Vec<String>),
    /// Read the report again, after these problems.
    Refetch(String),
}

#[component]
pub fn DuplicatesPage() -> Element {
    let mut report: Signal<Option<DuplicateReport>> = use_signal(|| None);
    let mut loading = use_signal(|| true);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut refresh = use_signal(|| 0u32);
    // Outlives the cards, which a new report replaces.
    let mut problem: Signal<Option<String>> = use_signal(|| None);

    use_effect(move || {
        let _ = refresh();
        spawn(async move {
            loading.set(true);
            error.set(None);
            match use_duplicates::get_duplicate_report().await {
                Ok(r) => report.set(Some(r)),
                Err(e) => error.set(Some(e)),
            }
            loading.set(false);
        });
    });

    let do_rescan = move |_| {
        problem.set(None);
        refresh.set(refresh() + 1);
    };

    let on_resolution = move |action: Resolution| {
        if let Resolution::Refetch(message) = action {
            problem.set(Some(message));
            refresh.set(refresh() + 1);
            return;
        }
        let mut r = match report() {
            Some(r) => r,
            None => return,
        };
        match action {
            Resolution::MirrorRemoved(id) => r.mirror_clusters.retain(|c| c.id != id),
            Resolution::SubsetRemoved(id) => r.subsets.retain(|s| s.id != id),
            Resolution::StrayFilesRemoved(sid, ids) => {
                if let Some(s) = r.stray_sets.iter_mut().find(|s| s.id == sid) {
                    s.files.retain(|f| !ids.contains(&f.id));
                }
                // A hash group with fewer than 2 remaining files is no longer a
                // duplicate set — drop it entirely.
                r.stray_sets.retain(|s| s.files.len() >= 2);
            }
            Resolution::Refetch(_) => unreachable!(),
        }
        recompute_totals(&mut r);
        report.set(Some(r));
    };

    rsx! {
        div { class: "p-4 max-w-5xl mx-auto",
            div { class: "flex items-center justify-between mb-4 gap-2",
                h2 { class: "text-2xl font-bold flex items-center gap-2",
                    IconCopy { class: "w-6 h-6".to_string() }
                    "Duplicates"
                }
                button {
                    class: "btn btn-ghost btn-sm",
                    onclick: do_rescan,
                    disabled: loading(),
                    IconRefreshCw { class: "w-4 h-4".to_string() }
                    "Rescan"
                }
            }

            if let Some(err) = error() {
                div { class: "alert alert-error mb-4", "{err}" }
            }
            if let Some(message) = problem() {
                div { class: "alert alert-warning mb-4", "{message}" }
            }

            if loading() {
                div { class: "flex justify-center py-12",
                    span { class: "loading loading-spinner loading-lg" }
                }
            } else if let Some(r) = report() {
                ReportSummary { report: r.clone() }

                if r.mirror_clusters.is_empty() && r.subsets.is_empty() && r.stray_sets.is_empty() {
                    div { class: "card bg-base-100 shadow",
                        div { class: "card-body items-center text-center py-12",
                            IconCopy { class: "w-12 h-12 mb-4 text-base-content/30".to_string() }
                            p { class: "text-base-content/70", "No duplicates found." }
                        }
                    }
                }

                if !r.mirror_clusters.is_empty() {
                    h3 { class: "text-lg font-semibold mt-6 mb-3", "Folders with the same duplicates" }
                    div { class: "flex flex-col gap-3",
                        for cluster in r.mirror_clusters.iter() {
                            MirrorCard {
                                key: "{cluster.id}",
                                cluster: cluster.clone(),
                                on_resolved: on_resolution,
                            }
                        }
                    }
                }

                if !r.subsets.is_empty() {
                    h3 { class: "text-lg font-semibold mt-6 mb-3", "Subsets" }
                    div { class: "flex flex-col gap-3",
                        for pair in r.subsets.iter() {
                            SubsetCard {
                                key: "{pair.id}",
                                pair: pair.clone(),
                                on_resolved: on_resolution,
                            }
                        }
                    }
                }

                if !r.stray_sets.is_empty() {
                    h3 { class: "text-lg font-semibold mt-6 mb-3", "Stray duplicates" }
                    div { class: "flex flex-col gap-3",
                        for set in r.stray_sets.iter() {
                            StrayCard {
                                key: "{set.id}",
                                set: set.clone(),
                                on_resolved: on_resolution,
                            }
                        }
                    }
                }
            }
        }
    }
}

fn recompute_totals(r: &mut DuplicateReport) {
    let mirror_files: u32 = r.mirror_clusters.iter().map(|c| c.file_count).sum();
    let subset_files: u32 = r.subsets.iter().map(|s| s.file_count).sum();
    let stray_files: u32 = r.stray_sets.iter().map(|s| s.files.len() as u32).sum();
    let mirror_bytes: i64 = r.mirror_clusters.iter().map(|c| c.total_bytes).sum();
    let subset_bytes: i64 = r.subsets.iter().map(|s| s.total_bytes).sum();
    let stray_bytes: i64 = r
        .stray_sets
        .iter()
        .map(|s| s.size_bytes * (s.files.len() as i64 - 1).max(0))
        .sum();
    r.total_duplicate_files = mirror_files + subset_files + stray_files;
    r.total_wasted_bytes = mirror_bytes + subset_bytes + stray_bytes;
}

#[component]
fn ReportSummary(report: DuplicateReport) -> Element {
    let mirror_count = report.mirror_clusters.len();
    let subset_count = report.subsets.len();
    let stray_count = report.stray_sets.len();
    let summary = if report.total_duplicate_files == 0 {
        "Nothing to clean up — no duplicates detected.".to_string()
    } else {
        format!(
            "Found {} duplicate file(s) across {} mirror folder(s), {} subset(s), and {} stray set(s) — {} recoverable.",
            report.total_duplicate_files,
            mirror_count,
            subset_count,
            stray_count,
            format_bytes(report.total_wasted_bytes)
        )
    };
    rsx! {
        div { class: "alert alert-info mb-4", "{summary}" }
    }
}

#[component]
fn MirrorCard(cluster: MirrorCluster, on_resolved: EventHandler<Resolution>) -> Element {
    let mut keep_id = use_signal(|| cluster.suggested_keep_folder_id.clone());
    let mut deleting = use_signal(|| false);
    let mut error: Signal<Option<String>> = use_signal(|| None);

    let folders = cluster.folders.clone();
    let cluster_id = cluster.id.clone();
    let bytes_label = format_bytes(cluster.total_bytes);
    let cluster_total_files: u32 = cluster.folders.iter().map(|f| f.file_count).sum();

    let mut confirming = use_signal(|| false);

    let kept = folders.iter().find(|f| f.id == keep_id()).cloned();
    let extra: Vec<DuplicateFolder> = folders
        .iter()
        .filter(|f| f.id != keep_id())
        .cloned()
        .collect();
    let confirm_text = format!(
        "{} to the trash. The copies in {} stay, and so does everything that exists only once.",
        files_move(extra.iter().map(|f| f.file_ids.len()).sum()),
        kept.as_ref()
            .map_or("the folder you keep", |f| f.path.as_str()),
    );

    let do_delete = move |_| {
        let Some(kept) = kept.clone() else { return };
        let extra = extra.clone();
        let cluster_id = cluster_id.clone();
        spawn(async move {
            deleting.set(true);
            error.set(None);
            match delete_copies(&kept, extra).await {
                Ok(()) => on_resolved.call(Resolution::MirrorRemoved(cluster_id)),
                Err(DeleteError::NothingDone(e)) => error.set(Some(e)),
                Err(DeleteError::Partly(e)) => on_resolved.call(Resolution::Refetch(e)),
            }
            deleting.set(false);
        });
    };

    rsx! {
        div { class: "card bg-base-100 shadow",
            div { class: "card-body py-4",
                div { class: "flex justify-between items-start flex-wrap gap-2",
                    div {
                        h4 { class: "font-semibold",
                            "{cluster_total_files} files duplicated across {folders.len()} folders"
                        }
                        p { class: "text-sm text-base-content/70", "{bytes_label} recoverable" }
                    }
                }

                ul { class: "list-disc pl-6 mt-2 text-sm",
                    for f in folders.iter() {
                        li { key: "{f.id}",
                            span { class: "font-mono", "{f.path}" }
                            span { class: "text-base-content/60", " ({f.file_count} duplicated)" }
                        }
                    }
                }

                div { class: "flex flex-wrap items-center gap-2 mt-3",
                    span { class: "text-sm", "Keep:" }
                    select {
                        class: "select select-bordered select-sm flex-1 min-w-0",
                        disabled: deleting(),
                        onchange: move |evt| keep_id.set(evt.value()),
                        for f in folders.iter() {
                            option {
                                key: "{f.id}",
                                value: "{f.id}",
                                selected: f.id == keep_id(),
                                "{f.path}"
                            }
                        }
                    }
                    button {
                        class: "btn btn-error btn-sm",
                        disabled: deleting(),
                        onclick: move |_| confirming.set(true),
                        IconTrash { class: "w-4 h-4".to_string() }
                        if deleting() { "Deleting…" } else { "Delete the other copies" }
                    }
                }

                if let Some(err) = error() {
                    div { class: "alert alert-error mt-2 text-sm", "{err}" }
                }
            }
        }
        if confirming() {
            ConfirmDialog {
                title: "Delete the other copies?",
                text: confirm_text,
                confirm: "Delete",
                on_confirm: do_delete,
                on_close: move |_| confirming.set(false),
            }
        }
    }
}

#[component]
fn SubsetCard(pair: SubsetPair, on_resolved: EventHandler<Resolution>) -> Element {
    let mut deleting = use_signal(|| false);
    let mut error: Signal<Option<String>> = use_signal(|| None);

    let bytes_label = format_bytes(pair.total_bytes);
    let pair_id = pair.id.clone();
    let subset_path = pair.subset.path.clone();
    let superset_path = pair.superset.path.clone();
    let file_count = pair.file_count;

    let mut confirming = use_signal(|| false);
    let confirm_text = format!(
        "{} from {} to the trash. The copies in {} stay, and so does everything that exists only once.",
        files_move(file_count as usize), pair.subset.path, pair.superset.path,
    );

    let do_delete = move |_| {
        let pair = pair.clone();
        let pair_id = pair_id.clone();
        spawn(async move {
            deleting.set(true);
            error.set(None);
            match delete_copies(&pair.superset, vec![pair.subset]).await {
                Ok(()) => on_resolved.call(Resolution::SubsetRemoved(pair_id)),
                Err(DeleteError::NothingDone(e)) => error.set(Some(e)),
                Err(DeleteError::Partly(e)) => on_resolved.call(Resolution::Refetch(e)),
            }
            deleting.set(false);
        });
    };

    rsx! {
        div { class: "card bg-base-100 shadow",
            div { class: "card-body py-4",
                div { class: "flex justify-between items-start flex-wrap gap-2",
                    div {
                        h4 { class: "font-semibold",
                            "Duplicates in "
                            span { class: "font-mono", "{subset_path}" }
                            " are all in "
                            span { class: "font-mono", "{superset_path}" }
                        }
                        p { class: "text-sm text-base-content/70",
                            if file_count == 1 { "1 file" } else { "{file_count} files" }
                            " · {bytes_label} recoverable"
                        }
                    }
                    button {
                        class: "btn btn-error btn-sm",
                        disabled: deleting(),
                        onclick: move |_| confirming.set(true),
                        IconTrash { class: "w-4 h-4".to_string() }
                        if deleting() { "Deleting…" } else { "Delete these copies" }
                    }
                }
                if let Some(err) = error() {
                    div { class: "alert alert-error mt-2 text-sm", "{err}" }
                }
            }
        }
        if confirming() {
            ConfirmDialog {
                title: "Delete these copies?",
                text: confirm_text,
                confirm: "Delete",
                on_confirm: do_delete,
                on_close: move |_| confirming.set(false),
            }
        }
    }
}

#[component]
fn StrayCard(set: StraySet, on_resolved: EventHandler<Resolution>) -> Element {
    // Default to nothing selected — user actively picks what to remove.
    let mut selected: Signal<HashSet<String>> = use_signal(HashSet::new);
    let mut deleting = use_signal(|| false);

    let bytes_label = format_bytes(set.size_bytes);
    let total_files = set.files.len();
    let files = set.files.clone();
    let set_id = set.id.clone();
    let checksum = set.checksum.clone();
    let selected_count = selected().len();
    let mut confirming = use_signal(|| false);
    let confirm_text = if selected_count == total_files {
        "Every copy of this file moves to the trash. None stays.".to_string()
    } else {
        format!("{selected_count} of {total_files} copies move to the trash.")
    };

    let do_delete = move |_| {
        let set_id = set_id.clone();
        let checksum = checksum.clone();
        let ids: Vec<String> = selected().into_iter().collect();
        let keep_id = set
            .files
            .iter()
            .find(|f| !selected.peek().contains(&f.id))
            .map(|f| f.id.clone());
        spawn(async move {
            deleting.set(true);
            let attempted = ids.clone();
            let checks = ids
                .into_iter()
                .map(|id| {
                    (
                        id,
                        DeleteDuplicate {
                            checksum: checksum.clone(),
                            keep_id: keep_id.clone(),
                            folder_id: None,
                            keep_folder_id: None,
                        },
                    )
                })
                .collect();
            let (_ok, errs) = use_duplicates::delete_files(checks).await;
            let resolution = if errs.is_empty() {
                // Clear local selection so the now-deleted IDs don't linger.
                selected.set(HashSet::new());
                Resolution::StrayFilesRemoved(set_id, attempted)
            } else {
                Resolution::Refetch(some_failed(&errs))
            };
            deleting.set(false);
            on_resolved.call(resolution);
        });
    };

    let select_all_but_oldest = {
        let files = files.clone();
        move |_| {
            selected.set(all_but_oldest(&files));
        }
    };

    let clear_selection = move |_| {
        selected.set(HashSet::new());
    };

    rsx! {
        div { class: "card bg-base-100 shadow",
            div { class: "card-body py-4",
                div { class: "flex justify-between items-start flex-wrap gap-2",
                    div {
                        h4 { class: "font-semibold", "{total_files} copies · {bytes_label} each" }
                        p { class: "text-xs text-base-content/50 font-mono break-all",
                            "{set.checksum}"
                        }
                    }
                    button {
                        class: "btn btn-error btn-sm",
                        disabled: deleting() || selected_count == 0,
                        onclick: move |_| confirming.set(true),
                        IconTrash { class: "w-4 h-4".to_string() }
                        if deleting() {
                            "Deleting…"
                        } else {
                            "Delete checked ({selected_count})"
                        }
                    }
                }

                p { class: "text-sm text-base-content/70 mt-1",
                    "Tick the copies you want moved to trash."
                }

                div { class: "flex gap-2 mt-2",
                    button {
                        class: "btn btn-ghost btn-xs",
                        disabled: deleting(),
                        onclick: select_all_but_oldest,
                        "Select all but oldest"
                    }
                    button {
                        class: "btn btn-ghost btn-xs",
                        disabled: deleting() || selected_count == 0,
                        onclick: clear_selection,
                        "Clear"
                    }
                }

                ul { class: "mt-2 text-sm",
                    for f in files.iter() {
                        {
                            let id = f.id.clone();
                            let id_change = id.clone();
                            rsx! {
                                li { key: "{f.id}", class: "flex items-center gap-2 py-1",
                                    input {
                                        r#type: "checkbox",
                                        class: "checkbox checkbox-sm",
                                        checked: selected().contains(&id),
                                        disabled: deleting(),
                                        onchange: move |_| {
                                            let mut s = selected();
                                            if s.contains(&id_change) {
                                                s.remove(&id_change);
                                            } else {
                                                s.insert(id_change.clone());
                                            }
                                            selected.set(s);
                                        },
                                    }
                                    span { class: "font-mono break-all", "{f.path}" }
                                }
                            }
                        }
                    }
                }
            }
        }
        if confirming() {
            ConfirmDialog {
                title: "Delete the checked copies?",
                text: confirm_text,
                confirm: "Delete",
                on_confirm: do_delete,
                on_close: move |_| confirming.set(false),
            }
        }
    }
}

/// The list is sorted by path, so its first copy need not be the oldest.
fn all_but_oldest(files: &[StrayFile]) -> HashSet<String> {
    let oldest = files
        .iter()
        .min_by_key(|f| chrono::DateTime::parse_from_rfc3339(&f.created_at).ok())
        .map(|f| f.id.as_str());
    files
        .iter()
        .filter(|f| Some(f.id.as_str()) != oldest)
        .map(|f| f.id.clone())
        .collect()
}

fn files_move(count: usize) -> String {
    match count {
        1 => "1 file moves".to_string(),
        n => format!("{n} files move"),
    }
}

enum DeleteError {
    NothingDone(String),
    /// Some files are in the trash, some are not.
    Partly(String),
}

fn some_failed(errors: &[String]) -> String {
    format!(
        "{} files could not be deleted: {}",
        errors.len(),
        errors.first().map_or("", String::as_str)
    )
}

/// Pair each candidate with a retained copy of the same scanned content.
async fn delete_copies(
    kept: &DuplicateFolder,
    extra: Vec<DuplicateFolder>,
) -> Result<(), DeleteError> {
    let missing =
        || DeleteError::NothingDone("Missing duplicate information. Scan again first.".into());
    let mut keepers = HashMap::new();
    for id in &kept.file_ids {
        keepers.insert(kept.checksums.get(id).ok_or_else(missing)?, id);
    }
    let mut checks = Vec::new();
    for folder in extra {
        for id in folder.file_ids {
            let checksum = folder.checksums.get(&id).ok_or_else(missing)?;
            let keep_id = keepers.get(checksum).copied().ok_or_else(missing)?;
            checks.push((
                id,
                DeleteDuplicate {
                    checksum: checksum.clone(),
                    folder_id: Some(folder.id.clone()),
                    keep_id: Some(keep_id.clone()),
                    keep_folder_id: Some(kept.id.clone()),
                },
            ));
        }
    }
    let (_, errors) = use_duplicates::delete_files(checks).await;
    if errors.is_empty() {
        Ok(())
    } else {
        Err(DeleteError::Partly(some_failed(&errors)))
    }
}

fn format_bytes(b: i64) -> String {
    let b = b.max(0) as f64;
    if b < 1024.0 {
        return format!("{} B", b as i64);
    }
    let units = ["KB", "MB", "GB", "TB"];
    let mut value = b / 1024.0;
    let mut unit = units[0];
    for u in &units[1..] {
        if value < 1024.0 {
            break;
        }
        value /= 1024.0;
        unit = u;
    }
    format!("{:.1} {}", value, unit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_oldest_copy_stays_wherever_it_is_listed() {
        let files = [
            ("backup", "2024-05-01T10:00:00+00:00"),
            ("original", "2019-05-01T10:00:00.5+00:00"),
            ("phone", "2021-05-01T10:00:00+00:00"),
        ]
        .map(|(id, created_at)| StrayFile {
            id: id.into(),
            name: "photo.jpg".into(),
            path: format!("{id} / photo.jpg"),
            created_at: created_at.into(),
        });
        let selected = all_but_oldest(&files);
        assert_eq!(selected, ["backup", "phone"].map(String::from).into());
    }
}
