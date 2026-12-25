pub mod assigned_view;
pub mod board_card;
pub mod board_view;
pub mod list_view;
pub mod project_settings;
pub mod schedule_view;
pub mod task_detail;
mod task_text;

use dioxus::prelude::*;
use gloo_storage::{LocalStorage, Storage};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use uncloud_common::{
    ProjectPermission, ProjectView, ServerEvent, TaskLabelResponse, TaskProjectResponse,
    TaskResponse, TaskSectionResponse, TaskStatus,
};

pub use schedule_view::ScheduleView;

use crate::hooks::use_events::use_events;
use crate::hooks::use_tasks;
use crate::state::AuthState;
use project_settings::ProjectSettings;
use task_detail::TaskDetail;

// Sidebar navigation reuses the view. Keep the original signals alive so a
// pending save can finish (or leave a retryable draft) in its own project.
fn use_project_state<T: Clone + 'static>(project_id: &str, init: impl FnOnce() -> T) -> T {
    let states = use_hook(|| Rc::new(RefCell::new(HashMap::new())));
    let mut states = states.borrow_mut();
    states
        .entry(project_id.to_owned())
        .or_insert_with(init)
        .clone()
}

#[derive(Clone)]
struct QuickAdd<T: 'static> {
    target: Signal<T>,
    text: Signal<String>,
    pending: Signal<bool>,
}

impl<T: Default + 'static> Default for QuickAdd<T> {
    fn default() -> Self {
        Self {
            target: Signal::new(T::default()),
            text: Signal::new(String::new()),
            pending: Signal::new(false),
        }
    }
}

/// Fixed palette for task labels. New labels are constrained to these so the
/// visual language stays consistent across the app.
pub const LABEL_PALETTE: &[&str] = &[
    "#ef4444", // red
    "#f97316", // orange
    "#eab308", // yellow
    "#22c55e", // green
    "#14b8a6", // teal
    "#3b82f6", // blue
    "#a855f7", // purple
    "#ec4899", // pink
];

/// Default fallback colour for labels that no longer have a matching TaskLabel
/// document (e.g. just-deleted server-side, brief race window).
pub const LABEL_FALLBACK_COLOR: &str = "#6b7280"; // gray-500

/// Look up the colour for a label name in the project's label catalogue,
/// returning a stable fallback when the name is not found.
pub fn label_color_for<'a>(labels: &'a [TaskLabelResponse], name: &str) -> &'a str {
    labels
        .iter()
        .find(|l| l.name == name)
        .map(|l| l.color.as_str())
        .unwrap_or(LABEL_FALLBACK_COLOR)
}

/// Reusable filter strip for narrowing tasks by label.
/// `selected` holds the set of active label names (OR semantics: a task matches
/// when at least one of its labels is in `selected`). When empty, nothing is
/// filtered.
#[component]
pub fn LabelFilterBar(
    available_labels: Vec<TaskLabelResponse>,
    selected: Signal<HashSet<String>>,
) -> Element {
    let mut open = use_signal(|| false);
    let mut selected = selected;

    if available_labels.is_empty() {
        return rsx! { div {} };
    }

    let active_count = selected.read().len();
    let labels_for_pills = available_labels.clone();

    rsx! {
        div { class: "flex items-center flex-wrap gap-1.5 mb-3",
            button {
                class: if active_count > 0 {
                    "btn btn-sm btn-primary gap-1"
                } else {
                    "btn btn-sm btn-ghost gap-1"
                },
                onclick: move |_| {
                    let next = !*open.peek();
                    open.set(next);
                },
                // Filter icon
                svg {
                    class: "w-3.5 h-3.5",
                    xmlns: "http://www.w3.org/2000/svg",
                    view_box: "0 0 24 24",
                    fill: "none",
                    stroke: "currentColor",
                    stroke_width: "2",
                    stroke_linecap: "round",
                    stroke_linejoin: "round",
                    polygon { points: "22 3 2 3 10 12.46 10 19 14 21 14 12.46 22 3" }
                }
                "Labels"
                if active_count > 0 {
                    span { class: "badge badge-xs badge-neutral", "{active_count}" }
                }
            }

            // Active filter pills
            for name in selected.read().iter().cloned().collect::<Vec<_>>() {
                {
                    let color = label_color_for(&labels_for_pills, &name).to_string();
                    let name_remove = name.clone();
                    rsx! {
                        span {
                            key: "{name}",
                            class: "inline-flex items-center gap-1 px-2 py-0.5 rounded text-xs font-medium text-white",
                            style: "background: {color};",
                            "{name}"
                            button {
                                class: "opacity-70 hover:opacity-100 leading-none",
                                title: "Clear",
                                onclick: move |_| {
                                    selected.write().remove(&name_remove);
                                },
                                "×"
                            }
                        }
                    }
                }
            }

            if active_count > 0 {
                button {
                    class: "btn btn-ghost btn-xs",
                    onclick: move |_| selected.write().clear(),
                    "Clear all"
                }
            }
        }

        // Picker dropdown
        if *open.read() {
            div { class: "mb-3 p-2 bg-base-200 rounded-box max-w-md",
                div { class: "max-h-48 overflow-y-auto space-y-1",
                    for label in available_labels.iter() {
                        {
                            let l_name = label.name.clone();
                            let l_color = label.color.clone();
                            let l_id = label.id.clone();
                            let is_selected = selected.read().contains(&l_name);
                            let l_name_toggle = l_name.clone();

                            rsx! {
                                button {
                                    key: "{l_id}",
                                    class: "w-full flex items-center gap-2 px-2 py-1 rounded hover:bg-base-300 text-left",
                                    onclick: move |_| {
                                        let mut s = selected.write();
                                        if s.contains(&l_name_toggle) {
                                            s.remove(&l_name_toggle);
                                        } else {
                                            s.insert(l_name_toggle.clone());
                                        }
                                    },
                                    input {
                                        class: "checkbox checkbox-xs pointer-events-none",
                                        r#type: "checkbox",
                                        checked: is_selected,
                                    }
                                    span {
                                        class: "px-2 py-0.5 rounded text-xs font-medium text-white",
                                        style: "background: {l_color};",
                                        "{l_name}"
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

/// True when the task should be visible given the current label filter.
/// Empty filter = no narrowing.
pub fn task_matches_label_filter(task_labels: &[String], filter: &HashSet<String>) -> bool {
    filter.is_empty() || task_labels.iter().any(|l| filter.contains(l))
}

/// `tasks` with `moved` at position `index` among the tasks of `in_group`.
/// An index past the end puts it behind the last of them.
pub fn with_task_at(
    tasks: &[TaskResponse],
    moved: TaskResponse,
    index: usize,
    in_group: impl Fn(&TaskResponse) -> bool,
) -> Vec<TaskResponse> {
    let mut all: Vec<TaskResponse> = tasks.iter().filter(|t| t.id != moved.id).cloned().collect();
    let group: Vec<usize> = (0..all.len()).filter(|i| in_group(&all[*i])).collect();
    let at = group
        .get(index)
        .copied()
        .or_else(|| group.last().map(|last| last + 1))
        .unwrap_or(all.len());
    all.insert(at, moved);
    all
}

pub fn count_tasks(count: usize) -> String {
    match count {
        1 => "1 task".to_string(),
        _ => format!("{count} tasks"),
    }
}

/// Adds a task just created, unless a live update has delivered it already.
pub fn add_new_task(tasks: &mut Vec<TaskResponse>, task: TaskResponse) {
    if !tasks.iter().any(|t| t.id == task.id) {
        tasks.push(task);
    }
}

/// `None` when the user does not take part in the project.
pub fn permission_in(project: &TaskProjectResponse, user_id: &str) -> Option<ProjectPermission> {
    if project.owner_id == user_id {
        return Some(ProjectPermission::Admin);
    }
    project
        .members
        .iter()
        .find(|m| m.user_id == user_id)
        .map(|m| m.permission.clone())
}

#[component]
pub fn ErrorBanner(error: Signal<Option<String>>) -> Element {
    let mut error = error;
    let Some(text) = error() else {
        return rsx! {};
    };
    rsx! {
        div { class: "alert alert-error text-sm mb-3 py-2",
            span { class: "flex-1 break-words", "{text}" }
            button {
                class: "btn btn-ghost btn-xs",
                onclick: move |_| error.set(None),
                "Dismiss"
            }
        }
    }
}

const LS_VIEW_MODE: &str = "tasks-view-mode";

fn load_view_mode() -> Option<ProjectView> {
    let s: String = LocalStorage::get(LS_VIEW_MODE).ok()?;
    match s.as_str() {
        "board" => Some(ProjectView::Board),
        "list" => Some(ProjectView::List),
        _ => None,
    }
}

fn save_view_mode(v: &ProjectView) {
    let s = match v {
        ProjectView::Board => "board",
        ProjectView::List => "list",
    };
    let _ = LocalStorage::set(LS_VIEW_MODE, s);
}

#[component]
pub fn TasksSchedulePage() -> Element {
    rsx! {
        div { class: "p-4",
            ScheduleView {}
        }
    }
}

#[component]
pub fn TasksAssignedPage() -> Element {
    rsx! {
        div { class: "p-4",
            assigned_view::AssignedView {}
        }
    }
}

/// The project page defers navigation while the panel has drafts. The panel
/// can also learn of access loss here if its own refresh fails.
#[derive(Clone, Copy)]
struct ProjectPanelState {
    unsaved: Signal<bool>,
    /// Deleted, or the user was removed from it.
    project_gone: Signal<Option<String>>,
}

/// The task shown in the panel and the project it was opened from.
#[derive(Clone, PartialEq)]
pub struct OpenTask {
    project_id: String,
    task_id: String,
}

/// Loading a project's tasks, shared by the page and the view it shows.
#[derive(Clone, Copy, PartialEq)]
pub struct ProjectLoad {
    /// Counts the reasons to read again. A read under way still counts.
    attempt: Signal<u32>,
    /// Counts what was changed here. A read started before that is outdated.
    edits: Signal<u32>,
    /// Why the view has nothing to show.
    error: Signal<Option<String>>,
}

impl ProjectLoad {
    fn edited(mut self) {
        let next = self.edits.peek().wrapping_add(1);
        self.edits.set(next);
    }

    fn refresh(mut self) {
        let next = self.attempt.peek().wrapping_add(1);
        self.attempt.set(next);
    }

    /// Something was saved here: older answers must not bring the old state back.
    fn written(self) {
        self.edited();
        self.refresh();
    }
}

// Wake even when no further events arrive. Dropping the losing future also
// prevents a late response from updating the view after the next read.
async fn bounded_read<T>(read: impl std::future::Future<Output = T>) -> Option<T> {
    use futures::future::{select, Either};
    let timeout = gloo_timers::future::TimeoutFuture::new(30_000);
    futures::pin_mut!(read);
    match select(read, timeout).await {
        Either::Left((result, _)) => Some(result),
        Either::Right(_) => None,
    }
}

fn timed_out() -> String {
    "The request timed out.".into()
}

#[derive(Clone, Copy, PartialEq)]
struct Reading {
    id: u32,
    attempt: u32,
    edits: u32,
}

#[derive(Clone, Copy, PartialEq)]
enum RefreshState {
    Idle,
    Running,
    Queued,
}

#[derive(Clone)]
pub struct PanelChange {
    project_id: String,
    deleted_task_id: Option<String>,
}

fn remove_deleted_task(rows: &mut Vec<TaskResponse>, id: &str) {
    let Some(index) = rows.iter().position(|t| t.id == id) else {
        return; // A live refresh already removed it.
    };
    let deleted = rows.remove(index);
    if let Some(parent_id) = deleted.parent_task_id {
        if let Some(parent) = rows.iter_mut().find(|t| t.id == parent_id) {
            parent.subtask_count = parent.subtask_count.saturating_sub(1);
            if deleted.status == TaskStatus::Done {
                parent.subtask_done_count = parent.subtask_done_count.saturating_sub(1);
            }
        }
    } else {
        rows.retain(|t| t.parent_task_id.as_deref() != Some(id));
    }
}

/// The list needs sections and subtasks, the board only top-level tasks.
/// Only one read runs at a time so older snapshots cannot win.
fn use_project_tasks(
    load: ProjectLoad,
    changes: Signal<Option<PanelChange>>,
    pid_sig: Signal<String>,
    mut tasks: Signal<Vec<TaskResponse>>,
    sections: Option<Signal<Vec<TaskSectionResponse>>>,
) -> bool {
    let ProjectLoad {
        attempt,
        edits,
        mut error,
    } = load;
    let mut loading = use_signal(|| true);
    let mut loaded = use_signal(|| false);
    let mut reading: Signal<Option<Reading>> = use_signal(|| None);
    let mut readers = use_signal(|| 0u32);
    let mut previous = use_signal(|| pid_sig.peek().clone());
    if *previous.peek() != *pid_sig.peek() {
        previous.set(pid_sig.peek().clone());
        loaded.set(false);
        loading.set(true);
        reading.set(None);
    }

    use_effect(move || {
        let Some(change) = changes() else { return };
        if change.project_id != *pid_sig.peek() {
            return;
        }
        if let Some(id) = change.deleted_task_id {
            remove_deleted_task(&mut tasks.write(), &id);
        }
        load.written();
    });

    use_effect(move || {
        let pid = pid_sig.read().clone();
        attempt();
        // Clear any error from a previous view on mount. After a failure
        // keep Retry available until a background read actually succeeds.
        if *loading.peek() {
            error.set(None);
        }
        // Starting over on every change would never show anything while they
        // arrive faster than the server answers. The running read takes care
        // of them afterwards, unless its answer is of no use anymore.
        let running = *reading.peek();
        if running.is_some_and(|r| r.edits == *edits.peek()) {
            return;
        }
        let id = readers.peek().wrapping_add(1);
        readers.set(id);
        let start = move || Reading {
            id,
            attempt: *attempt.peek(),
            edits: *edits.peek(),
        };
        reading.set(Some(start()));
        spawn(async move {
            let mut retried_timeout = false;
            loop {
                let result = bounded_read(async {
                    if sections.is_some() {
                        futures::try_join!(
                            use_tasks::list_all_tasks(&pid),
                            use_tasks::list_sections(&pid)
                        )
                    } else {
                        Ok((use_tasks::list_top_level_tasks(&pid).await?, Vec::new()))
                    }
                })
                .await;
                let Some(this) = (*reading.peek()).filter(|r| r.id == id) else {
                    return;
                };
                if pid != *pid_sig.peek() {
                    return;
                }
                // Allow one replacement even without a queued change. A
                // persistent outage must not start an endless retry loop.
                let replace = result.is_none() && !retried_timeout;
                retried_timeout = result.is_none();
                let again = replace || this.attempt != *attempt.peek();
                if this.edits == *edits.peek() {
                    match result.unwrap_or_else(|| Err(timed_out())) {
                        Ok((rows, groups)) => {
                            error.set(None);
                            if let Some(mut sections) = sections {
                                sections.set(groups);
                            }
                            tasks.set(rows);
                            loaded.set(true);
                            loading.set(false);
                        }
                        Err(e) if !*loaded.peek() => {
                            error.set(Some(e));
                            loading.set(false);
                        }
                        _ => {}
                    }
                    if !again {
                        reading.set(None);
                        return;
                    }
                }
                reading.set(Some(start()));
            }
        });
    });
    loading()
}

#[component]
pub fn TasksProjectPage(project_id: String) -> Element {
    let nav = use_navigator();
    let ProjectPanelState {
        unsaved,
        mut project_gone,
    } = use_context_provider(|| ProjectPanelState {
        unsaved: Signal::new(false),
        project_gone: Signal::new(None),
    });
    // A retained panel can belong to a different project than the page.
    let mut page_gone = use_signal(|| false);
    let mut view_mode: Signal<ProjectView> =
        use_signal(|| load_view_mode().unwrap_or(ProjectView::Board));
    let mut project_name = use_signal(|| String::new());
    let mut project_color = use_signal(|| "#3B82F6".to_string());
    let mut project_owner_id = use_signal(String::new);
    let mut project_members: Signal<Vec<uncloud_common::ProjectMemberResponse>> =
        use_signal(Vec::new);
    let mut permission: Signal<Option<ProjectPermission>> = use_signal(|| None);
    let mut show_settings = use_signal(|| false);
    let load = ProjectLoad {
        attempt: use_signal(|| 0),
        edits: use_signal(|| 0),
        error: use_signal(|| None),
    };
    let mut view_error = load.error;
    let mut project_attempt = use_signal(|| 0u32);
    // A project GET and a live membership lookup can both supply permissions.
    // Order them by request start, even when the responses arrive in reverse.
    let mut membership = use_signal(|| RefreshState::Idle);
    let mut metadata_revision = use_signal(|| 0u32);
    let mut begin_metadata = move || {
        let next = metadata_revision.peek().wrapping_add(1);
        metadata_revision.set(next);
        next
    };
    // Why the project itself is missing. Without it nobody may edit.
    let mut project_error: Signal<Option<String>> = use_signal(|| None);
    let mut project_loading = use_signal(|| false);
    let mut retry_project = move || {
        let next = project_attempt.peek().wrapping_add(1);
        project_attempt.set(next);
    };
    let auth_state = use_context::<Signal<AuthState>>();
    let my_id = move || {
        auth_state
            .peek()
            .user
            .as_ref()
            .map(|u| u.id.clone())
            .unwrap_or_default()
    };
    let mut show_project = move |p: TaskProjectResponse| {
        project_error.set(None);
        // Later changes of the default must not switch the view while in use.
        if permission.peek().is_none() && load_view_mode().is_none() {
            view_mode.set(p.default_view.clone());
        }
        permission.set(permission_in(&p, &my_id()));
        project_name.set(p.name);
        project_color.set(p.color.unwrap_or_else(|| "#3B82F6".to_string()));
        project_owner_id.set(p.owner_id);
        project_members.set(p.members);
    };

    // Project label catalogue, lifted here so BoardView, ListView, ProjectSettings,
    // and the TaskDetail mounted under board/list views all share one source of
    // truth — edits in one surface appear immediately in the others.
    let mut available_labels: Signal<Vec<TaskLabelResponse>> = use_signal(Vec::new);

    // Sync prop into a Signal so use_effect re-runs when the route changes
    // (clicking a different project in the sidebar swaps the prop in place).
    let mut pid_sig = use_signal(|| project_id.clone());
    if *pid_sig.peek() != project_id {
        pid_sig.set(project_id.clone());
        page_gone.set(false);
        load.refresh();
        retry_project();
        // Until the new project has loaded, nothing may show or edit it under
        // the previous one's name.
        show_settings.set(false);
        permission.set(None);
        project_error.set(None);
        view_error.set(None);
        project_name.set(String::new());
        project_members.set(Vec::new());
        available_labels.set(Vec::new());
    }

    use_effect(move || {
        if page_gone() && !unsaved() {
            nav.push(crate::router::Route::Tasks {});
        }
    });

    // The panel lives here because the views drop their content while another
    // project loads, and unsaved text would go with it.
    let mut open_task: Signal<Option<OpenTask>> = use_signal(|| None);
    let mut open_task_refresh = use_signal(|| 0u32);
    let mut open_task_labels: Signal<Vec<TaskLabelResponse>> = use_signal(Vec::new);
    let mut changes: Signal<Option<PanelChange>> = use_signal(|| None);
    // The panel's own request for the labels may fail.
    use_effect(move || {
        if open_task.read().is_some() {
            let labels = available_labels.peek().clone();
            open_task_labels.set(labels);
        } else {
            project_gone.set(None);
        }
    });
    use_effect(move || {
        let has_text = unsaved();
        let left = open_task
            .read()
            .as_ref()
            .is_some_and(|t| t.project_id != *pid_sig.read());
        if left && !has_text {
            open_task.set(None);
        }
    });
    use_events(move |evt| {
        if let ServerEvent::TaskChanged {
            task_id: Some(id), ..
        } = evt
        {
            spawn(async move {
                if open_task.peek().as_ref().is_some_and(|t| t.task_id == id) {
                    let next = open_task_refresh.peek().wrapping_add(1);
                    open_task_refresh.set(next);
                }
            });
        }
    });

    // Refresh labels independently so slow label reads cannot hold up
    // permission changes, and frequent membership reads cannot starve labels.
    let mut label_read = use_signal(|| RefreshState::Idle);
    let mut refresh_labels = move || {
        if *label_read.peek() != RefreshState::Idle {
            label_read.set(RefreshState::Queued);
            return;
        }
        let pid = pid_sig.peek().clone();
        let attempt = *project_attempt.peek();
        label_read.set(RefreshState::Running);
        spawn(async move {
            loop {
                let labels = bounded_read(use_tasks::list_labels(&pid)).await;
                if pid != *pid_sig.peek() || attempt != *project_attempt.peek() {
                    return;
                }
                if let Some(Ok(labels)) = labels {
                    available_labels.set(labels);
                }
                if *label_read.peek() != RefreshState::Queued {
                    label_read.set(RefreshState::Idle);
                    return;
                }
                label_read.set(RefreshState::Running);
            }
        });
    };

    // Fetch project to get name + default_view, and the project's label catalogue
    use_effect(move || {
        let pid = pid_sig.read().clone();
        let this_attempt = project_attempt();
        membership.set(RefreshState::Idle);
        label_read.set(RefreshState::Idle);
        let revision = begin_metadata();
        project_loading.set(true);
        spawn(async move {
            let project = bounded_read(use_tasks::get_project(&pid))
                .await
                .unwrap_or_else(|| Err(timed_out()));
            let stale = || {
                pid != *pid_sig.peek()
                    || this_attempt != *project_attempt.peek()
                    || revision != *metadata_revision.peek()
            };
            if stale() {
                return;
            }
            project_loading.set(false);
            match project {
                Ok(p) => show_project(p),
                // A live update may have brought the project in the meantime.
                Err(e) if permission.peek().is_none() => project_error.set(Some(e)),
                Err(_) => {}
            }
            refresh_labels();
        });
    });

    // A live refresh also recovers a failed view. Only retry metadata
    // separately for task events, since project events load it below.
    use_events(move |evt| {
        let ServerEvent::TaskChanged {
            project_id: pid,
            task_id,
        } = evt
        else {
            return;
        };
        spawn(async move {
            if pid == *pid_sig.peek() {
                load.refresh();
                if task_id.is_some() && project_error.peek().is_some() && !*project_loading.peek() {
                    retry_project();
                }
            }
            if task_id.is_some() {
                return;
            }
            let panel_matches = || {
                open_task
                    .peek()
                    .as_ref()
                    .is_some_and(|t| t.project_id == pid)
            };
            if pid != *pid_sig.peek() {
                // A retained panel can still lose access to its old project.
                if panel_matches() {
                    if let Some(Ok(projects)) = bounded_read(use_tasks::list_projects()).await {
                        if panel_matches() && !projects.iter().any(|p| p.id == pid) {
                            project_gone.set(Some(pid));
                        }
                    }
                }
                return;
            }

            // The first event supersedes a pending GET immediately. Subsequent
            // events queue one more lookup instead of starving the current one.
            if *membership.peek() != RefreshState::Idle {
                membership.set(RefreshState::Queued);
                return;
            }
            loop {
                membership.set(RefreshState::Running);
                let revision = begin_metadata();
                let projects = bounded_read(use_tasks::list_projects()).await;
                if revision != *metadata_revision.peek() && pid == *pid_sig.peek() {
                    return;
                }
                if let Some(Ok(projects)) = projects {
                    let project = projects.into_iter().find(|p| p.id == pid);
                    if panel_matches() && project.is_none() {
                        project_gone.set(Some(pid.clone()));
                    }
                    if pid != *pid_sig.peek() {
                        return;
                    }
                    project_loading.set(false);
                    page_gone.set(project.is_none());
                    match project {
                        Some(project) => show_project(project),
                        None => {
                            membership.set(RefreshState::Idle);
                            return;
                        }
                    }
                } else if pid != *pid_sig.peek() {
                    return;
                } else if *project_loading.peek() || project_error.peek().is_some() {
                    membership.set(RefreshState::Idle);
                    retry_project();
                    return;
                }

                refresh_labels();
                if *membership.peek() == RefreshState::Queued {
                    continue;
                }
                membership.set(RefreshState::Idle);
                return;
            }
        });
    });

    let load_failure = if let Some(reason) = project_error() {
        Some(format!(
            "Could not load this project. It cannot be edited until it has loaded. {reason}"
        ))
    } else {
        view_error().map(|reason| format!("Could not load the tasks of this project. {reason}"))
    };
    let is_admin = permission() == Some(ProjectPermission::Admin);
    let can_edit = matches!(
        permission(),
        Some(ProjectPermission::Editor | ProjectPermission::Admin)
    );

    rsx! {
        div { class: "p-4",
            // View toggle header
            div { class: "flex flex-wrap items-center justify-between gap-2 mb-4",
                div { class: "flex items-center gap-2 min-w-0",
                    h1 { class: "text-2xl font-bold break-words min-w-0", "{project_name}" }
                    if is_admin {
                        button {
                            class: "btn btn-ghost btn-sm btn-circle",
                            onclick: move |_| show_settings.set(true),
                            // Gear icon (Lucide settings)
                            svg {
                                class: "w-4 h-4",
                                xmlns: "http://www.w3.org/2000/svg",
                                width: "24",
                                height: "24",
                                view_box: "0 0 24 24",
                                fill: "none",
                                stroke: "currentColor",
                                stroke_width: "2",
                                stroke_linecap: "round",
                                stroke_linejoin: "round",
                                path { d: "M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z" }
                                circle { cx: "12", cy: "12", r: "3" }
                            }
                        }
                    }
                    if permission() == Some(ProjectPermission::Viewer) {
                        span { class: "badge badge-ghost badge-sm shrink-0", "View only" }
                    }
                }
                div { class: "join",
                    button {
                        class: if *view_mode.read() == ProjectView::Board {
                            "btn btn-sm join-item btn-active"
                        } else {
                            "btn btn-sm join-item"
                        },
                        onclick: move |_| {
                            view_mode.set(ProjectView::Board);
                            save_view_mode(&ProjectView::Board);
                        },
                        // Kanban icon
                        svg {
                            class: "w-4 h-4 mr-1",
                            xmlns: "http://www.w3.org/2000/svg",
                            width: "24",
                            height: "24",
                            view_box: "0 0 24 24",
                            fill: "none",
                            stroke: "currentColor",
                            stroke_width: "2",
                            stroke_linecap: "round",
                            stroke_linejoin: "round",
                            rect { x: "3", y: "3", width: "7", height: "18", rx: "1" }
                            rect { x: "14", y: "3", width: "7", height: "10", rx: "1" }
                        }
                        "Board"
                    }
                    button {
                        class: if *view_mode.read() == ProjectView::List {
                            "btn btn-sm join-item btn-active"
                        } else {
                            "btn btn-sm join-item"
                        },
                        onclick: move |_| {
                            view_mode.set(ProjectView::List);
                            save_view_mode(&ProjectView::List);
                        },
                        // List icon
                        svg {
                            class: "w-4 h-4 mr-1",
                            xmlns: "http://www.w3.org/2000/svg",
                            width: "24",
                            height: "24",
                            view_box: "0 0 24 24",
                            fill: "none",
                            stroke: "currentColor",
                            stroke_width: "2",
                            stroke_linecap: "round",
                            stroke_linejoin: "round",
                            path { d: "M3 12h18" }
                            path { d: "M3 6h18" }
                            path { d: "M3 18h18" }
                        }
                        "List"
                    }
                }
            }
            if let Some(message) = load_failure {
                div { class: "alert alert-error text-sm mb-3 py-2", role: "alert",
                    span { class: "flex-1 break-words", "{message}" }
                    button {
                        class: "btn btn-sm",
                        disabled: project_loading(),
                        onclick: move |_| { retry_project(); load.written(); },
                        "Retry"
                    }
                }
            }
            // Render the appropriate view
            match *view_mode.read() {
                ProjectView::List => rsx! {
                    list_view::ListView {
                        project_id: project_id.clone(),
                        available_labels,
                        can_edit,
                        open_task,
                        changes,
                        load,
                    }
                },
                _ => rsx! {
                    board_view::BoardView {
                        project_id: project_id.clone(),
                        available_labels,
                        can_edit,
                        open_task,
                        changes,
                        load,
                    }
                },
            }
        }

        if let Some(open) = open_task() {
            TaskDetail {
                task_id: open.task_id,
                refresh_key: open_task_refresh(),
                available_labels: open_task_labels,
                on_close: move |_| open_task.set(None),
                on_updated: move |_| {
                    if open.project_id == *pid_sig.peek() {
                        let labels = open_task_labels.peek().clone();
                        available_labels.set(labels);
                    }
                    changes.set(Some(PanelChange {
                        project_id: open.project_id.clone(),
                        deleted_task_id: None,
                    }));
                },
                on_deleted: move |id| {
                    if let Some(task) = open_task.write().take() {
                        changes.set(Some(PanelChange {
                            project_id: task.project_id,
                            deleted_task_id: Some(id),
                        }));
                    }
                },
            }
        }

        // Project settings modal
        if *show_settings.read() {
            ProjectSettings {
                project_id: project_id.clone(),
                project_name: project_name.read().clone(),
                project_color: project_color.read().clone(),
                owner_id: project_owner_id.read().clone(),
                members: project_members.read().clone(),
                available_labels,
                on_close: move |_| show_settings.set(false),
                on_deleted: move |_| {
                    nav.push(crate::router::Route::Tasks {});
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uncloud_common::{TaskPriority, TaskStatus};

    fn task(id: &str, status: TaskStatus) -> TaskResponse {
        TaskResponse {
            id: id.to_string(),
            project_id: String::new(),
            project_name: None,
            section_id: None,
            parent_task_id: None,
            title: id.to_string(),
            description: None,
            status,
            status_note: None,
            priority: TaskPriority::Low,
            assignee_id: None,
            assignee_username: None,
            labels: Vec::new(),
            due_date: None,
            recurrence_rule: None,
            position: 0,
            attachments: Vec::new(),
            subtask_count: 0,
            subtask_done_count: 0,
            comment_count: 0,
            created_by: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
            completed_at: None,
            completion_history: Vec::new(),
        }
    }

    fn order(tasks: &[TaskResponse]) -> String {
        tasks.iter().map(|t| t.id.as_str()).collect()
    }

    #[test]
    fn local_deletion_updates_counts_once_and_removes_children() {
        let mut parent = task("a", TaskStatus::Todo);
        parent.subtask_count = 2;
        parent.subtask_done_count = 1;
        let mut done = task("b", TaskStatus::Done);
        let mut todo = task("c", TaskStatus::Todo);
        done.parent_task_id = Some(parent.id.clone());
        todo.parent_task_id = Some(parent.id.clone());
        let mut rows = vec![parent, done, todo, task("d", TaskStatus::Todo)];
        remove_deleted_task(&mut rows, "b");
        remove_deleted_task(&mut rows, "b");
        assert_eq!(rows[0].subtask_count, 1);
        assert_eq!(rows[0].subtask_done_count, 0);
        remove_deleted_task(&mut rows, "a");
        assert_eq!(order(&rows), "d");
    }

    #[test]
    fn tasks_are_placed_within_their_group() {
        let tasks = [
            task("a", TaskStatus::Todo),
            task("b", TaskStatus::Done),
            task("c", TaskStatus::Todo),
            task("d", TaskStatus::Done),
        ];
        let todo = |t: &TaskResponse| t.status == TaskStatus::Todo;
        let done = |t: &TaskResponse| t.status == TaskStatus::Done;

        assert_eq!(
            order(&with_task_at(&tasks, tasks[2].clone(), 0, todo)),
            "cabd"
        );
        assert_eq!(
            order(&with_task_at(&tasks, tasks[0].clone(), 1, todo)),
            "bcad"
        );

        let moved = task("a", TaskStatus::Done);
        assert_eq!(order(&with_task_at(&tasks, moved.clone(), 1, done)), "bcad");
        assert_eq!(order(&with_task_at(&tasks, moved.clone(), 9, done)), "bcda");
        assert_eq!(order(&with_task_at(&tasks, moved, 0, |_| false)), "bcda");
    }
}
