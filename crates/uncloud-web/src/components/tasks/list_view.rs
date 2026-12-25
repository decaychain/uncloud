use dioxus::prelude::*;
use std::collections::HashSet;
use uncloud_common::{
    CreateTaskRequest, CreateTaskSectionRequest, ServerEvent, TaskLabelResponse, TaskPriority,
    TaskResponse, TaskSectionResponse, TaskStatus, UpdateTaskRequest, UpdateTaskSectionRequest,
    UpdateTaskStatusRequest,
};

use crate::hooks::use_drag_cleanup::use_drag_cleanup;
use crate::hooks::use_events::use_events;
use crate::hooks::use_tasks;

use super::label_color_for;
use super::task_detail::TaskDetail;
use super::{
    add_new_task, count_tasks, task_matches_label_filter, with_task_at, ErrorBanner, LabelFilterBar,
};
use crate::components::confirm_dialog::ConfirmDialog;

// ── Helpers ──

/// Hit-test for an in-flight task drag in the list view. Walks the DOM at
/// `(x, y)` looking for the nearest `data-task-id` (a sibling row the
/// pointer is over) and the enclosing `data-section-id`. Returns
/// `(section_id, drop_index)` where `drop_index` is the insertion index
/// within the section's top-level tasks **excluding the dragged task** —
/// the user can drop above, between, or after siblings. Returns `None`
/// when the pointer is over the dragged row itself or outside any section
/// (callers keep the previous target).
fn task_row_drop_at(
    x: f64,
    y: f64,
    dragged_task_id: &str,
    tasks: &[TaskResponse],
) -> Option<(String, usize)> {
    let doc = web_sys::window()?.document()?;
    let mut current = doc.element_from_point(x as f32, y as f32);
    let mut hovered_row: Option<(String, f64)> = None;
    let mut sec_id: Option<String> = None;
    while let Some(el) = current {
        if hovered_row.is_none() {
            if let Some(tid) = el.get_attribute("data-task-id") {
                if tid != dragged_task_id {
                    let rect = el.get_bounding_client_rect();
                    let midpoint = rect.top() + rect.height() / 2.0;
                    hovered_row = Some((tid, midpoint));
                }
            }
        }
        if let Some(sid) = el.get_attribute("data-section-id") {
            sec_id = Some(sid);
            break;
        }
        current = el.parent_element();
    }
    let section = sec_id?;
    let section_tasks: Vec<&TaskResponse> = tasks
        .iter()
        .filter(|t| {
            t.parent_task_id.is_none() && section_key(t) == section && t.id != dragged_task_id
        })
        .collect();
    if let Some((tid, midpoint)) = hovered_row {
        if let Some(pos) = section_tasks.iter().position(|t| t.id == tid) {
            return Some((section, if y < midpoint { pos } else { pos + 1 }));
        }
    }
    // Y-fallback: pointer fell through the dragged row's ghost or hovered
    // a gap. Pick the first sibling whose midpoint is below the pointer.
    for (i, task) in section_tasks.iter().enumerate() {
        let selector = format!("[data-task-id=\"{}\"]", task.id);
        if let Ok(Some(el)) = doc.query_selector(&selector) {
            let rect = el.get_bounding_client_rect();
            if y < rect.top() + rect.height() / 2.0 {
                return Some((section, i));
            }
        }
    }
    Some((section, section_tasks.len()))
}

/// Hit-test for an in-flight section drag. Returns the insertion index
/// inside `sections` excluding the dragged section. Uses two stages:
/// (1) walk the DOM at `(x, y)` for a `data-section-id`, ignoring the
/// dragged section itself in case Dioxus hasn't re-rendered the unmount
/// yet; (2) if no precise hit, fall back to a Y-coordinate scan through
/// the other sections' bounding boxes — the user can drop in the gaps
/// between sections (or below all of them) and still get a valid index.
fn section_drop_at(
    x: f64,
    y: f64,
    dragged_section_id: &str,
    sections: &[TaskSectionResponse],
) -> Option<usize> {
    let doc = web_sys::window()?.document()?;
    let others: Vec<&TaskSectionResponse> = sections
        .iter()
        .filter(|s| s.id != dragged_section_id)
        .collect();
    if others.is_empty() {
        return None;
    }

    // (1) Precise hit on a non-dragged section.
    let mut current = doc.element_from_point(x as f32, y as f32);
    while let Some(el) = current {
        if let Some(sid) = el.get_attribute("data-section-id") {
            if sid != dragged_section_id {
                let rect = el.get_bounding_client_rect();
                let midpoint = rect.top() + rect.height() / 2.0;
                if let Some(pos) = others.iter().position(|s| s.id == sid) {
                    return Some(if y < midpoint { pos } else { pos + 1 });
                }
            }
        }
        current = el.parent_element();
    }

    // (2) Fallback: pointer is in a gap (or over the stale dragged-section
    // DOM). Walk the visible sections and pick the first one whose midpoint
    // is below the pointer; if none, drop at the end.
    for (i, sec) in others.iter().enumerate() {
        let selector = format!("[data-section-id=\"{}\"]", sec.id);
        if let Ok(Some(el)) = doc.query_selector(&selector) {
            let rect = el.get_bounding_client_rect();
            let midpoint = rect.top() + rect.height() / 2.0;
            if y < midpoint {
                return Some(i);
            }
        }
    }
    Some(others.len())
}

fn priority_dot_class(priority: &TaskPriority) -> &'static str {
    match priority {
        TaskPriority::High => "w-2 h-2 rounded-full bg-error shrink-0",
        TaskPriority::Medium => "w-2 h-2 rounded-full bg-warning shrink-0",
        TaskPriority::Low => "w-2 h-2 rounded-full bg-info shrink-0",
    }
}

fn status_badge_class(status: &TaskStatus) -> &'static str {
    match status {
        TaskStatus::Todo => "badge badge-ghost badge-sm cursor-pointer select-none",
        TaskStatus::InProgress => "badge badge-info badge-sm cursor-pointer select-none",
        TaskStatus::Blocked => "badge badge-warning badge-sm cursor-pointer select-none",
        TaskStatus::Done => "badge badge-success badge-sm cursor-pointer select-none",
        TaskStatus::Cancelled => "badge badge-error badge-sm cursor-pointer select-none",
    }
}

fn status_label(status: &TaskStatus) -> &'static str {
    match status {
        TaskStatus::Todo => "Backlog",
        TaskStatus::InProgress => "In Progress",
        TaskStatus::Blocked => "Blocked",
        TaskStatus::Done => "Done",
        TaskStatus::Cancelled => "Cancelled",
    }
}

const STATUS_CYCLE: &[TaskStatus] = &[
    TaskStatus::Todo,
    TaskStatus::InProgress,
    TaskStatus::Blocked,
    TaskStatus::Done,
    TaskStatus::Cancelled,
];

/// Passing through "Done" would complete a repeating task.
fn next_status(current: &TaskStatus, repeats: bool) -> TaskStatus {
    if repeats && *current == TaskStatus::Blocked {
        return TaskStatus::Cancelled;
    }
    let idx = STATUS_CYCLE.iter().position(|s| s == current).unwrap_or(0);
    STATUS_CYCLE[(idx + 1) % STATUS_CYCLE.len()].clone()
}

/// Format a due-date ISO string for display. Returns (label, css_class).
fn due_date_display(due: &str) -> (String, &'static str) {
    let date_part = &due[..due.len().min(10)];

    let now = js_sys::Date::new_0();
    let today = format!(
        "{:04}-{:02}-{:02}",
        now.get_full_year(),
        now.get_month() + 1,
        now.get_date(),
    );

    // Compute tomorrow
    let tomorrow_ms = now.get_time() + 86_400_000.0;
    let tom = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(tomorrow_ms));
    let tomorrow = format!(
        "{:04}-{:02}-{:02}",
        tom.get_full_year(),
        tom.get_month() + 1,
        tom.get_date(),
    );

    if date_part < today.as_str() {
        (date_part.to_string(), "text-xs text-error font-medium")
    } else if date_part == today.as_str() {
        ("Today".to_string(), "text-xs text-warning font-medium")
    } else if date_part == tomorrow.as_str() {
        ("Tomorrow".to_string(), "text-xs text-info font-medium")
    } else {
        let label = format_short_date(date_part);
        (label, "text-xs text-base-content/60")
    }
}

fn format_short_date(iso: &str) -> String {
    let parts: Vec<&str> = iso.split('-').collect();
    if parts.len() < 3 {
        return iso.to_string();
    }
    let month = match parts[1] {
        "01" => "Jan",
        "02" => "Feb",
        "03" => "Mar",
        "04" => "Apr",
        "05" => "May",
        "06" => "Jun",
        "07" => "Jul",
        "08" => "Aug",
        "09" => "Sep",
        "10" => "Oct",
        "11" => "Nov",
        "12" => "Dec",
        _ => parts[1],
    };
    let day = parts[2].trim_start_matches('0');
    format!("{} {}", month, day)
}

// ── Sentinel for the "Unsectioned" group ──

const UNSECTIONED_ID: &str = "__unsectioned__";

fn section_key(task: &TaskResponse) -> &str {
    task.section_id.as_deref().unwrap_or(UNSECTIONED_ID)
}

// ── Main component ──

#[component]
pub fn ListView(
    project_id: String,
    available_labels: Signal<Vec<TaskLabelResponse>>,
    can_edit: bool,
) -> Element {
    let mut sections: Signal<Vec<TaskSectionResponse>> = use_signal(Vec::new);
    let mut tasks: Signal<Vec<TaskResponse>> = use_signal(Vec::new);
    let mut loading = use_signal(|| true);
    let mut error: Signal<Option<String>> = use_signal(|| None);

    // Collapsed section tracking
    let mut collapsed: Signal<HashSet<String>> = use_signal(HashSet::new);

    // Expanded subtask parents
    let expanded_parents: Signal<HashSet<String>> = use_signal(HashSet::new);

    let (draft, section_draft, mut action_error) = super::use_project_state(&project_id, || {
        (
            super::QuickAdd::<Option<String>>::default(),
            super::QuickAdd::<bool>::default(),
            Signal::new(None),
        )
    });
    let mut adding_section = section_draft.target;
    let mut new_section_name = section_draft.text;
    let mut creating_section = section_draft.pending;
    let mut adding_to_section = draft.target;
    let mut add_title = draft.text;
    let mut creating_task = draft.pending;

    // Done tasks and the section waiting for the user to confirm their removal.
    let mut clear_target: Signal<Option<Vec<String>>> = use_signal(|| None);
    let mut delete_section_target: Signal<Option<(String, String)>> = use_signal(|| None);

    // Task detail slide-over
    let mut detail_task_id: Signal<Option<String>> = use_signal(|| None);
    let mut detail_refresh: Signal<u32> = use_signal(|| 0);

    // Drag state
    let mut drag_task_id: Signal<Option<String>> = use_signal(|| None);
    let mut drop_section_id: Signal<Option<String>> = use_signal(|| None);
    // Insertion index within `drop_section_id`'s top-level task list,
    // excluding the dragged row.
    let mut drop_index: Signal<Option<usize>> = use_signal(|| None);
    // Section drag state — disjoint from task drag; only one is active
    // at a time.
    let mut drag_section_id: Signal<Option<String>> = use_signal(|| None);
    let mut drop_section_target: Signal<Option<usize>> = use_signal(|| None);

    // Task IDs whose due-date label should briefly highlight after the
    // server confirms a status update — the visible signal that
    // "completing" a recurring task did something useful (it advanced the
    // due date). Entries are removed ~1s after insertion.
    let flashing_dates: Signal<HashSet<String>> = use_signal(HashSet::new);

    // Document-level safety net for drags ending outside a section's hit
    // box. Window listeners fire after local handlers have bubbled, so a
    // drop committed by the section's onpointerup still wins; this only
    // clears state if it's still dirty afterwards.
    use_drag_cleanup(move || {
        if drag_task_id.peek().is_some() {
            drag_task_id.set(None);
            drop_section_id.set(None);
            drop_index.set(None);
        }
        if drag_section_id.peek().is_some() {
            drag_section_id.set(None);
            drop_section_target.set(None);
        }
    });

    // Label filter (OR semantics — empty = no filter)
    let label_filter: Signal<HashSet<String>> = use_signal(HashSet::new);

    // Section management
    let mut renaming_section_id: Signal<Option<String>> = use_signal(|| None);
    let mut rename_section_draft = use_signal(String::new);

    // Sync prop into a Signal so the fetch effect re-runs when the user
    // navigates to a different project via the sidebar.
    let mut pid_sig = use_signal(|| project_id.clone());
    if *pid_sig.peek() != project_id {
        pid_sig.set(project_id.clone());
    }

    // Live updates: refetch on TaskChanged for the current project. Bumps
    // detail_refresh too when the open task is the one that changed.
    use_events(move |evt| {
        if let ServerEvent::TaskChanged {
            project_id: ev_pid,
            task_id,
        } = evt
        {
            if ev_pid == *pid_sig.peek() {
                let pid = ev_pid.clone();
                spawn(async move {
                    if let Ok(secs) = use_tasks::list_sections(&pid).await {
                        if pid != *pid_sig.peek() {
                            return;
                        }
                        sections.set(secs);
                    }
                    if let Ok(t) = use_tasks::list_all_tasks(&pid).await {
                        if pid == *pid_sig.peek() {
                            tasks.set(t);
                        }
                    }
                });
                if let Some(tid) = task_id {
                    if detail_task_id.peek().as_ref() == Some(&tid) {
                        let next = detail_refresh.peek().wrapping_add(1);
                        detail_refresh.set(next);
                    }
                }
            }
        }
    });

    // Initial fetch (re-runs when pid_sig changes)
    use_effect(move || {
        let pid = pid_sig.read().clone();
        spawn(async move {
            loading.set(true);
            error.set(None);

            let (sec_res, tasks_res) = futures::join!(
                use_tasks::list_sections(&pid),
                use_tasks::list_all_tasks(&pid),
            );
            if pid != *pid_sig.peek() {
                return;
            }

            match sec_res {
                Ok(s) => sections.set(s),
                Err(e) => error.set(Some(e)),
            }
            match tasks_res {
                Ok(t) => tasks.set(t),
                Err(e) => {
                    if error.peek().is_none() {
                        error.set(Some(e));
                    }
                }
            }

            loading.set(false);
        });
    });

    if *loading.read() {
        return rsx! {
            div { class: "flex items-center justify-center h-64",
                span { class: "loading loading-spinner loading-lg" }
            }
        };
    }

    if let Some(err) = error.read().as_ref() {
        return rsx! {
            div { class: "alert alert-error",
                span { "{err}" }
            }
        };
    }

    let section_list = sections.read().clone();
    let dragged_section = drag_section_id.read().clone();
    let is_section_drag_active = dragged_section.is_some();
    let any_drag_active = drag_task_id.read().is_some() || is_section_drag_active;
    // `select-none` while dragging keeps the browser from grabbing text
    // out of section names / row content as the pointer sweeps across them.
    let list_container_class = if any_drag_active {
        "space-y-3 select-none cursor-grabbing"
    } else {
        "space-y-3"
    };
    // Render the dragged section in place (faded via section_class) so the
    // list doesn't collapse mid-drag. Translate `drop_section_target`
    // (excludes dragged) into render-slot indices for the indicator.
    let visible_sections: Vec<TaskSectionResponse> = section_list.clone();
    let dragged_section_render_idx: Option<usize> = dragged_section
        .as_ref()
        .and_then(|id| visible_sections.iter().position(|s| &s.id == id));
    let drop_section_target_raw: Option<usize> = *drop_section_target.read();
    let drop_section_target_render: Option<usize> =
        drop_section_target_raw.map(|d| match dragged_section_render_idx {
            Some(d_idx) if d > d_idx => d + 1,
            _ => d,
        });
    let all_tasks = tasks.read().clone();

    // Only top-level tasks (no parent)
    let top_level: Vec<&TaskResponse> = all_tasks
        .iter()
        .filter(|t| t.parent_task_id.is_none())
        .collect();

    // Also shown as a place to drop a task or to add the first one.
    let has_unsectioned = section_list.is_empty()
        || drag_task_id.read().is_some()
        || top_level.iter().any(|t| t.section_id.is_none());

    // Mirrors the "Clear" of the board's Done column: what the label filter
    // hides stays, and so do the subtasks of open tasks.
    let done_task_ids: Vec<String> = {
        let filter = label_filter.read();
        top_level
            .iter()
            .filter(|t| t.status == TaskStatus::Done)
            .filter(|t| task_matches_label_filter(&t.labels, &filter))
            .map(|t| t.id.clone())
            .collect()
    };
    let done_count = done_task_ids.len();

    rsx! {
            ErrorBanner { error: action_error }

            // Label filter strip
            LabelFilterBar {
                available_labels: available_labels.read().clone(),
                selected: label_filter,
            }

            if can_edit && done_count > 0 {
                div { class: "flex items-center justify-end mb-1",
                    button {
                        class: "btn btn-ghost btn-xs text-error/60 hover:text-error",
                        title: "Delete the done tasks",
                        onclick: move |_| clear_target.set(Some(done_task_ids.clone())),
                        "Clear completed ({done_count})"
                    }
                }
            }

            div {
                class: "{list_container_class}",
                // Container-level hit-test + commit. Per-section listeners
                // are gone — `task_row_drop_at` walks the DOM and identifies
                // the section + insertion index in a single pass.
                onpointermove: move |e: Event<PointerData>| {
                    let p = e.client_coordinates();
                    let active_section_drag = drag_section_id.peek().clone();
                    if let Some(sid) = active_section_drag {
                        let snap = sections.peek().clone();
                        if let Some(idx) = section_drop_at(p.x, p.y, &sid, &snap) {
                            let current = *drop_section_target.peek();
                            if current != Some(idx) {
                                drop_section_target.set(Some(idx));
                            }
                        }
                        return;
                    }
                    let Some(tid) = drag_task_id.peek().clone() else { return };
                    let filter = label_filter.peek().clone();
                    let snap: Vec<TaskResponse> = tasks
                        .peek()
                        .iter()
                        .filter(|t| task_matches_label_filter(&t.labels, &filter))
                        .cloned()
                        .collect();
                    if let Some((section, idx)) = task_row_drop_at(p.x, p.y, &tid, &snap) {
                        let current_section = drop_section_id.peek().clone();
                        if current_section.as_deref() != Some(section.as_str()) {
                            drop_section_id.set(Some(section));
                        }
                        let current_idx = *drop_index.peek();
                        if current_idx != Some(idx) {
                            drop_index.set(Some(idx));
                        }
                    }
                },
                onpointerup: move |_| {
                    // Section reorder takes precedence: if the user was dragging
                    // a section, commit that and skip the task-drag branch.
                    let active_section_drag = drag_section_id.peek().clone();
                    if let Some(sid) = active_section_drag {
                        let target_idx = *drop_section_target.peek();
                        drag_section_id.set(None);
                        drop_section_target.set(None);
                        let Some(idx) = target_idx else { return };
                        let mut all = sections.peek().clone();
                        let Some(from_idx) = all.iter().position(|s| s.id == sid)
                        else { return };
                        let dragged = all.remove(from_idx);
                        let safe_idx = idx.min(all.len());
                        all.insert(safe_idx, dragged);
                        let new_ids: Vec<String> =
                            all.iter().map(|s| s.id.clone()).collect();
                        sections.set(all);
                        let pid = pid_sig.peek().clone();
                        spawn(async move {
                            let refs: Vec<&str> =
                                new_ids.iter().map(|s| s.as_str()).collect();
                            if let Err(e) = use_tasks::reorder_sections(&pid, &refs).await {
                                action_error.set(Some(e));
                                if let Ok(s) =
                                    use_tasks::list_sections(&pid).await
                                {
                                    sections.set(s);
                                }
                            }
                        });
                        return;
                    }

                    let task_id = drag_task_id.peek().clone();
                    let target = drop_section_id.peek().clone();
                    let target_idx = *drop_index.peek();
                    drag_task_id.set(None);
                    drop_section_id.set(None);
                    drop_index.set(None);

                    let Some(tid) = task_id else { return };
                    let Some(new_sec) = target else { return };
                    let pid = pid_sig.peek().clone();

                    let filter = label_filter.peek().clone();
                    let section = (new_sec != UNSECTIONED_ID).then(|| new_sec.clone());
                    let mut section_changed = false;
                    let reordered = {
                        let current = tasks.peek();
                        let (Some(index), Some(task)) = (target_idx, current.iter().find(|t| t.id == tid))
                        else {
                            return;
                        };
                        section_changed |= task.section_id != section;
                        let mut moved = task.clone();
                        moved.section_id = section.clone();
                        with_task_at(&current, moved, index, |t| {
                            t.parent_task_id.is_none()
                                && section_key(t) == new_sec
                                && task_matches_label_filter(&t.labels, &filter)
                        })
                    };
                    let ids: Vec<String> = reordered.iter().map(|t| t.id.clone()).collect();
                    if !section_changed && tasks.peek().iter().map(|t| &t.id).eq(ids.iter()) {
                        return;
                    }
                    tasks.set(reordered);
                    spawn(async move {
                        let mut result = Ok(());
                        if section_changed {
                            let req = UpdateTaskRequest {
                                section_id: Some(section.unwrap_or_default()),
                                ..Default::default()
                            };
                            result = use_tasks::update_task(&tid, &req).await.map(|_| ());
                        }
                        if result.is_ok() {
                            let refs: Vec<&str> = ids.iter().map(|s| s.as_str()).collect();
                            result = use_tasks::reorder_tasks(&pid, &refs).await;
                        }
                        action_error.set(result.err());
                        if let Ok(t) = use_tasks::list_all_tasks(&pid).await {
                            tasks.set(t);
                        }
                    });
                },
                onpointerleave: move |_| {
                    drag_task_id.set(None);
                    drop_section_id.set(None);
                    drop_index.set(None);
                    drag_section_id.set(None);
                    drop_section_target.set(None);
                },
                onpointercancel: move |_| {
                    drag_task_id.set(None);
                    drop_section_id.set(None);
                    drop_index.set(None);
                    drag_section_id.set(None);
                    drop_section_target.set(None);
                },
                // Sections
                for (section_idx, section) in visible_sections.iter().enumerate() {
                    {
                        let sec_id = section.id.clone();
                        let sec_id_toggle = section.id.clone();
                        let sec_id_drag = section.id.clone();
                        let sec_name = section.name.clone();
                        let is_dragging_section =
                            dragged_section_render_idx == Some(section_idx);
                        // Suppress the indicator at the dragged section's own slot
                        // — that position is the no-op drop.
                        let show_section_indicator = is_section_drag_active
                            && !is_dragging_section
                            && drop_section_target_render == Some(section_idx);
                        let is_collapsed = collapsed.read().contains(&sec_id);

                        let section_tasks: Vec<TaskResponse> = {
                            let filter = label_filter.read();
                            top_level
                                .iter()
                                .filter(|t| t.section_id.as_ref() == Some(&sec_id))
                                .filter(|t| task_matches_label_filter(&t.labels, &filter))
                                .cloned()
                                .cloned()
                                .collect()
                        };
                        let count = section_tasks.len();

                        // Keep the dragged row rendered (faded via `is_dragging` in
                        // render_task_row) so the section doesn't collapse mid-drag
                        // and pull the pointer outside the container's hit area.
                        // Translate `drop_index` (excludes the dragged) into
                        // render-slot indices for the indicator.
                        let dragged_id_for_section: Option<String> = drag_task_id.read().clone();
                        let dragged_render_idx_section: Option<usize> = dragged_id_for_section
                            .as_ref()
                            .and_then(|id| section_tasks.iter().position(|t| &t.id == id));
                        let drop_idx_raw_section: Option<usize> = *drop_index.read();
                        let drop_idx_render_section: Option<usize> = drop_idx_raw_section.map(|d| {
                            match dragged_render_idx_section {
                                Some(d_idx) if d > d_idx => d + 1,
                                _ => d,
                            }
                        });

                        let is_drop_target = drop_section_id.read().as_ref() == Some(&sec_id);
                        let has_drag = drag_task_id.read().is_some();

                        let section_class = if is_dragging_section {
                            // Dragged section is faded + pointer-events-none so the
                            // hit-test sees through to siblings behind it.
                            "bg-base-200 rounded-box opacity-30 pointer-events-none"
                        } else if is_drop_target && has_drag {
                            "bg-base-200 rounded-box ring-2 ring-primary"
                        } else {
                            "bg-base-200 rounded-box"
                        };

                        rsx! {
                            div {
                                key: "{sec_id}",
                                if show_section_indicator {
                                    div { class: "h-1 bg-primary rounded-full my-1" }
                                }
                                div {
                                    class: "{section_class}",
                                    "data-section-id": "{sec_id}",

                                    // Section header
                                    div {
                                        class: "group flex items-center gap-2 px-4 py-2.5 cursor-pointer select-none",
                                        onclick: move |_| {
                                            let mut c = collapsed.write();
                                            if c.contains(&sec_id_toggle) {
                                                c.remove(&sec_id_toggle);
                                            } else {
                                                c.insert(sec_id_toggle.clone());
                                            }
                                        },

                                        // Drag handle for section reorder.
                                        if can_edit {
                                        span {
                                            class: "cursor-grab active:cursor-grabbing opacity-30 hover:opacity-70 shrink-0",
                                            style: "touch-action: none;",
                                            title: "Drag to reorder section",
                                            onpointerdown: move |e: Event<PointerData>| {
                                                e.stop_propagation();
                                                e.prevent_default();
                                                drag_section_id.set(Some(sec_id_drag.clone()));
                                            },
                                            onclick: move |e: Event<MouseData>| {
                                                e.stop_propagation();
                                            },
                                            "⠿"
                                        }
                                        }

                                        // Collapse arrow
                                        svg {
                                            class: if is_collapsed {
                                                "w-4 h-4 shrink-0 transition-transform -rotate-90"
                                        } else {
                                            "w-4 h-4 shrink-0 transition-transform"
                                        },
                                        xmlns: "http://www.w3.org/2000/svg",
                                        width: "24",
                                        height: "24",
                                        view_box: "0 0 24 24",
                                        fill: "none",
                                        stroke: "currentColor",
                                        stroke_width: "2",
                                        stroke_linecap: "round",
                                        stroke_linejoin: "round",
                                        path { d: "m6 9 6 6 6-6" }
                                    }
                                    {
                                    let sec_name_del = sec_name.clone();
                                        let sec_id_rename = sec_id.clone();
                                        let sec_id_rename2 = sec_id.clone();
                                        let sec_id_del = sec_id.clone();
                                        let is_renaming = renaming_section_id.read().as_ref() == Some(&sec_id);

                                        if is_renaming {
                                            rsx! {
                                                input {
                                                    class: "input input-bordered input-xs flex-1",
                                                    r#type: "text",
                                                    autofocus: true,
                                                    value: "{rename_section_draft}",
                                                    onclick: move |e| { e.stop_propagation(); },
                                                    oninput: move |e| rename_section_draft.set(e.value()),
                                                    onkeydown: move |e: KeyboardEvent| {
                                                        if e.key() == Key::Enter {
                                                            let name = rename_section_draft.peek().trim().to_string();
                                                            let sid = sec_id_rename.clone();
                                                            if !name.is_empty() {
                                                                spawn(async move {
                                                                    let req = UpdateTaskSectionRequest { name: Some(name), position: None, collapsed: None };
                                                                    match use_tasks::update_section(&sid, &req).await {
                                                                        Ok(updated) => {
                                                                            let mut sw = sections.write();
                                                                            if let Some(s) = sw.iter_mut().find(|s| s.id == updated.id) {
                                                                                *s = updated;
                                                                            }
                                                                        }
                                                                        Err(e) => action_error.set(Some(e)),
                                                                    }
                                                                    renaming_section_id.set(None);
                                                                });
                                                            } else {
                                                                renaming_section_id.set(None);
                                                            }
                                                        } else if e.key() == Key::Escape {
                                                            renaming_section_id.set(None);
                                                        }
                                                    },
                                                }
                                            }
                                        } else {
                                            rsx! {
                                                span {
                                                    class: "font-semibold text-sm flex-1 min-w-0 truncate",
                                                    "{sec_name}"
                                                }
                                                if can_edit {
                                                    button {
                                                        class: "btn btn-ghost btn-xs btn-circle lg:opacity-0 lg:group-hover:opacity-100 focus:opacity-100",
                                                        title: "Rename section",
                                                        onclick: move |e| {
                                                            e.stop_propagation();
                                                            rename_section_draft.set(sec_name.clone());
                                                            renaming_section_id.set(Some(sec_id_rename2.clone()));
                                                        },
                                                        svg {
                                                            class: "w-3.5 h-3.5",
                                                            xmlns: "http://www.w3.org/2000/svg",
                                                            view_box: "0 0 24 24",
                                                            fill: "none",
                                                            stroke: "currentColor",
                                                            stroke_width: "2",
                                                            stroke_linecap: "round",
                                                            stroke_linejoin: "round",
                                                            path { d: "M12 20h9" }
                                                            path { d: "M16.5 3.5a2.12 2.12 0 0 1 3 3L7 19l-4 1 1-4Z" }
                                                        }
                                                        }
                                                    button {
                                                        class: "btn btn-ghost btn-xs btn-circle lg:opacity-0 lg:group-hover:opacity-100 focus:opacity-100",
                                                        title: "Delete section",
                                                        onclick: move |e| {
                                                            e.stop_propagation();
                                                            delete_section_target.set(Some((sec_id_del.clone(), sec_name_del.clone())));
                                                        },
                                                        "×"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    span { class: "badge badge-sm badge-ghost", "{count}" }
                                }

                                // Tasks (hidden when collapsed)
                                if !is_collapsed {
                                    {
                                        let sec_id_add = sec_id.clone();
                                        let sec_id_submit = sec_id.clone();
                                        let is_adding = adding_to_section.read().as_ref() == Some(&sec_id);

                                        rsx! {
                                            div { class: "px-2 pb-2",
                                                for (i, task) in section_tasks.iter().enumerate() {
                                                    {
                                                        let avail_labels = available_labels.read().clone();
                                                        let is_dragging_row =
                                                            dragged_render_idx_section == Some(i);
                                                        let show_indicator = is_drop_target
                                                            && !is_dragging_row
                                                            && drop_idx_render_section == Some(i);
                                                        rsx! {
                                                            div {
                                                                key: "{task.id}",
                                                                if show_indicator {
                                                                    div { class: "h-1 bg-primary rounded-full mx-2 my-1" }
                                                                }
                                                                {render_task_row(
                                                                    task,
                                                                    &all_tasks,
                                                                    &avail_labels,
                                                                    0,
                                                                    tasks,
                                                                    detail_task_id,
                                                                    drag_task_id,
                                                                    expanded_parents,
                                                                    flashing_dates,
    action_error,
    can_edit,
                                                                )}
                                                            }
                                                        }
                                                    }
                                                }

                                                // Trailing indicator (drop at end of section).
                                                if is_drop_target
                                                    && drop_idx_render_section
                                                        == Some(section_tasks.len())
                                                {
                                                    div { class: "h-1 bg-primary rounded-full mx-2 my-1" }
                                                }

                                                if section_tasks.is_empty() && !is_adding && !has_drag {
                                                    div { class: "text-base-content/40 text-center text-sm py-4",
                                                        "No tasks in this section"
                                                    }
                                                }

                                                // Add task input
                                                if is_adding {
                                                    div { class: "flex items-center gap-2 px-3 py-1.5 mt-1",
                                                        div { class: "w-5" }
                                                        input {
                                                            class: "input input-bordered input-sm flex-1",
                                                            r#type: "text",
                                                            placeholder: "Task title...",
                                                            autofocus: true,
                                                            readonly: creating_task(),
                                                            value: "{add_title}",
                                                            oninput: move |e| add_title.set(e.value()),
                                                            onkeydown: move |e: KeyboardEvent| {
                                                                if *creating_task.peek() { return; }
                                                                if e.key() == Key::Enter && !e.is_auto_repeating() {
                                                                    let title = add_title.peek().trim().to_string();
                                                                    if title.is_empty() {
                                                                        adding_to_section.set(None);
                                                                        return;
                                                                    }
                                                                    let pid = pid_sig.peek().clone();
                                                                    let sid = sec_id_submit.clone();
                                                                    creating_task.set(true);
                                                                    spawn(async move {
                                                                        let req = CreateTaskRequest {
                                                                            title,
                                                                            section_id: Some(sid),
                                                                            status: None,
                                                                            parent_task_id: None,
                                                                            description: None,
                                                                            priority: None,
                                                                            assignee_id: None,
                                                                            labels: None,
                                                                            due_date: None,
                                                                            recurrence_rule: None,
                                                                            position: None,
                                                                        };
                                                                        let result = use_tasks::create_task(&pid, &req).await;
                                                                        creating_task.set(false);
                                                                        match result {
                                                                            Ok(task) => {
                                                                                if pid == *pid_sig.peek() {
                                                                                    add_new_task(&mut tasks.write(), task);
                                                                                }
                                                                                action_error.set(None);
                                                                                adding_to_section.set(None);
                                                                                add_title.set(String::new());
                                                                            }
                                                                            Err(e) => action_error.set(Some(e)),
                                                                        }
                                                                    });
                                                                } else if e.key() == Key::Escape {
                                                                    adding_to_section.set(None);
                                                                    add_title.set(String::new());
                                                                }
                                                            },
                                                        }
                                                    }
                                                } else if can_edit {
                                                    button {
                                                        class: "btn btn-ghost btn-xs mt-1 ml-2 text-base-content/50",
                                                        disabled: creating_task(),
                                                        onclick: move |_| {
                                                            if *creating_task.peek() { return; }
                                                            adding_to_section.set(Some(sec_id_add.clone()));
                                                            add_title.set(String::new());
                                                        },
                                                        "+ Add task"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                }

                // Trailing section indicator — without this, dropping the last
                // dragged section back at the end shows no cue (and dropping
                // any section past the last sibling has no visual feedback).
                if is_section_drag_active
                    && drop_section_target_render == Some(visible_sections.len())
                {
                    div { class: "h-1 bg-primary rounded-full my-1" }
                }

                // Unsectioned group
                if has_unsectioned {
                    {
                        let is_collapsed_unsec = collapsed.read().contains(UNSECTIONED_ID);
                        let unsectioned_tasks: Vec<TaskResponse> = {
                            let filter = label_filter.read();
                            top_level
                                .iter()
                                .filter(|t| t.section_id.is_none())
                                .filter(|t| task_matches_label_filter(&t.labels, &filter))
                                .cloned()
                                .cloned()
                                .collect()
                        };
                        let unsec_count = unsectioned_tasks.len();
                        let is_unsec_target = drag_task_id.read().is_some()
                            && drop_section_id.read().as_deref() == Some(UNSECTIONED_ID);
                        let dragged_unsec_idx = drag_task_id
                            .read()
                            .as_ref()
                            .and_then(|id| unsectioned_tasks.iter().position(|t| &t.id == id));
                        let drop_unsec_idx = drop_index
                            .read()
                            .filter(|_| is_unsec_target)
                            .map(|d| match dragged_unsec_idx {
                                Some(dragged) if d > dragged => d + 1,
                                _ => d,
                            });
                        let is_adding_unsec = adding_to_section.read().as_ref().map(|s| s.as_str()) == Some(UNSECTIONED_ID);

                        rsx! {
                            div {
                                class: if is_unsec_target { "bg-base-200 rounded-box ring-2 ring-primary" } else { "bg-base-200 rounded-box" },
                                "data-section-id": UNSECTIONED_ID,
                                // Header
                                div {
                                    class: "flex items-center gap-2 px-4 py-2.5 cursor-pointer select-none",
                                    onclick: move |_| {
                                        let mut c = collapsed.write();
                                        let key = UNSECTIONED_ID.to_string();
                                        if c.contains(&key) {
                                            c.remove(&key);
                                        } else {
                                            c.insert(key);
                                        }
                                    },
                                    svg {
                                        class: if is_collapsed_unsec {
                                            "w-4 h-4 shrink-0 transition-transform -rotate-90"
                                        } else {
                                            "w-4 h-4 shrink-0 transition-transform"
                                        },
                                        xmlns: "http://www.w3.org/2000/svg",
                                        width: "24",
                                        height: "24",
                                        view_box: "0 0 24 24",
                                        fill: "none",
                                        stroke: "currentColor",
                                        stroke_width: "2",
                                        stroke_linecap: "round",
                                        stroke_linejoin: "round",
                                        path { d: "m6 9 6 6 6-6" }
                                    }
                                    span { class: "font-semibold text-sm flex-1 text-base-content/60 italic", "Unsectioned" }
                                    span { class: "badge badge-sm badge-ghost", "{unsec_count}" }
                                }

                                if !is_collapsed_unsec {
                                    div { class: "px-2 pb-2",
                                        if drop_unsec_idx == Some(unsec_count) && unsec_count == 0 {
                                            div { class: "h-1 bg-primary rounded-full mx-2 my-1" }
                                        }
                                        for (i, task) in unsectioned_tasks.iter().enumerate() {
                                            {
                                                let avail_labels = available_labels.read().clone();
                                                let before = drop_unsec_idx == Some(i) && dragged_unsec_idx != Some(i);
                                                let behind = i + 1 == unsec_count && drop_unsec_idx == Some(unsec_count);
                                                let row = render_task_row(
                                                    task,
                                                    &all_tasks,
                                                    &avail_labels,
                                                    0,
                                                    tasks,
                                                    detail_task_id,
                                                    drag_task_id,
                                                    expanded_parents,
                                                            flashing_dates,
                                                                action_error,
                                                                can_edit,
                                                            );
                                                            rsx! {
                                                                div {
                                                                    key: "{task.id}",
                                                                    if before {
                                                                        div { class: "h-1 bg-primary rounded-full mx-2 my-1" }
                                                                    }
                                                                    {row}
                                                                    if behind {
                                                                        div { class: "h-1 bg-primary rounded-full mx-2 my-1" }
                                                                    }
                                                                }
                                                            }
                                            }
                                        }

                                        if unsectioned_tasks.is_empty() && !is_adding_unsec && drag_task_id.read().is_none() {
                                            div { class: "text-base-content/40 text-center text-sm py-4",
                                                "No unsectioned tasks"
                                            }
                                        }

                                        if is_adding_unsec {
                                            div { class: "flex items-center gap-2 px-3 py-1.5 mt-1",
                                                div { class: "w-5" }
                                                input {
                                                    class: "input input-bordered input-sm flex-1",
                                                    r#type: "text",
                                                    placeholder: "Task title...",
                                                    autofocus: true,
                                                    readonly: creating_task(),
                                                    value: "{add_title}",
                                                    oninput: move |e| add_title.set(e.value()),
                                                    onkeydown: move |e: KeyboardEvent| {
                                                        if *creating_task.peek() { return; }
                                                        if e.key() == Key::Enter && !e.is_auto_repeating() {
                                                            let title = add_title.peek().trim().to_string();
                                                            if title.is_empty() {
                                                                adding_to_section.set(None);
                                                                return;
                                                            }
                                                            let pid = pid_sig.peek().clone();
                                                            creating_task.set(true);
                                                            spawn(async move {
                                                                let req = CreateTaskRequest {
                                                                    title,
                                                                    section_id: None,
                                                                    status: None,
                                                                    parent_task_id: None,
                                                                    description: None,
                                                                    priority: None,
                                                                    assignee_id: None,
                                                                    labels: None,
                                                                    due_date: None,
                                                                    recurrence_rule: None,
                                                                    position: None,
                                                                };
                                                                let result = use_tasks::create_task(&pid, &req).await;
                                                                creating_task.set(false);
                                                                match result {
                                                                    Ok(task) => {
                                                                        if pid == *pid_sig.peek() {
                                                                            add_new_task(&mut tasks.write(), task);
                                                                        }
                                                                        action_error.set(None);
                                                                        adding_to_section.set(None);
                                                                        add_title.set(String::new());
                                                                    }
                                                                    Err(e) => action_error.set(Some(e)),
                                                                }
                                                            });
                                                        } else if e.key() == Key::Escape {
                                                            adding_to_section.set(None);
                                                            add_title.set(String::new());
                                                        }
                                                    },
                                                }
                                            }
                                        } else if can_edit {
                                            button {
                                                class: "btn btn-ghost btn-xs mt-1 ml-2 text-base-content/50",
                                                disabled: creating_task(),
                                                onclick: move |_| {
                                                    if *creating_task.peek() { return; }
                                                    adding_to_section.set(Some(UNSECTIONED_ID.to_string()));
                                                    add_title.set(String::new());
                                                },
                                                "+ Add task"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Add section button/input
            if *adding_section.read() {
                div { class: "flex items-center gap-2 px-4 py-2",
                    input {
                        class: "input input-bordered input-sm",
                        r#type: "text",
                        autofocus: true,
                        placeholder: "Section name...",
                        readonly: creating_section(),
                        value: "{new_section_name}",
                        oninput: move |e| new_section_name.set(e.value()),
                        onkeydown: move |e: KeyboardEvent| {
                            if *creating_section.peek() { return; }
                            if e.key() == Key::Enter && !e.is_auto_repeating() {
                                let name = new_section_name.peek().trim().to_string();
                                if !name.is_empty() {
                                    let pid = pid_sig.peek().clone();
                                    creating_section.set(true);
                                    spawn(async move {
                                        let req = CreateTaskSectionRequest {
                                            name,
                                            position: None,
                                        };
                                        let result = use_tasks::create_section(&pid, &req).await;
                                        creating_section.set(false);
                                        match result {
                                            Ok(section) => {
                                                let known = sections.peek().iter().any(|s| s.id == section.id);
                                                if pid == *pid_sig.peek() && !known {
                                                    sections.write().push(section);
                                                }
                                                action_error.set(None);
                                                adding_section.set(false);
                                                new_section_name.set(String::new());
                                            }
                                            Err(e) => action_error.set(Some(e)),
                                        }
                                    });
                                } else {
                                    adding_section.set(false);
                                }
                            } else if e.key() == Key::Escape {
                                adding_section.set(false);
                                new_section_name.set(String::new());
                            }
                        },
                    }
                }
            } else if can_edit {
                button {
                    class: "btn btn-ghost btn-sm text-base-content/50",
                    onclick: move |_| {
                        adding_section.set(true);
                        new_section_name.set(String::new());
                    },
                    "+ New section"
                }
            }

            if let Some(ids) = clear_target() {
                ConfirmDialog {
                    title: "Delete done tasks?",
                    text: format!("{} with all subtasks and comments will be deleted. This cannot be undone.", count_tasks(ids.len())),
                    confirm: "Delete",
                    on_confirm: move |_| {
                        let ids = ids.clone();
                        let pid = pid_sig.peek().clone();
                        spawn(async move {
                            action_error.set(use_tasks::delete_done_tasks(&ids).await.err());
                            if let Ok(t) = use_tasks::list_all_tasks(&pid).await {
                                tasks.set(t);
                            }
                        });
                    },
                    on_close: move |_| clear_target.set(None),
                }
            }

            if let Some((id, name)) = delete_section_target() {
                ConfirmDialog {
                    title: "Delete section?",
                    text: format!("The section \"{name}\" will be deleted. Its tasks stay in the project."),
                    confirm: "Delete",
                    on_confirm: move |_| {
                        let id = id.clone();
                        spawn(async move {
                            if let Err(e) = use_tasks::delete_section(&id).await {
                                action_error.set(Some(e));
                                return;
                            }
                            sections.write().retain(|s| s.id != id);
                            for task in tasks.write().iter_mut() {
                                if task.section_id.as_deref() == Some(id.as_str()) {
                                    task.section_id = None;
                                }
                            }
                        });
                    },
                    on_close: move |_| delete_section_target.set(None),
                }
            }

            // Task detail slide-over
            if let Some(tid) = detail_task_id.read().clone() {
                TaskDetail {
                    task_id: tid,
                    refresh_key: *detail_refresh.read(),
                    available_labels,
                    on_close: move |_| { detail_task_id.set(None); },
                    on_updated: move |_| {
                        let pid = pid_sig.peek().clone();
                        spawn(async move {
                            if let Ok(t) = use_tasks::list_all_tasks(&pid).await {
                                tasks.set(t);
                            }
                        });
                    },
                    on_deleted: move |id: String| {
                        tasks.write().retain(|t| t.id != id);
                        detail_task_id.set(None);
                    },
                }
            }
        }
}

// ── Task row renderer (recursive for subtasks) ──

fn render_task_row(
    task: &TaskResponse,
    all_tasks: &[TaskResponse],
    available_labels: &[TaskLabelResponse],
    depth: usize,
    mut tasks: Signal<Vec<TaskResponse>>,
    mut detail_task_id: Signal<Option<String>>,
    mut drag_task_id: Signal<Option<String>>,
    mut expanded_parents: Signal<HashSet<String>>,
    mut flashing_dates: Signal<HashSet<String>>,
    mut action_error: Signal<Option<String>>,
    can_edit: bool,
) -> Element {
    let task_id = task.id.clone();
    let task_id_click = task.id.clone();
    let task_id_drag = task.id.clone();
    let task_id_expand = task.id.clone();

    let is_done = task.status == TaskStatus::Done || task.status == TaskStatus::Cancelled;
    let has_subtasks = task.subtask_count > 0;
    let is_expanded = expanded_parents.read().contains(&task_id);

    let indent_class = match depth {
        0 => "pl-3",
        1 => "pl-11",
        _ => "pl-19",
    };

    let is_dragging = drag_task_id.read().as_ref() == Some(&task_id);
    let row_class = if is_dragging {
        // pointer-events-none lets `elementFromPoint` see past the dragged row
        // — without this, the hit-test keeps landing on the dragged ghost.
        format!(
            "{} flex items-center gap-2 pr-3 py-1.5 rounded-lg opacity-30 group select-none pointer-events-none",
            indent_class
        )
    } else {
        format!(
            "{} flex items-center gap-2 pr-3 py-1.5 hover:bg-base-300 rounded-lg group",
            indent_class
        )
    };

    // Collect subtasks for this parent
    let subtask_list: Vec<TaskResponse> = if has_subtasks && is_expanded {
        all_tasks
            .iter()
            .filter(|t| t.parent_task_id.as_ref() == Some(&task_id))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };

    let repeats = task.recurrence_rule.is_some();
    let set_status = {
        let id = task.id.clone();
        let project_id = task.project_id.clone();
        move |status: TaskStatus| {
            let id = id.clone();
            let project_id = project_id.clone();
            spawn(async move {
                let req = UpdateTaskStatusRequest::new(status);
                if let Err(e) = use_tasks::update_task_status(&id, &req).await {
                    action_error.set(Some(e));
                    return;
                }
                action_error.set(None);
                // One change can touch several tasks: a repeating one moves its
                // date and reopens its subtasks, a subtask counts for its parent.
                if let Ok(all) = use_tasks::list_all_tasks(&project_id).await {
                    tasks.set(all);
                }
                // The new date is all there is to see when a repeating task is
                // completed.
                flashing_dates.write().insert(id.clone());
                gloo_timers::future::TimeoutFuture::new(1200).await;
                flashing_dates.write().remove(&id);
            });
        }
    };
    let set_status_check = set_status.clone();
    let set_status_chip = set_status;
    let status = task.status.clone();
    let status_click = task.status.clone();
    let priority = task.priority.clone();
    let title = task.title.clone();
    let labels = task.labels.clone();
    let due_date = task.due_date.clone();
    let assignee_username = task.assignee_username.clone();
    let subtask_count = task.subtask_count;
    let subtask_done_count = task.subtask_done_count;

    // `data-task-id` only on the top-level wrapper — subtasks aren't
    // draggable so the hit-test should snap to the parent row's bbox even
    // when the pointer is over an expanded subtask.
    let data_task_id = if depth == 0 {
        Some(task_id.clone())
    } else {
        None
    };

    rsx! {
            div {
                key: "{task_id}",
                "data-task-id": data_task_id,

                // Main row
                div {
                    class: "{row_class}",

                    // Drag handle (only for top-level tasks)
                    if depth == 0 && can_edit {
                    span {
                    class: "cursor-grab active:cursor-grabbing opacity-30 hover:opacity-70 shrink-0",
                            style: "touch-action: none;",
                            onpointerdown: move |e| {
                                e.stop_propagation();
                                e.prevent_default();
                                drag_task_id.set(Some(task_id_drag.clone()));
                            },
                            "⠿"
                        }
                    }

                    // Subtask expand/collapse toggle (or spacer)
                    if has_subtasks {
                        button {
                            class: "btn btn-ghost btn-xs btn-circle w-5 h-5 min-h-0 p-0",
                            onclick: move |e| {
                                e.stop_propagation();
                                let mut ep = expanded_parents.write();
                                if ep.contains(&task_id_expand) {
                                    ep.remove(&task_id_expand);
                                } else {
                                    ep.insert(task_id_expand.clone());
                                }
                            },
                            svg {
                                class: if is_expanded {
                                    "w-3 h-3 transition-transform"
                                } else {
                                    "w-3 h-3 transition-transform -rotate-90"
                                },
                                xmlns: "http://www.w3.org/2000/svg",
                                width: "24",
                                height: "24",
                                view_box: "0 0 24 24",
                                fill: "none",
                                stroke: "currentColor",
                                stroke_width: "2",
                                stroke_linecap: "round",
                                stroke_linejoin: "round",
                                path { d: "m6 9 6 6 6-6" }
                            }
                        }
                    } else {
                        div { class: "w-5 shrink-0" }
                    }

                    // Checkbox. Driven entirely from the `checked` prop — we
                    // `prevent_default()` in onclick so the browser doesn't
                    // optimistically toggle the visual state. Otherwise a
                    // recurring completion (which flips the task back to Todo
                    // server-side) would leave the checkbox stuck checked
                    // because the post-update prop value (`is_done = false`)
                    // matches the pre-update value, so Dioxus has no DOM diff
                    // to apply and the browser-toggled state lingers.
                    input {
                        class: "checkbox checkbox-sm",
                        r#type: "checkbox",
                        checked: is_done,
                        onclick: move |e| {
                            e.stop_propagation();
                            e.prevent_default();
                            let new_status = if is_done { TaskStatus::Todo } else { TaskStatus::Done };
                            set_status_check(new_status);
                            },
                            disabled: !can_edit,
                    }

                    // Priority dot
                    span { class: priority_dot_class(&priority) }

                    // Title (click to open detail)
                    div { class: "flex-1 min-w-0 flex flex-col",
                    span {
                        class: if is_done {
                            "text-sm line-clamp-2 sm:line-clamp-1 break-words cursor-pointer hover:text-primary line-through text-base-content/50"
                        } else {
                            "text-sm line-clamp-2 sm:line-clamp-1 break-words cursor-pointer hover:text-primary"
                        },
                        onclick: move |_| {
                            detail_task_id.set(Some(task_id_click.clone()));
                                },
                                "{title}"
                            }
                            // Phones have no room for it beside the title.
                            if let Some(due) = &due_date {
                                {
                                    let (label, class) = due_date_display(due);
                                    rsx! {
                                        span { class: "{class} whitespace-nowrap sm:hidden", "{label}" }
                                    }
                                }
                            }
                            }

                    // Subtask progress (compact)
                    if subtask_count > 0 {
                        span { class: "text-xs text-base-content/50 shrink-0",
                            "{subtask_done_count}/{subtask_count}"
                        }
                    }

                    // Labels (show first two as tiny coloured chips, "+N" overflow chip beyond)
                    for label in labels.iter().take(2) {
                        {
                            let color = label_color_for(available_labels, label).to_string();
                            rsx! {
                                span {
                                    key: "{label}",
                                    class: "px-1.5 py-0.5 rounded text-[10px] font-medium text-white hidden sm:inline-flex shrink-0",
                                    style: "background: {color};",
                                    "{label}"
                                }
                            }
                        }
                    }
                    if labels.len() > 2 {
                        span {
                            class: "text-[10px] text-base-content/50 hidden sm:inline-flex shrink-0",
                            title: "{labels.iter().skip(2).cloned().collect::<Vec<_>>().join(\", \")}",
                            "+{labels.len() - 2}"
                        }
                    }

                    // Due date. Briefly highlights when this task's status was
                    // just toggled — without it a recurring completion looks
                    // like a no-op (status unchanged, only `due_date` moved).
                    if let Some(ref due) = due_date {
                        {
                            let (label, class) = due_date_display(due);
                            let is_flashing = flashing_dates.read().contains(&task_id);
                            let span_class = if is_flashing {
                                format!("{class} shrink-0 hidden sm:inline bg-success/30 rounded px-1 transition-colors duration-700")
                            } else {
                                format!("{class} shrink-0 hidden sm:inline transition-colors duration-700")
                            };
                            rsx! {
                                span { class: "{span_class}", "{label}" }
                            }
                        }
                    }

                    // Status chip (click to cycle)
                    span {
                        class: if status == TaskStatus::Todo {
                            format!("{} hidden sm:inline-flex", status_badge_class(&status))
                        } else {
                            status_badge_class(&status).to_string()
                        },
                        onclick: move |e| {
                            e.stop_propagation();
                            if can_edit {
                                set_status_chip(next_status(&status_click, repeats));
                            }
                        },
                        "{status_label(&status)}"
                    }

                    // Assignee avatar
                    if let Some(ref username) = assignee_username {
                        div {
                            class: "avatar placeholder shrink-0",
                            div { class: "bg-neutral text-neutral-content w-5 h-5 rounded-full",
                                span { class: "text-[10px]",
                                    {username.chars().next().unwrap_or('?').to_uppercase().to_string()}
                                }
                            }
                        }
                    }
                }

                // Subtask rows (indented)
                if is_expanded {
                    for sub in subtask_list.iter() {
                        {
                            render_task_row(
                                sub,
                                all_tasks,
                                available_labels,
                                depth + 1,
                                tasks,
                                detail_task_id,
                                drag_task_id,
                                expanded_parents,
                                                            flashing_dates,
    action_error,
    can_edit,
                            )
                        }
                    }
                }
            }
        }
}
