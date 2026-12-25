use dioxus::prelude::*;
use std::collections::HashSet;
use uncloud_common::{
    CreateTaskRequest, ServerEvent, TaskLabelResponse, TaskProjectResponse, TaskResponse,
    TaskStatus, UpdateTaskStatusRequest,
};

use crate::hooks::use_drag_cleanup::use_drag_cleanup;
use crate::hooks::use_events::use_events;
use crate::hooks::use_tasks;

use super::board_card::BoardCard;
use super::task_detail::TaskDetail;
use super::{add_new_task, task_matches_label_filter, with_task_at, ErrorBanner, LabelFilterBar};
use crate::components::confirm_dialog::ConfirmDialog;

/// Column definition for the Kanban board.
struct Column {
    status: TaskStatus,
    label: &'static str,
}

const COLUMNS: &[Column] = &[
    Column {
        status: TaskStatus::Todo,
        label: "Backlog",
    },
    Column {
        status: TaskStatus::InProgress,
        label: "In Progress",
    },
    Column {
        status: TaskStatus::Blocked,
        label: "Blocked",
    },
    Column {
        status: TaskStatus::Done,
        label: "Done",
    },
];

fn status_to_attr(status: &TaskStatus) -> &'static str {
    match status {
        TaskStatus::Todo => "todo",
        TaskStatus::InProgress => "in_progress",
        TaskStatus::Blocked => "blocked",
        TaskStatus::Done => "done",
        TaskStatus::Cancelled => "cancelled",
    }
}

fn attr_to_status(s: &str) -> Option<TaskStatus> {
    match s {
        "todo" => Some(TaskStatus::Todo),
        "in_progress" => Some(TaskStatus::InProgress),
        "blocked" => Some(TaskStatus::Blocked),
        "done" => Some(TaskStatus::Done),
        "cancelled" => Some(TaskStatus::Cancelled),
        _ => None,
    }
}

/// Hit-test for an in-flight drag. Returns `(column, drop_index)` where
/// `drop_index` is the insertion index inside the column's tasks excluding
/// the dragged card. Two stages:
/// (1) walk the DOM at `(x, y)` for a `data-task-id` belonging to a
/// non-dragged card and the enclosing `data-column-status`;
/// (2) if no precise card hit (pointer is over the dragged card's
/// `pointer-events-none` ghost or in a gap), Y-coordinate scan through
/// the other cards in the matched column — drop above the first whose
/// midpoint is below the pointer, otherwise drop at the end.
fn card_drop_at(
    x: f64,
    y: f64,
    dragged_task_id: &str,
    tasks: &[TaskResponse],
) -> Option<(TaskStatus, usize)> {
    let doc = web_sys::window()?.document()?;
    let mut current = doc.element_from_point(x as f32, y as f32);
    let mut hovered_card: Option<(String, f64)> = None;
    let mut col_status: Option<TaskStatus> = None;
    while let Some(el) = current {
        if hovered_card.is_none() {
            if let Some(tid) = el.get_attribute("data-task-id") {
                if tid != dragged_task_id {
                    let rect = el.get_bounding_client_rect();
                    let midpoint = rect.top() + rect.height() / 2.0;
                    hovered_card = Some((tid, midpoint));
                }
            }
        }
        if let Some(attr) = el.get_attribute("data-column-status") {
            if let Some(s) = attr_to_status(&attr) {
                col_status = Some(s);
                break;
            }
        }
        current = el.parent_element();
    }
    let status = col_status?;
    let lane_tasks: Vec<&TaskResponse> = tasks
        .iter()
        .filter(|t| t.status == status && t.id != dragged_task_id)
        .collect();
    if let Some((tid, midpoint)) = hovered_card {
        if let Some(pos) = lane_tasks.iter().position(|t| t.id == tid) {
            return Some((status, if y < midpoint { pos } else { pos + 1 }));
        }
    }
    // Y-fallback: pointer is over the dragged card's ghost or in a gap.
    for (i, task) in lane_tasks.iter().enumerate() {
        let selector = format!("[data-task-id=\"{}\"]", task.id);
        if let Ok(Some(el)) = doc.query_selector(&selector) {
            let rect = el.get_bounding_client_rect();
            if y < rect.top() + rect.height() / 2.0 {
                return Some((status, i));
            }
        }
    }
    Some((status, lane_tasks.len()))
}

#[component]
pub fn BoardView(
    project_id: String,
    available_labels: Signal<Vec<TaskLabelResponse>>,
    can_edit: bool,
) -> Element {
    let mut project: Signal<Option<TaskProjectResponse>> = use_signal(|| None);
    let mut tasks: Signal<Vec<TaskResponse>> = use_signal(Vec::new);
    let mut loading = use_signal(|| true);
    let mut error: Signal<Option<String>> = use_signal(|| None);

    let (draft, mut action_error) = super::use_project_state(&project_id, || {
        (
            super::QuickAdd::<Option<TaskStatus>>::default(),
            Signal::new(None),
        )
    });
    let mut adding_to = draft.target;
    let mut add_title = draft.text;
    let mut creating = draft.pending;

    // Done tasks waiting for the user to confirm their removal.
    let mut clear_target: Signal<Option<Vec<String>>> = use_signal(|| None);

    // Task detail slide-over
    let mut detail_task_id: Signal<Option<String>> = use_signal(|| None);
    let mut detail_refresh: Signal<u32> = use_signal(|| 0);

    // Drag state
    let mut drag_task_id: Signal<Option<String>> = use_signal(|| None);
    let mut drop_column: Signal<Option<TaskStatus>> = use_signal(|| None);
    // Insertion index inside `drop_column`'s task list, excluding the dragged
    // card. Set together with `drop_column` from the container hit-test so
    // both stay coherent.
    let mut drop_index: Signal<Option<usize>> = use_signal(|| None);

    // Document-level safety net for drags ending outside any column.
    // Window listeners fire after local handlers bubble up, so a drop
    // committed by the columns' onpointerup still wins.
    use_drag_cleanup(move || {
        if drag_task_id.peek().is_some() {
            drag_task_id.set(None);
            drop_column.set(None);
            drop_index.set(None);
        }
    });

    // Label filter (OR semantics — empty = no filter)
    let label_filter: Signal<HashSet<String>> = use_signal(HashSet::new);

    // Store project_id in a signal so closures can read it without moving a String,
    // and so the fetch effect re-runs when the route prop changes.
    let mut pid_sig = use_signal(|| project_id.clone());
    if *pid_sig.peek() != project_id {
        pid_sig.set(project_id.clone());
    }

    // Live updates: refetch tasks when a TaskChanged event for the current
    // project arrives (covers both same-tab actions on shared docs and
    // changes from other devices). Bumps detail_refresh too when the open
    // task is the one that changed, so the slide-over re-fetches.
    use_events(move |evt| {
        if let ServerEvent::TaskChanged {
            project_id: ev_pid,
            task_id,
        } = evt
        {
            if ev_pid == *pid_sig.peek() {
                let pid = ev_pid.clone();
                spawn(async move {
                    if let Ok(t) = use_tasks::list_top_level_tasks(&pid).await {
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

    // Initial fetch (re-runs when pid_sig changes, i.e. user navigated to a different project)
    use_effect(move || {
        let pid = pid_sig.read().clone();
        spawn(async move {
            loading.set(true);
            error.set(None);

            let (proj_res, tasks_res) = futures::join!(
                use_tasks::get_project(&pid),
                use_tasks::list_top_level_tasks(&pid),
            );
            if pid != *pid_sig.peek() {
                return;
            }

            match proj_res {
                Ok(p) => project.set(Some(p)),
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

    let container_class = if drag_task_id.read().is_some() {
        // `select-none` while dragging keeps the browser from grabbing text
        // out of column headers / counts as the pointer sweeps across them.
        "flex gap-4 overflow-x-auto lg:overflow-x-visible pb-4 cursor-grabbing select-none"
    } else {
        "flex gap-4 overflow-x-auto lg:overflow-x-visible pb-4"
    };

    rsx! {
        ErrorBanner { error: action_error }

        // Label filter strip
        LabelFilterBar {
            available_labels: available_labels.read().clone(),
            selected: label_filter,
        }

        // Board columns
        div {
            class: "{container_class}",
            onpointerup: move |_| {
                let task_id = drag_task_id.peek().clone();
                let target = drop_column.peek().clone();
                let target_idx = *drop_index.peek();
                drag_task_id.set(None);
                drop_column.set(None);
                drop_index.set(None);

                let Some(tid) = task_id else { return };
                let Some(new_status) = target else { return };
                let pid = pid_sig.peek().clone();

                let filter = label_filter.peek().clone();
                let mut status_changed = false;
                let reordered = {
                    let current = tasks.peek();
                    let (Some(index), Some(task)) = (target_idx, current.iter().find(|t| t.id == tid))
                    else {
                        return;
                    };
                    status_changed |= task.status != new_status;
                    let mut moved = task.clone();
                    moved.status = new_status.clone();
                    with_task_at(&current, moved, index, |t| {
                        t.status == new_status && task_matches_label_filter(&t.labels, &filter)
                    })
                };
                let ids: Vec<String> = reordered.iter().map(|t| t.id.clone()).collect();
                if !status_changed && tasks.peek().iter().map(|t| &t.id).eq(ids.iter()) {
                    return;
                }
                tasks.set(reordered);
                spawn(async move {
                    let mut result = Ok(());
                    if status_changed {
                        let req = UpdateTaskStatusRequest::new(new_status);
                        result = use_tasks::update_task_status(&tid, &req).await.map(|_| ());
                    }
                    if result.is_ok() {
                        let refs: Vec<&str> = ids.iter().map(|s| s.as_str()).collect();
                        result = use_tasks::reorder_tasks(&pid, &refs).await;
                    }
                    action_error.set(result.err());
                    if let Ok(t) = use_tasks::list_top_level_tasks(&pid).await {
                        tasks.set(t);
                    }
                });
            },
            // Unified hit-test for both mouse and touch. The dragged card
            // has `pointer-events: none` so `elementFromPoint` walks past
            // it to whatever sibling the pointer is actually over.
            onpointermove: move |e: Event<PointerData>| {
                let Some(tid) = drag_task_id.peek().clone() else { return };
                let p = e.client_coordinates();
                let filter = label_filter.peek().clone();
                let snap: Vec<TaskResponse> = tasks
                    .peek()
                    .iter()
                    .filter(|t| task_matches_label_filter(&t.labels, &filter))
                    .cloned()
                    .collect();
                if let Some((status, idx)) = card_drop_at(p.x, p.y, &tid, &snap) {
                    if drop_column.peek().as_ref() != Some(&status) {
                        drop_column.set(Some(status));
                    }
                    if *drop_index.peek() != Some(idx) {
                        drop_index.set(Some(idx));
                    }
                }
            },
            onpointerleave: move |_| {
                drag_task_id.set(None);
                drop_column.set(None);
                drop_index.set(None);
            },
            onpointercancel: move |_| {
                drag_task_id.set(None);
                drop_column.set(None);
                drop_index.set(None);
            },

            for col in COLUMNS.iter() {
                {
                    let col_status = col.status.clone();
                    let col_status_add = col.status.clone();
                    let col_status_submit = col.status.clone();
                    let col_status_attr = status_to_attr(&col.status);
                    let col_label = col.label;

                    let col_tasks: Vec<TaskResponse> = {
                        let filter = label_filter.read();
                        tasks.read()
                            .iter()
                            .filter(|t| t.status == col_status)
                            .filter(|t| task_matches_label_filter(&t.labels, &filter))
                            .cloned()
                            .collect()
                    };
                    let count = col_tasks.len();

                    // Keep the dragged card in the render with `pointer-events-none`
                    // + reduced opacity so the column doesn't collapse mid-drag —
                    // that collapse pulls the pointer out of the container's hit
                    // area, killing all subsequent `onpointermove` events. Indicator
                    // positions need to translate `drop_index` (in dragged-excluded
                    // space) into render-slot indices, which means shifting past
                    // the dragged card's slot.
                    let dragged_id_opt: Option<String> = drag_task_id.read().clone();
                    let dragged_render_idx: Option<usize> = dragged_id_opt
                        .as_ref()
                        .and_then(|id| col_tasks.iter().position(|t| &t.id == id));
                    let drop_idx_raw: Option<usize> = *drop_index.read();
                    let drop_idx_render: Option<usize> = drop_idx_raw.map(|d| {
                        match dragged_render_idx {
                            Some(d_idx) if d > d_idx => d + 1,
                            _ => d,
                        }
                    });

                    let is_drop_target = drop_column.read().as_ref() == Some(&col_status);
                    let has_drag = drag_task_id.read().is_some();
                    let col_class = if is_drop_target && has_drag {
                        "flex-shrink-0 w-72 lg:flex-1 lg:min-w-0 lg:w-auto bg-base-200 rounded-box p-3 flex flex-col gap-2 max-h-[calc(100vh-12rem)] overflow-y-auto ring-2 ring-primary"
                    } else {
                        "flex-shrink-0 w-72 lg:flex-1 lg:min-w-0 lg:w-auto bg-base-200 rounded-box p-3 flex flex-col gap-2 max-h-[calc(100vh-12rem)] overflow-y-auto"
                    };

                    let is_adding = adding_to.read().as_ref() == Some(&col_status);

                    rsx! {
                        div {
                            class: "{col_class}",
                            "data-column-status": "{col_status_attr}",

                            // Column header
                            div { class: "flex items-center justify-between mb-1",
                                div { class: "flex items-center gap-2",
                                    span { class: "font-semibold text-sm", "{col_label}" }
                                    span { class: "badge badge-sm badge-ghost", "{count}" }
                                }
                                div { class: "flex items-center gap-1",
                                    // Clear completed (Done/Cancelled columns only)
                                    if can_edit && col_status == TaskStatus::Done && count > 0 {
                                        {
                                            let done_task_ids: Vec<String> = col_tasks.iter().map(|t| t.id.clone()).collect();
                                            rsx! {
                                                button {
                                                    class: "btn btn-ghost btn-xs text-error/60 hover:text-error",
                                                    title: "Delete the tasks in this column",
                                                    onclick: move |_| clear_target.set(Some(done_task_ids.clone())),
                                                    "Clear"
                                                }
                                            }
                                        }
                                    }
                                    if can_edit {
                                        button {
                                            class: "btn btn-ghost btn-xs btn-circle",
                                            title: "Add a task",
                                            disabled: creating(),
                                            onclick: move |_| {
                                                if *creating.peek() { return; }
                                                adding_to.set(Some(col_status_add.clone()));
                                                add_title.set(String::new());
                                            },
                                            "+"
                                        }
                                    }
                                }
                            }

                            // Quick-add input
                            if is_adding {
                                {
                                    let col_status_s = col_status_submit.clone();
                                    rsx! {
                                        div { class: "card bg-base-100 shadow-sm",
                                            div { class: "card-body p-2",
                                                input {
                                                    class: "input input-bordered input-sm w-full",
                                                    r#type: "text",
                                                    placeholder: "Task title...",
                                                    autofocus: true,
                                                    readonly: creating(),
                                                    value: "{add_title}",
                                                    oninput: move |e| add_title.set(e.value()),
                                                    onkeydown: move |e: KeyboardEvent| {
                                                        if *creating.peek() { return; }
                                                        if e.key() == Key::Enter && !e.is_auto_repeating() {
                                                            let title = add_title.peek().trim().to_string();
                                                            if title.is_empty() {
                                                                adding_to.set(None);
                                                                return;
                                                            }
                                                            let pid = pid_sig.peek().clone();
                                                            let status = col_status_s.clone();
                                                            creating.set(true);
                                                            spawn(async move {
                                                                let req = CreateTaskRequest {
                                                                    title,
                                                                    status: Some(status),
                                                                    section_id: None,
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
                                                                creating.set(false);
                                                                match result {
                                                                    Ok(task) => {
                                                                        if pid == *pid_sig.peek() {
                                                                            add_new_task(&mut tasks.write(), task);
                                                                        }
                                                                        action_error.set(None);
                                                                        adding_to.set(None);
                                                                        add_title.set(String::new());
                                                                    }
                                                                    Err(e) => action_error.set(Some(e)),
                                                                }
                                                            });
                                                        } else if e.key() == Key::Escape {
                                                            adding_to.set(None);
                                                            add_title.set(String::new());
                                                        }
                                                    },
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // Task cards. The dragged card is filtered out of
                            // `col_tasks` so `drop_index` indexes directly into
                            // the rendered slots — render the indicator at the
                            // gap whose position matches `drop_index`.
                            for (i, task) in col_tasks.iter().enumerate() {
                                {
                                    let task_id_click = task.id.clone();
                                    let task_id_drag = task.id.clone();
                                    let is_dragging_card = dragged_render_idx == Some(i);
                                    // Suppress the indicator at the dragged card's
                                    // own slot — that position is the no-op drop.
                                    let show_indicator = is_drop_target
                                        && !is_dragging_card
                                        && drop_idx_render == Some(i);
                                    rsx! {
                                        div {
                                            key: "{task.id}",
                                            class: "flex flex-col gap-2",
                                            if show_indicator {
                                                div { class: "h-1 bg-primary rounded-full mx-1" }
                                            }
                                            BoardCard {
                                                task: task.clone(),
                                                available_labels: available_labels.read().clone(),
                                                dragging: is_dragging_card,
                                                draggable: can_edit,
                                                on_click: move |_: String| {
                                                    detail_task_id.set(Some(task_id_click.clone()));
                                                },
                                                on_drag_start: move |_: String| {
                                                    drag_task_id.set(Some(task_id_drag.clone()));
                                                },
                                            }
                                        }
                                    }
                                }
                            }

                            // Trailing indicator (drop at end of lane).
                            if is_drop_target && drop_idx_render == Some(col_tasks.len()) {
                                div { class: "h-1 bg-primary rounded-full mx-1" }
                            }

                            // Empty state
                            if col_tasks.is_empty() && !is_adding && !has_drag {
                                div { class: "text-base-content/40 text-center text-sm py-8",
                                    "No tasks"
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Some(ids) = clear_target() {
            ConfirmDialog {
                title: "Delete done tasks?",
                text: format!("{} with all subtasks and comments will be deleted. This cannot be undone.", super::count_tasks(ids.len())),
                confirm: "Delete",
                on_confirm: move |_| {
                    let ids = ids.clone();
                    let pid = pid_sig.peek().clone();
                    spawn(async move {
                        action_error.set(use_tasks::delete_done_tasks(&ids).await.err());
                        if let Ok(t) = use_tasks::list_top_level_tasks(&pid).await {
                            tasks.set(t);
                        }
                    });
                },
                on_close: move |_| clear_target.set(None),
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
                        if let Ok(t) = use_tasks::list_top_level_tasks(&pid).await {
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
