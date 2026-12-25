use std::collections::HashMap;

use dioxus::prelude::*;
use uncloud_common::{
    CreateTaskLabelRequest, CreateTaskRequest, FileResponse, FolderResponse, NthWeek,
    ProjectMemberResponse, ProjectPermission, RecurrenceRule, ServerEvent, TaskCommentResponse,
    TaskLabelResponse, TaskPriority, TaskResponse, TaskStatus, UpdateTaskRequest,
    UpdateTaskStatusRequest,
};

use super::task_text::{Draft, TaskText, TextField};
use super::{label_color_for, permission_in, ErrorBanner, ProjectPanelState, LABEL_PALETTE};
use crate::components::file_open_viewer::FileOpenViewer;
use crate::hooks::use_events::use_events;
use crate::hooks::use_file_opener::{use_file_opener, FileOpenTarget};
use crate::hooks::{use_files, use_tasks};
use crate::state::AuthState;

fn format_recurrence(rule: &RecurrenceRule) -> String {
    match rule {
        RecurrenceRule::Daily => "Every day".to_string(),
        RecurrenceRule::Weekly { days } => {
            let day_names = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
            let selected: Vec<&str> = days
                .iter()
                .filter_map(|d| day_names.get(*d as usize).copied())
                .collect();
            if selected.len() == 7 {
                "Every day".to_string()
            } else if selected.is_empty() {
                "Weekly".to_string()
            } else {
                format!("Every {}", selected.join(", "))
            }
        }
        RecurrenceRule::Monthly { day_of_month } => format!(
            "Monthly on the {}{}",
            day_of_month,
            ordinal_suffix(*day_of_month)
        ),
        RecurrenceRule::MonthlyByWeekday { nth, weekday } => {
            let day_names = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
            let nth_label = match nth {
                NthWeek::First => "first",
                NthWeek::Second => "second",
                NthWeek::Third => "third",
                NthWeek::Fourth => "fourth",
                NthWeek::Last => "last",
            };
            let day = day_names.get(*weekday as usize).copied().unwrap_or("???");
            format!("Monthly on the {} {}", nth_label, day)
        }
        RecurrenceRule::Yearly { month, day } => {
            let month_names = [
                "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
            ];
            let m = month_names
                .get((*month as usize).saturating_sub(1))
                .unwrap_or(&"???");
            format!("Every {} {}", m, day)
        }
        RecurrenceRule::Custom { interval_days } => {
            if *interval_days == 1 {
                "Every day".to_string()
            } else {
                format!("Every {} days", interval_days)
            }
        }
    }
}

fn ordinal_suffix(n: u8) -> &'static str {
    match (n % 10, n % 100) {
        (1, 11) => "th",
        (1, _) => "st",
        (2, 12) => "th",
        (2, _) => "nd",
        (3, 13) => "th",
        (3, _) => "rd",
        _ => "th",
    }
}

fn is_edited(comment: &TaskCommentResponse) -> bool {
    !comment.updated_at.is_empty() && comment.updated_at != comment.created_at
}

fn refresh_failed(reason: &str) -> String {
    format!("Could not load the latest version of this task. {reason}")
}

/// Text that can no longer be saved, for copying.
#[component]
fn LostText(label: String, text: String, on_discard: EventHandler<()>) -> Element {
    rsx! {
        div { class: "my-4 space-y-2",
            h3 { class: "font-semibold", "{label} (unsaved)" }
            p { class: "whitespace-pre-wrap break-words select-text", "{text}" }
            button { class: "btn btn-sm", onclick: move |_| on_discard.call(()), "Discard draft" }
        }
    }
}

#[component]
pub fn TaskDetail(
    task_id: String,
    #[props(default = 0)] refresh_key: u32,
    /// Project's label catalogue, lifted from the parent so edits propagate to
    /// sibling views (board cards, list rows). Parents that don't share a
    /// catalogue (e.g. ScheduleView) can pass a fresh `use_signal(Vec::new)` —
    /// TaskDetail populates it on task load.
    available_labels: Signal<Vec<TaskLabelResponse>>,
    on_close: EventHandler<()>,
    on_updated: EventHandler<()>,
    #[props(default)] on_deleted: EventHandler<String>,
) -> Element {
    let mut task: Signal<Option<TaskResponse>> = use_signal(|| None);
    let mut comments: Signal<Vec<TaskCommentResponse>> = use_signal(Vec::new);
    let mut subtasks: Signal<Vec<TaskResponse>> = use_signal(Vec::new);
    let mut available_labels = available_labels;
    let mut label_picker_open = use_signal(|| false);
    let mut label_picker_filter = use_signal(String::new);
    let mut label_picker_color = use_signal(|| LABEL_PALETTE[5].to_string());
    let mut loading = use_signal(|| true);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    // A change that could not be saved; `error` is for a task that cannot be
    // shown at all.
    let mut action_error: Signal<Option<String>> = use_signal(|| None);
    let mut refresh_error: Signal<Option<String>> = use_signal(|| None);
    let mut can_edit = use_signal(|| false);
    // Keep local text outside the editor so it survives removal of the task.
    let mut title_draft = use_signal(|| None::<Draft>);
    let mut note_draft = use_signal(|| None::<Draft>);
    let mut description_draft = use_signal(|| None::<Draft>);
    let mut new_comment = use_signal(String::new);
    let mut editing_comment_id: Signal<Option<String>> = use_signal(|| None);
    let mut comment_edit_draft = use_signal(String::new);
    let mut new_subtask_title = use_signal(String::new);
    let mut adding_subtask = use_signal(|| false);
    // Keep each draft in place until its request succeeds.
    let mut sending_comment = use_signal(|| false);
    let mut saving_comment = use_signal(|| false);
    let mut saving_subtask = use_signal(|| false);
    let mut unavailable = use_signal(|| false);
    let on_unavailable = use_callback(move |()| {
        if *unavailable.peek() {
            return;
        }
        unavailable.set(true);
        can_edit.set(false);
        task.set(None);
        let edit_unchanged = comments.peek().iter().any(|c| {
            editing_comment_id.peek().as_deref() == Some(c.id.as_str())
                && *comment_edit_draft.peek() == c.body
        });
        if edit_unchanged {
            editing_comment_id.set(None);
        }
        comments.set(Vec::new());
        subtasks.set(Vec::new());
    });

    let panel = try_use_context::<ProjectPanelState>();
    use_effect(move || {
        if let Some(ProjectPanelState { project_gone, .. }) = panel {
            // The panel can outlive a switch to another project.
            let gone = project_gone
                .read()
                .as_ref()
                .is_some_and(|gone| task.peek().as_ref().is_none_or(|t| t.project_id == *gone));
            if gone {
                on_unavailable.call(());
            }
        }
    });
    use_effect(move || {
        let Some(ProjectPanelState { mut unsaved, .. }) = panel else {
            return;
        };
        let has_text = [
            (TextField::Title, title_draft),
            (TextField::Note, note_draft),
            (TextField::Description, description_draft),
        ]
        .iter()
        .any(|(field, draft)| {
            let draft = draft.read();
            draft
                .as_ref()
                .is_some_and(|d| d.changed_text(*field).is_some())
        }) || !new_comment.read().trim().is_empty()
            || editing_comment_id.read().is_some()
            || !new_subtask_title.read().trim().is_empty();
        if *unsaved.peek() != has_text {
            unsaved.set(has_text);
        }
    });
    use_drop(move || {
        if let Some(ProjectPanelState { mut unsaved, .. }) = panel {
            // The page may be going away together with the panel.
            if let Ok(mut unsaved) = unsaved.try_write() {
                *unsaved = false;
            }
        }
    });

    let mut confirm_delete_comment_id: Signal<Option<String>> = use_signal(|| None);

    // Attachments: file metadata cache keyed by file id, populated lazily as
    // we resolve each id on the task or after a successful attach.
    let mut attachment_files: Signal<HashMap<String, FileResponse>> = use_signal(HashMap::new);
    let mut show_attach_picker = use_signal(|| false);

    // Project members for the assignee picker.
    let mut members: Signal<Vec<ProjectMemberResponse>> = use_signal(Vec::new);

    // In-panel viewer for opening attached files. The dispatch closure
    // (audio→player, image→Lightbox, etc.) is shared with FileBrowser via
    // `use_file_opener`.
    let viewer_target: Signal<Option<FileOpenTarget>> = use_signal(|| None);
    let open_file = use_file_opener(viewer_target);
    // `open_file` is `FnMut + Clone`; clone per-iteration / per-closure so each
    // captures its own mutable copy.

    let auth_state = use_context::<Signal<AuthState>>();
    let current_user_id: Option<String> = auth_state.read().user.as_ref().map(|u| u.id.clone());

    // Recurrence editing
    let mut editing_recurrence = use_signal(|| false);
    let mut rec_type = use_signal(|| "none".to_string());
    let mut rec_weekly_days: Signal<Vec<u8>> = use_signal(Vec::new);
    let mut rec_monthly_day = use_signal(|| 1u8);
    let mut rec_monthly_nth = use_signal(|| NthWeek::First);
    let mut rec_monthly_weekday = use_signal(|| 5u8); // Saturday
    let mut rec_yearly_month = use_signal(|| 1u8);
    let mut rec_yearly_day = use_signal(|| 1u8);
    let mut rec_custom_days = use_signal(|| 7u32);

    // Delete confirmation
    let mut confirm_delete = use_signal(|| false);

    // Track refresh_key in a signal so the effect re-runs when it changes
    let mut refresh_sig = use_signal(|| refresh_key);
    if *refresh_sig.peek() != refresh_key {
        refresh_sig.set(refresh_key);
    }

    // Sync task_id prop into a signal so the fetch effect re-runs if the parent
    // swaps tasks without remounting (defensive — most parents do remount).
    let mut tid_sig = use_signal(|| task_id.clone());
    if *tid_sig.peek() != task_id {
        tid_sig.set(task_id.clone());
        title_draft.set(None);
        note_draft.set(None);
        description_draft.set(None);
        new_comment.set(String::new());
        editing_comment_id.set(None);
        comment_edit_draft.set(String::new());
        new_subtask_title.set(String::new());
        adding_subtask.set(false);
        sending_comment.set(false);
        saving_comment.set(false);
        saving_subtask.set(false);
        unavailable.set(false);
        task.set(None);
        loading.set(true);
    }

    // Membership changes have no task id. Handle them here so the detail
    // also follows permission changes in Schedule and Assigned to me.
    let mut project_refresh = use_signal(|| 0u32);
    use_events(move |event| {
        if let ServerEvent::TaskChanged {
            project_id,
            task_id: None,
        } = event
        {
            spawn(async move {
                if task
                    .peek()
                    .as_ref()
                    .is_none_or(|t| t.project_id == project_id)
                {
                    let next = project_refresh.peek().wrapping_add(1);
                    project_refresh.set(next);
                }
            });
        }
    });

    // Fetch task + comments
    use_effect(move || {
        let key = (*refresh_sig.read(), *project_refresh.read());
        let tid = tid_sig.read().clone();
        // A confirmed deletion or loss of access ends this editing session.
        // Later project events must not bring the cached form back.
        if *unavailable.peek() {
            return;
        }
        spawn(async move {
            // Only show the loading spinner for the *initial* fetch (when we
            // don't have a task yet). Background refreshes triggered by
            // refresh_key bumps (e.g. SSE TaskChanged from another device or
            // tab) keep the form mounted so user-edited fields like the
            // Status / Priority selects don't lose their value to a brief
            // unmount-remount cycle that resets the select to its first
            // option.
            let initial_load = task.peek().is_none();
            if initial_load {
                loading.set(true);
            }
            error.set(None);

            let (task_res, comments_res) =
                futures::join!(use_tasks::get_task(&tid), use_tasks::list_comments(&tid),);

            let stale = || {
                *unavailable.peek()
                    || key != (*refresh_sig.peek(), *project_refresh.peek())
                    || tid != *tid_sig.peek()
            };
            if stale() {
                return;
            }
            match task_res {
                Ok(Some(t)) => {
                    let subs = if t.subtask_count > 0 {
                        use_tasks::list_subtasks(&t.project_id, &t.id).await.ok()
                    } else {
                        Some(Vec::new())
                    };
                    let labels = use_tasks::list_labels(&t.project_id).await;
                    let mut metadata: HashMap<String, FileResponse> = HashMap::new();
                    for fid in &t.attachments {
                        if let Ok(f) = use_files::get_file(fid).await {
                            metadata.insert(fid.clone(), f);
                        }
                    }
                    let project = use_tasks::get_project(&t.project_id).await;
                    if stale() {
                        return;
                    }
                    if let Some(subs) = subs {
                        subtasks.set(subs);
                    }
                    if let Ok(ls) = labels {
                        available_labels.set(ls);
                    }
                    attachment_files.set(metadata);
                    // A failed refresh isn't a demotion. Keep the last known
                    // permission and drafts until a fresh response arrives.
                    match project {
                        Ok(p) => {
                            let user_id = auth_state.peek().user.as_ref().map(|u| u.id.clone());
                            let editable = matches!(
                                user_id.and_then(|id| permission_in(&p, &id)),
                                Some(ProjectPermission::Editor | ProjectPermission::Admin)
                            );
                            can_edit.set(editable);
                            if !editable {
                                editing_recurrence.set(false);
                            }
                            members.set(p.members);
                            refresh_error.set(None);
                        }
                        Err(e) => refresh_error.set(Some(refresh_failed(&e))),
                    }
                    task.set(Some(t));
                }
                Ok(None) => {
                    on_unavailable.call(());
                    return;
                }
                // Replacing the panel would throw away what is being typed.
                Err(e) if task.peek().as_ref().is_some_and(|t| t.id == tid) => {
                    refresh_error.set(Some(refresh_failed(&e)))
                }
                Err(e) => error.set(Some(e)),
            }
            if let Ok(c) = comments_res {
                comments.set(c);
            }

            if initial_load {
                loading.set(false);
            }
        });
    });

    let save = use_callback(move |req: UpdateTaskRequest| {
        let tid = tid_sig.peek().clone();
        spawn(async move {
            match use_tasks::update_task(&tid, &req).await {
                Ok(updated) => {
                    if *unavailable.peek() || updated.id != *tid_sig.peek() {
                        return;
                    }
                    task.set(Some(updated));
                    action_error.set(None);
                    on_updated.call(());
                }
                Err(e) => action_error.set(Some(e)),
            }
        });
    });

    let post_comment = use_callback(move |()| {
        let body = new_comment.peek().trim().to_string();
        if body.is_empty() || *sending_comment.peek() {
            return;
        }
        let tid = tid_sig.peek().clone();
        sending_comment.set(true);
        spawn(async move {
            let result = use_tasks::create_comment(&tid, &body).await;
            if tid != *tid_sig.peek() {
                return;
            }
            sending_comment.set(false);
            match result {
                Ok(c) => {
                    new_comment.set(String::new());
                    action_error.set(None);
                    let known = comments.peek().iter().any(|known| known.id == c.id);
                    if !*unavailable.peek() && !known {
                        comments.write().push(c);
                    }
                }
                Err(e) => action_error.set(Some(e)),
            }
        });
    });

    if unavailable() {
        let drafts = [
            ("Title", TextField::Title, title_draft),
            ("Status note", TextField::Note, note_draft),
            ("Description", TextField::Description, description_draft),
        ];
        return rsx! {
            div { class: "fixed inset-0 bg-black/30 z-40", onclick: move |_| on_close.call(()) }
            div {
                class: "fixed top-0 right-0 h-full w-[28rem] max-w-full bg-base-100 shadow-xl z-50 p-6 overflow-y-auto",
                style: "padding-top: calc(1.5rem + env(safe-area-inset-top)); padding-bottom: calc(1.5rem + env(safe-area-inset-bottom))",
                div { class: "alert alert-error", "This task was deleted, or you no longer have access to it." }
                for (label, field, mut draft) in drafts {
                    if let Some(text) = draft.read().as_ref().and_then(|d| d.changed_text(field)) {
                        LostText { key: "{label}", label, text, on_discard: move |_| draft.set(None) }
                    }
                }
                if !new_subtask_title.read().trim().is_empty() {
                    LostText { label: "Subtask title", text: new_subtask_title(), on_discard: move |_| new_subtask_title.set(String::new()) }
                }
                if !new_comment.read().trim().is_empty() {
                    LostText { label: "Comment", text: new_comment(), on_discard: move |_| new_comment.set(String::new()) }
                }
                if editing_comment_id.read().is_some() {
                    LostText { label: "Edited comment", text: comment_edit_draft(), on_discard: move |_| editing_comment_id.set(None) }
                }
                button { class: "btn btn-sm mt-4", onclick: move |_| on_close.call(()), "Close" }
            }
        };
    }

    if *loading.read() {
        return rsx! {
            div { class: "fixed inset-0 bg-black/30 z-40" }
            div { class: "fixed top-0 right-0 h-full w-[28rem] max-w-full bg-base-100 shadow-xl z-50 flex items-center justify-center",
                style: "padding-top: env(safe-area-inset-top); padding-bottom: env(safe-area-inset-bottom)",
                span { class: "loading loading-spinner loading-lg" }
            }
        };
    }

    if let Some(err) = error.read().as_ref() {
        return rsx! {
            div { class: "fixed inset-0 bg-black/30 z-40",
                onclick: move |_| on_close.call(()),
            }
            div { class: "fixed top-0 right-0 h-full w-[28rem] max-w-full bg-base-100 shadow-xl z-50 px-6",
                style: "padding-top: calc(1.5rem + env(safe-area-inset-top)); padding-bottom: calc(1.5rem + env(safe-area-inset-bottom))",
                div { class: "alert alert-error", "{err}" }
            }
        };
    }

    let t = match task.read().as_ref() {
        Some(t) => t.clone(),
        None => return rsx! {},
    };

    let current_status_str = match &t.status {
        TaskStatus::Todo => "todo",
        TaskStatus::InProgress => "in_progress",
        TaskStatus::Blocked => "blocked",
        TaskStatus::Done => "done",
        TaskStatus::Cancelled => "cancelled",
    };

    let current_priority_str = match &t.priority {
        TaskPriority::High => "high",
        TaskPriority::Medium => "medium",
        TaskPriority::Low => "low",
    };

    let status_options: [(TaskStatus, &str); 5] = [
        (TaskStatus::Todo, "Backlog"),
        (TaskStatus::InProgress, "In Progress"),
        (TaskStatus::Blocked, "Blocked"),
        (TaskStatus::Done, "Done"),
        (TaskStatus::Cancelled, "Cancelled"),
    ];

    let priority_options: [(TaskPriority, &str); 3] = [
        (TaskPriority::High, "High"),
        (TaskPriority::Medium, "Medium"),
        (TaskPriority::Low, "Low"),
    ];

    let tid_status = task_id.clone();
    let tid_subtask = task_id.clone();

    let current_assignee_id = t.assignee_id.clone().unwrap_or_default();
    let assignee_options: Vec<(String, String)> = members
        .read()
        .iter()
        .map(|m| (m.user_id.clone(), m.username.clone()))
        .collect();

    rsx! {
        // Backdrop
        div {
            class: "fixed inset-0 bg-black/30 z-40",
            onclick: move |_| on_close.call(()),
        }

        // Panel — extra bottom padding so the last item clears the Android nav bar.
        div {
            class: "fixed top-0 right-0 h-full w-[28rem] max-w-full bg-base-100 shadow-xl z-50 flex flex-col overflow-y-auto",
            style: "padding-bottom: env(safe-area-inset-bottom)",

            // Header — extra top padding so the title clears the Android status bar.
            div {
                class: "flex items-start justify-between px-4 pb-4 border-b border-base-300",
                style: "padding-top: calc(1rem + env(safe-area-inset-top))",
                div { class: "flex-1 mr-2",
                    TaskText { key: "{t.id}", field: TextField::Title, task, draft: title_draft, on_unavailable, can_edit: can_edit(), on_updated }
                }
                button {
                    class: "btn btn-ghost btn-sm btn-circle",
                    onclick: move |_| on_close.call(()),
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
                        path { d: "M18 6 6 18" }
                        path { d: "m6 6 12 12" }
                    }
                }
            }

            // Body
            div { class: "p-4 flex flex-col gap-4",

                ErrorBanner { error: action_error }
                ErrorBanner { error: refresh_error }
                if !can_edit() {
                    p { class: "text-sm text-base-content/60", "You can view this task and comment on it." }
                }

                fieldset { class: "contents", disabled: !can_edit(),
                // Status + Priority row
                div { class: "grid grid-cols-2 gap-3",
                    div {
                        label { class: "label", span { class: "label-text text-xs font-semibold uppercase", "Status" } }
                        select {
                            class: "select select-bordered select-sm w-full",
                            onchange: move |e| {
                                let val = e.value();
                                let s = match val.as_str() {
                                    "todo" => TaskStatus::Todo,
                                    "in_progress" => TaskStatus::InProgress,
                                    "blocked" => TaskStatus::Blocked,
                                    "done" => TaskStatus::Done,
                                    "cancelled" => TaskStatus::Cancelled,
                                    _ => return,
                                };
                                let tid = tid_status.clone();
                                spawn(async move {
                                    let req = UpdateTaskStatusRequest::new(s);
                                    match use_tasks::update_task_status(&tid, &req).await {
                                        Ok(updated) => {
                                            if *unavailable.peek() || updated.id != *tid_sig.peek() { return; }
                                            task.set(Some(updated));
                                            action_error.set(None);
                                            on_updated.call(());
                                        }
                                        Err(e) => action_error.set(Some(e)),
                                    }
                                });
                            },
                            for (status, slabel) in status_options.iter() {
                                {
                                    let val = match status {
                                        TaskStatus::Todo => "todo",
                                        TaskStatus::InProgress => "in_progress",
                                        TaskStatus::Blocked => "blocked",
                                        TaskStatus::Done => "done",
                                        TaskStatus::Cancelled => "cancelled",
                                    };
                                    let is_selected = val == current_status_str;
                                    rsx! {
                                        option {
                                            value: "{val}",
                                            selected: is_selected,
                                            "{slabel}"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    div {
                        label { class: "label", span { class: "label-text text-xs font-semibold uppercase", "Priority" } }
                        select {
                            class: "select select-bordered select-sm w-full",
                            onchange: move |e| {
                                let val = e.value();
                                let p = match val.as_str() {
                                    "high" => TaskPriority::High,
                                    "medium" => TaskPriority::Medium,
                                    "low" => TaskPriority::Low,
                                    _ => return,
                                };
                                save.call(UpdateTaskRequest {
                                    priority: Some(p),
                                    ..Default::default()
                                });
                            },
                            for (priority, plabel) in priority_options.iter() {
                                {
                                    let val = match priority {
                                        TaskPriority::High => "high",
                                        TaskPriority::Medium => "medium",
                                        TaskPriority::Low => "low",
                                    };
                                    let is_selected = val == current_priority_str;
                                    rsx! {
                                        option {
                                            value: "{val}",
                                            selected: is_selected,
                                            "{plabel}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Assignee
                div {
                    label { class: "label", span { class: "label-text text-xs font-semibold uppercase", "Assignee" } }
                    select {
                        class: "select select-bordered select-sm w-full",
                        onchange: move |e| {
                            // An empty string clears the assignee.
                            save.call(UpdateTaskRequest {
                                assignee_id: Some(e.value()),
                                ..Default::default()
                            });
                        },
                        option {
                            value: "",
                            selected: current_assignee_id.is_empty(),
                            "Unassigned"
                        }
                        for (uid, uname) in assignee_options.iter() {
                            {
                                let uid = uid.clone();
                                let uname = uname.clone();
                                let is_selected = uid == current_assignee_id;
                                rsx! {
                                    option {
                                        value: "{uid}",
                                        selected: is_selected,
                                        "{uname}"
                                    }
                                }
                            }
                        }
                    }
                }

                }

                // Status note
                div {
                    label { class: "label", span { class: "label-text text-xs font-semibold uppercase", "Status Note" } }
                    TaskText { key: "{t.id}", field: TextField::Note, task, draft: note_draft, on_unavailable, can_edit: can_edit(), on_updated }
                }

                fieldset { class: "contents", disabled: !can_edit(),
                // Due date
                div {
                    label { class: "label", span { class: "label-text text-xs font-semibold uppercase", "Due Date" } }
                    input {
                        class: "input input-bordered input-sm w-full",
                        r#type: "date",
                        value: "{t.due_date.as_deref().unwrap_or(\"\").get(..10).unwrap_or(\"\")}",
                        onchange: move |e| {
                            save.call(UpdateTaskRequest {
                                due_date: Some(e.value()),
                                ..Default::default()
                            });
                        },
                    }
                }

                // Recurrence
                div {
                    label { class: "label", span { class: "label-text text-xs font-semibold uppercase", "Repeat" } }
                    if *editing_recurrence.read() {
                        {
                            let rule_type = rec_type();
                            let is_type = |name: &str| rule_type == name;
                            rsx! {
                                div { class: "flex flex-col gap-2 p-3 bg-base-200 rounded-box",
                                    select {
                                        class: "select select-bordered select-sm w-full",
                                        onchange: move |e| rec_type.set(e.value()),
                                        option { value: "none", selected: is_type("none"), "None" }
                                        option { value: "daily", selected: is_type("daily"), "Daily" }
                                        option { value: "weekly", selected: is_type("weekly"), "Weekly" }
                                        option { value: "monthly", selected: is_type("monthly"), "Monthly (by date)" }
                                        option { value: "monthly_by_weekday", selected: is_type("monthly_by_weekday"), "Monthly (by weekday)" }
                                        option { value: "yearly", selected: is_type("yearly"), "Yearly" }
                                        option { value: "custom", selected: is_type("custom"), "Custom interval" }
                                    }

                                    // Weekly day picker
                                    if rec_type() == "weekly" {
                                        div { class: "flex gap-1 flex-wrap",
                                            {
                                                let days_labels = [("Mon",0u8),("Tue",1),("Wed",2),("Thu",3),("Fri",4),("Sat",5),("Sun",6)];
                                                rsx! {
                                                    for (label, num) in days_labels {
                                                        {
                                                            let selected = rec_weekly_days().contains(&num);
                                                            rsx! {
                                                                button {
                                                                    class: if selected { "btn btn-xs btn-primary" } else { "btn btn-xs btn-outline" },
                                                                    onclick: move |_| {
                                                                        let mut d = rec_weekly_days.write();
                                                                        if d.contains(&num) { d.retain(|&x| x != num); }
                                                                        else { d.push(num); d.sort(); }
                                                                    },
                                                                    "{label}"
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    // Monthly day picker
                                    if rec_type() == "monthly" {
                                        div { class: "flex items-center gap-2",
                                            span { class: "text-sm", "Day of month:" }
                                            input {
                                                class: "input input-bordered input-sm w-20",
                                                r#type: "number",
                                                min: "1",
                                                max: "31",
                                                value: "{rec_monthly_day}",
                                                onchange: move |e| {
                                                    if let Ok(v) = e.value().parse::<u8>() {
                                                        rec_monthly_day.set(v.clamp(1, 31));
                                                    }
                                                },
                                            }
                                        }
                                    }

                                    // Monthly by-weekday picker (e.g. "first Saturday")
                                    if rec_type() == "monthly_by_weekday" {
                                        div { class: "flex items-center gap-2 flex-wrap",
                                            span { class: "text-sm", "Every" }
                                            select {
                                                class: "select select-bordered select-sm",
                                                onchange: move |e| {
                                                    let v = match e.value().as_str() {
                                                        "first" => NthWeek::First,
                                                        "second" => NthWeek::Second,
                                                        "third" => NthWeek::Third,
                                                        "fourth" => NthWeek::Fourth,
                                                        "last" => NthWeek::Last,
                                                        _ => NthWeek::First,
                                                    };
                                                    rec_monthly_nth.set(v);
                                                },
                                                {
                                                    let cur = *rec_monthly_nth.read();
                                                    rsx! {
                                                        option { value: "first",  selected: matches!(cur, NthWeek::First),  "first" }
                                                        option { value: "second", selected: matches!(cur, NthWeek::Second), "second" }
                                                        option { value: "third",  selected: matches!(cur, NthWeek::Third),  "third" }
                                                        option { value: "fourth", selected: matches!(cur, NthWeek::Fourth), "fourth" }
                                                        option { value: "last",   selected: matches!(cur, NthWeek::Last),   "last" }
                                                    }
                                                }
                                            }
                                            select {
                                                class: "select select-bordered select-sm",
                                                onchange: move |e| {
                                                    if let Ok(v) = e.value().parse::<u8>() {
                                                        rec_monthly_weekday.set(v.min(6));
                                                    }
                                                },
                                                {
                                                    let cur = *rec_monthly_weekday.read();
                                                    rsx! {
                                                        option { value: "0", selected: cur == 0, "Monday" }
                                                        option { value: "1", selected: cur == 1, "Tuesday" }
                                                        option { value: "2", selected: cur == 2, "Wednesday" }
                                                        option { value: "3", selected: cur == 3, "Thursday" }
                                                        option { value: "4", selected: cur == 4, "Friday" }
                                                        option { value: "5", selected: cur == 5, "Saturday" }
                                                        option { value: "6", selected: cur == 6, "Sunday" }
                                                    }
                                                }
                                            }
                                            span { class: "text-sm", "of the month" }
                                        }
                                    }

                                    // Yearly picker
                                    if rec_type() == "yearly" {
                                        div { class: "flex items-center gap-2",
                                            select {
                                                class: "select select-bordered select-sm",
                                                onchange: move |e| {
                                                    if let Ok(v) = e.value().parse::<u8>() {
                                                        rec_yearly_month.set(v);
                                                    }
                                                },
                                                option { value: "1", selected: rec_yearly_month() == 1, "Jan" }
                                                option { value: "2", selected: rec_yearly_month() == 2, "Feb" }
                                                option { value: "3", selected: rec_yearly_month() == 3, "Mar" }
                                                option { value: "4", selected: rec_yearly_month() == 4, "Apr" }
                                                option { value: "5", selected: rec_yearly_month() == 5, "May" }
                                                option { value: "6", selected: rec_yearly_month() == 6, "Jun" }
                                                option { value: "7", selected: rec_yearly_month() == 7, "Jul" }
                                                option { value: "8", selected: rec_yearly_month() == 8, "Aug" }
                                                option { value: "9", selected: rec_yearly_month() == 9, "Sep" }
                                                option { value: "10", selected: rec_yearly_month() == 10, "Oct" }
                                                option { value: "11", selected: rec_yearly_month() == 11, "Nov" }
                                                option { value: "12", selected: rec_yearly_month() == 12, "Dec" }
                                            }
                                            input {
                                                class: "input input-bordered input-sm w-16",
                                                r#type: "number",
                                                min: "1",
                                                max: "31",
                                                value: "{rec_yearly_day}",
                                                onchange: move |e| {
                                                    if let Ok(v) = e.value().parse::<u8>() {
                                                        rec_yearly_day.set(v.clamp(1, 31));
                                                    }
                                                },
                                            }
                                        }
                                    }

                                    // Custom interval
                                    if rec_type() == "custom" {
                                        div { class: "flex items-center gap-2",
                                            span { class: "text-sm", "Every" }
                                            input {
                                                class: "input input-bordered input-sm w-20",
                                                r#type: "number",
                                                min: "1",
                                                value: "{rec_custom_days}",
                                                onchange: move |e| {
                                                    if let Ok(v) = e.value().parse::<u32>() {
                                                        rec_custom_days.set(v.max(1));
                                                    }
                                                },
                                            }
                                            span { class: "text-sm", "days" }
                                        }
                                    }

                                    div { class: "flex gap-2 mt-2",
                                        button {
                                            class: "btn btn-primary btn-sm",
                                            onclick: move |_| {
                                                let rule = match rec_type().as_str() {
                                                    "daily" => Some(RecurrenceRule::Daily),
                                                    "weekly" => {
                                                        Some(RecurrenceRule::Weekly { days: rec_weekly_days() })
                                                    }
                                                    "monthly" => Some(RecurrenceRule::Monthly { day_of_month: rec_monthly_day() }),
                                                    "monthly_by_weekday" => Some(RecurrenceRule::MonthlyByWeekday {
                                                        nth: rec_monthly_nth(),
                                                        weekday: rec_monthly_weekday(),
                                                    }),
                                                    "yearly" => Some(RecurrenceRule::Yearly { month: rec_yearly_month(), day: rec_yearly_day() }),
                                                    "custom" => Some(RecurrenceRule::Custom { interval_days: rec_custom_days() }),
                                                    _ => None,
                                                };
                                                editing_recurrence.set(false);
                                                save.call(UpdateTaskRequest {
                                                    clear_recurrence: rule.is_none(),
                                                    recurrence_rule: rule,
                                                    ..Default::default()
                                                });
                                            },
                                            "Save"
                                        }
                                        button {
                                            class: "btn btn-ghost btn-sm",
                                            onclick: move |_| editing_recurrence.set(false),
                                            "Cancel"
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        {
                            let has_rule = t.recurrence_rule.is_some();
                            let display = t.recurrence_rule.as_ref().map(format_recurrence).unwrap_or_else(|| "None".to_string());
                            rsx! {
                                button {
                                    class: "btn btn-ghost btn-sm justify-start font-normal",
                                    onclick: move |_| {
                                        // Initialize picker from current value
                                        if let Some(ref t) = *task.read() {
                                            match &t.recurrence_rule {
                                                Some(RecurrenceRule::Daily) => rec_type.set("daily".to_string()),
                                                Some(RecurrenceRule::Weekly { days }) => {
                                                    rec_type.set("weekly".to_string());
                                                    rec_weekly_days.set(days.clone());
                                                }
                                                Some(RecurrenceRule::Monthly { day_of_month }) => {
                                                    rec_type.set("monthly".to_string());
                                                    rec_monthly_day.set(*day_of_month);
                                                }
                                                Some(RecurrenceRule::MonthlyByWeekday { nth, weekday }) => {
                                                    rec_type.set("monthly_by_weekday".to_string());
                                                    rec_monthly_nth.set(*nth);
                                                    rec_monthly_weekday.set(*weekday);
                                                }
                                                Some(RecurrenceRule::Yearly { month, day }) => {
                                                    rec_type.set("yearly".to_string());
                                                    rec_yearly_month.set(*month);
                                                    rec_yearly_day.set(*day);
                                                }
                                                Some(RecurrenceRule::Custom { interval_days }) => {
                                                    rec_type.set("custom".to_string());
                                                    rec_custom_days.set(*interval_days);
                                                }
                                                None => rec_type.set("none".to_string()),
                                            }
                                        }
                                        editing_recurrence.set(true);
                                    },
                                    if has_rule {
                                        span { class: "text-primary", "🔄 {display}" }
                                    } else {
                                        span { class: "text-base-content/40", "{display}" }
                                    }
                                }
                            }
                        }
                    }
                }

                // Labels (chip-input + picker)
                {
                    let current_labels = t.labels.clone();
                    let project_id = t.project_id.clone();
                    let filter_text = label_picker_filter.read().trim().to_string();
                    let filter = filter_text.to_lowercase();
                    let exact_match_exists = available_labels
                        .read()
                        .iter()
                        .any(|l| l.name.to_lowercase() == filter);

                    rsx! {
                        div {
                            label { class: "label", span { class: "label-text text-xs font-semibold uppercase", "Labels" } }

                            // Selected chips + add button
                            div { class: "flex flex-wrap items-center gap-1",
                                for lbl in current_labels.iter() {
                                    {
                                        let lbl_str = lbl.clone();
                                        let lbl_for_remove = lbl.clone();
                                        let color = label_color_for(&available_labels.read(), &lbl_str).to_string();
                                        let labels_for_remove = current_labels.clone();
                                        rsx! {
                                            span {
                                                key: "{lbl_str}",
                                                class: "inline-flex items-center gap-1 px-2 py-0.5 rounded text-xs font-medium text-white",
                                                style: "background: {color};",
                                                "{lbl_str}"
                                                button {
                                                    class: "opacity-70 hover:opacity-100 leading-none",
                                                    title: "Remove",
                                                    onclick: move |_| {
                                                        let new_labels: Vec<String> = labels_for_remove
                                                            .iter()
                                                            .filter(|l| **l != lbl_for_remove)
                                                            .cloned()
                                                            .collect();
                                                        save.call(UpdateTaskRequest {
                                                            labels: Some(new_labels),
                                                            ..Default::default()
                                                        });
                                                    },
                                                    "×"
                                                }
                                            }
                                        }
                                    }
                                }

                                button {
                                    class: "btn btn-ghost btn-xs",
                                    onclick: move |_| {
                                        let next = !*label_picker_open.peek();
                                        label_picker_open.set(next);
                                        if next {
                                            label_picker_filter.set(String::new());
                                        }
                                    },
                                    if *label_picker_open.read() { "Close" } else { "+ Add label" }
                                }
                            }

                            // Picker dropdown
                            if *label_picker_open.read() {
                                div { class: "mt-2 p-2 bg-base-200 rounded-box space-y-2",
                                    input {
                                        class: "input input-bordered input-sm w-full",
                                        r#type: "text",
                                        placeholder: "Type to filter or create...",
                                        value: "{label_picker_filter}",
                                        oninput: move |e| label_picker_filter.set(e.value()),
                                    }

                                    // Existing labels list (filtered)
                                    div { class: "max-h-48 overflow-y-auto space-y-1",
                                        {
                                            let filter_lower = label_picker_filter.read().to_lowercase();
                                            let avail_filtered: Vec<TaskLabelResponse> = available_labels
                                                .read()
                                                .iter()
                                                .filter(|l| {
                                                    filter_lower.is_empty()
                                                        || l.name.to_lowercase().contains(&filter_lower)
                                                })
                                                .cloned()
                                                .collect();

                                            rsx! {
                                                for label in avail_filtered.iter() {
                                                    {
                                                        let l_name = label.name.clone();
                                                        let l_color = label.color.clone();
                                                        let l_id = label.id.clone();
                                                        let is_selected = current_labels.contains(&l_name);
                                                        let labels_for_toggle = current_labels.clone();
                                                        let l_name_toggle = l_name.clone();

                                                        rsx! {
                                                            button {
                                                                key: "{l_id}",
                                                                class: "w-full flex items-center gap-2 px-2 py-1 rounded hover:bg-base-300 text-left",
                                                                onclick: move |_| {
                                                                    let mut new_labels: Vec<String> = labels_for_toggle.clone();
                                                                    if is_selected {
                                                                        new_labels.retain(|l| *l != l_name_toggle);
                                                                    } else {
                                                                        new_labels.push(l_name_toggle.clone());
                                                                    }
                                                                    save.call(UpdateTaskRequest {
                                                                        labels: Some(new_labels),
                                                                        ..Default::default()
                                                                    });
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

                                    // Create new label inline
                                    if !filter.is_empty() && !exact_match_exists {
                                        div { class: "border-t border-base-300 pt-2",
                                            div { class: "flex gap-1 mb-1",
                                                for color in LABEL_PALETTE.iter() {
                                                    {
                                                        let c = color.to_string();
                                                        let c2 = c.clone();
                                                        let selected = *label_picker_color.read() == c;
                                                        rsx! {
                                                            button {
                                                                key: "{c}",
                                                                class: if selected {
                                                                    "w-4 h-4 rounded-full ring-2 ring-offset-1 ring-base-content"
                                                                } else {
                                                                    "w-4 h-4 rounded-full hover:ring-2 hover:ring-offset-1 hover:ring-base-content/40"
                                                                },
                                                                style: "background: {c};",
                                                                onclick: move |_| label_picker_color.set(c2.clone()),
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            button {
                                                class: "btn btn-primary btn-xs w-full",
                                                onclick: move |_| {
                                                    let pid = project_id.clone();
                                                    let name = label_picker_filter.peek().trim().to_string();
                                                    if name.is_empty() { return; }
                                                    let color = label_picker_color.peek().clone();
                                                    let mut existing = current_labels.clone();
                                                    spawn(async move {
                                                        let req = CreateTaskLabelRequest {
                                                            name: name.clone(),
                                                            color: color.clone(),
                                                        };
                                                        match use_tasks::create_label(&pid, &req).await {
                                                            Ok(label) => {
                                                                let known = available_labels.peek().iter().any(|l| l.id == label.id);
                                                                if !known {
                                                                    available_labels.write().push(label);
                                                                }
                                                                existing.push(name);
                                                                save.call(UpdateTaskRequest {
                                                                    labels: Some(existing),
                                                                    ..Default::default()
                                                                });
                                                                label_picker_filter.set(String::new());
                                                            }
                                                            Err(e) => action_error.set(Some(e)),
                                                        }
                                                    });
                                                },
                                                {format!("+ Create \"{}\"", filter_text)}
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                div { class: "divider my-0" }

                }

                // Description
                div {
                    label { class: "label", span { class: "label-text text-xs font-semibold uppercase", "Description" } }
                    TaskText { key: "{t.id}", field: TextField::Description, task, draft: description_draft, on_unavailable, can_edit: can_edit(), on_updated }
                }

                div { class: "divider my-0" }

                fieldset { class: "contents", disabled: !can_edit(),
                // Subtasks
                div {
                    div { class: "flex items-center justify-between",
                        label { class: "label", span { class: "label-text text-xs font-semibold uppercase", "Subtasks" } }
                        button {
                            class: "btn btn-ghost btn-xs",
                            onclick: move |_| adding_subtask.set(true),
                            "+ Add"
                        }
                    }

                    div { class: "flex flex-col gap-1",
                        for sub in subtasks.read().iter() {
                            {
                                let sub_id = sub.id.clone();
                                let sub_id_promote = sub_id.clone();
                                let sub_done = sub.status == TaskStatus::Done;
                                let sub_title = sub.title.clone();
                                rsx! {
                                    div { class: "flex items-center gap-2 py-1 group",
                                        input {
                                            class: "checkbox checkbox-sm",
                                            r#type: "checkbox",
                                            checked: sub_done,
                                            onclick: move |e| {
                                                // The answer decides: a repeating subtask is open again at once.
                                                e.prevent_default();
                                                let sid = sub_id.clone();
                                                let new_s = if sub_done { TaskStatus::Todo } else { TaskStatus::Done };
                                                spawn(async move {
                                                    let req = UpdateTaskStatusRequest::new(new_s);
                                                    match use_tasks::update_task_status(&sid, &req).await {
                                                        Ok(updated) => {
                                                            let mut sw = subtasks.write();
                                                            if let Some(s) = sw.iter_mut().find(|s| s.id == updated.id) {
                                                                *s = updated;
                                                            }
                                                            drop(sw);
                                                            action_error.set(None);
                                                            on_updated.call(());
                                                        }
                                                        Err(e) => action_error.set(Some(e)),
                                                    }
                                                });
                                            },
                                        }
                                        span {
                                            class: if sub_done { "flex-1 text-sm line-through text-base-content/50" } else { "flex-1 text-sm" },
                                            "{sub_title}"
                                        }
                                        button {
                                            class: "btn btn-ghost btn-xs lg:opacity-0 lg:group-hover:opacity-100 focus:opacity-100",
                                            title: "Promote to top-level task",
                                            onclick: move |_| {
                                                let sid = sub_id_promote.clone();
                                                spawn(async move {
                                                    if let Err(e) = use_tasks::promote_subtask(&sid).await {
                                                        action_error.set(Some(e));
                                                    } else {
                                                        subtasks.write().retain(|s| s.id != sid);
                                                        if let Some(t) = task.write().as_mut() {
                                                            if t.subtask_count > 0 {
                                                                t.subtask_count -= 1;
                                                            }
                                                        }
                                                        on_updated.call(());
                                                    }
                                                });
                                            },
                                            "Promote"
                                        }
                                    }
                                }
                            }
                        }

                        if *adding_subtask.read() {
                            div { class: "flex items-center gap-2 py-1",
                                input {
                                    class: "input input-bordered input-sm flex-1",
                                    r#type: "text",
                                    placeholder: "Subtask title...",
                                    autofocus: true,
                                    readonly: saving_subtask(),
                                    value: "{new_subtask_title}",
                                    oninput: move |e| new_subtask_title.set(e.value()),
                                    onkeydown: move |e: KeyboardEvent| {
                                        if *saving_subtask.peek() { return; }
                                        if e.key() == Key::Enter && !e.is_auto_repeating() {
                                            let title = new_subtask_title.peek().trim().to_string();
                                            if title.is_empty() {
                                                adding_subtask.set(false);
                                                return;
                                            }
                                            let tid = tid_subtask.clone();
                                            saving_subtask.set(true);
                                            spawn(async move {
                                                let req = CreateTaskRequest {
                                                    title,
                                                    parent_task_id: Some(tid.clone()),
                                                    section_id: None,
                                                    description: None,
                                                    status: None,
                                                    priority: None,
                                                    assignee_id: None,
                                                    labels: None,
                                                    due_date: None,
                                                    recurrence_rule: None,
                                                    position: None,
                                                };
                                                let result = use_tasks::create_subtask(&tid, &req).await;
                                                if tid != *tid_sig.peek() { return; }
                                                saving_subtask.set(false);
                                                match result {
                                                    Ok(sub) => {
                                                        new_subtask_title.set(String::new());
                                                        adding_subtask.set(false);
                                                        if *unavailable.peek() { return; }
                                                        action_error.set(None);
                                                        let known = subtasks.peek().iter().any(|s| s.id == sub.id);
                                                        if !known {
                                                            subtasks.write().push(sub);
                                                            if let Some(t) = task.write().as_mut() {
                                                                t.subtask_count += 1;
                                                            }
                                                        }
                                                        on_updated.call(());
                                                    }
                                                    Err(e) => action_error.set(Some(e)),
                                                }
                                            });
                                        } else if e.key() == Key::Escape {
                                            adding_subtask.set(false);
                                            new_subtask_title.set(String::new());
                                        }
                                    },
                                }
                            }
                        }

                        if subtasks.read().is_empty() && !*adding_subtask.read() {
                            p { class: "text-sm text-base-content/40 py-2", "No subtasks" }
                        }
                    }
                }

                // Attachments
                {
                    let tid_attach = task_id.clone();
                    let attached_ids: Vec<String> = task
                        .read()
                        .as_ref()
                        .map(|t| t.attachments.clone())
                        .unwrap_or_default();
                    rsx! {
                        div {
                            div { class: "flex items-center justify-between",
                                label { class: "label",
                                    span { class: "label-text text-xs font-semibold uppercase",
                                        "Attachments"
                                    }
                                }
                                button {
                                    class: "btn btn-ghost btn-xs",
                                    onclick: move |_| show_attach_picker.set(true),
                                    "+ Attach"
                                }
                            }
                            div { class: "flex flex-wrap gap-1",
                                if attached_ids.is_empty() {
                                    p { class: "text-sm text-base-content/40 py-2", "No attachments" }
                                } else {
                                    for fid in attached_ids.iter().cloned() {
                                        {
                                            let fid_chip = fid.clone();
                                            let fid_open = fid.clone();
                                            let fid_detach = fid.clone();
                                            let tid_d = tid_attach.clone();
                                            let mut open_file = open_file.clone();
                                            let name = attachment_files
                                                .read()
                                                .get(&fid)
                                                .map(|f| f.name.clone())
                                                // Files stay private to whoever attached them.
                                                .unwrap_or_else(|| "A file you cannot open".to_string());
                                            rsx! {
                                                div {
                                                    key: "{fid_chip}",
                                                    class: "badge badge-outline gap-1 py-3",
                                                    span {
                                                        class: "text-xs cursor-pointer hover:underline",
                                                        title: "Open file",
                                                        onclick: move |_| {
                                                            let cache = attachment_files.read();
                                                            let Some(f) = cache.get(&fid_open).cloned()
                                                            else {
                                                                return;
                                                            };
                                                            // Lightbox carousel for images: the
                                                            // task's other attached images, in
                                                            // attachment order.
                                                            let attached_ids = task
                                                                .read()
                                                                .as_ref()
                                                                .map(|t| t.attachments.clone())
                                                                .unwrap_or_default();
                                                            let images: Vec<FileResponse> = attached_ids
                                                                .iter()
                                                                .filter_map(|id| cache.get(id).cloned())
                                                                .filter(|fi| fi.mime_type.starts_with("image/"))
                                                                .collect();
                                                            drop(cache);
                                                            open_file(f, images);
                                                        },
                                                        "{name}"
                                                    }
                                                    button {
                                                        class: "btn btn-ghost btn-xs btn-circle text-error",
                                                        title: "Detach",
                                                        onclick: move |_| {
                                                            let tid = tid_d.clone();
                                                            let fid = fid_detach.clone();
                                                            spawn(async move {
                                                                if use_tasks::detach_file(&tid, &fid)
                                                                    .await
                                                                    .is_ok()
                                                                {
                                                                    if let Some(t) =
                                                                        task.write().as_mut()
                                                                    {
                                                                        t.attachments
                                                                            .retain(|x| x != &fid);
                                                                    }
                                                                    attachment_files.write().remove(&fid);
                                                                    on_updated.call(());
                                                                }
                                                            });
                                                        },
                                                        "×"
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

                // Completion history (recurring tasks only — empty Vec
                // for non-recurring, in which case we render nothing).
                if !t.completion_history.is_empty() {
                    {
                        let history = t.completion_history.clone();
                        let task_id_for_clear = t.id.clone();
                        rsx! {
                            div { class: "divider my-0" }
                            div {
                                div { class: "flex items-center justify-between",
                                    label { class: "label",
                                        span { class: "label-text text-xs font-semibold uppercase",
                                            "Completion history"
                                        }
                                    }
                                    button {
                                        class: "btn btn-ghost btn-xs text-error/60 hover:text-error",
                                        title: "Clear all recorded completions",
                                        onclick: move |_| {
                                            let tid = task_id_for_clear.clone();
                                            spawn(async move {
                                                if use_tasks::clear_completion_history(&tid).await.is_ok() {
                                                    if let Some(t) = task.write().as_mut() {
                                                        t.completion_history.clear();
                                                    }
                                                    on_updated.call(());
                                                }
                                            });
                                        },
                                        "Clear"
                                    }
                                }
                                ul { class: "text-sm text-base-content/70 list-disc pl-5",
                                    // Newest first — server pushes newest to the end.
                                    for ts in history.iter().rev() {
                                        li { class: "py-0.5",
                                            {ts.get(..10).unwrap_or(ts.as_str())}
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                }

                div { class: "divider my-0" }

                // Comments
                div {
                    label { class: "label", span { class: "label-text text-xs font-semibold uppercase", "Comments" } }

                    div { class: "flex flex-col gap-3",
                        for comment in comments.read().iter() {
                            {
                                let cid = comment.id.clone();
                                let cid_edit = cid.clone();
                                let cid_save = cid.clone();
                                let cid_delete = cid.clone();
                                let cid_confirm = cid.clone();
                                let body = comment.body.clone();
                                let body_for_edit = body.clone();
                                let author_username = comment.author_username.clone();
                                let created_at = comment.created_at.clone();
                                let edited = is_edited(comment);
                                let is_mine = current_user_id.as_deref() == Some(comment.author_id.as_str());
                                let is_editing = editing_comment_id.read().as_deref() == Some(cid.as_str());
                                let is_pending_delete =
                                    confirm_delete_comment_id.read().as_deref() == Some(cid.as_str());
                                rsx! {
                                    div { class: "bg-base-200 rounded-lg p-3",
                                        div { class: "flex items-center gap-2 mb-1",
                                            div { class: "avatar placeholder",
                                                div { class: "bg-neutral text-neutral-content w-5 h-5 rounded-full",
                                                    span { class: "text-[10px]",
                                                        {author_username.chars().next().unwrap_or('?').to_uppercase().to_string()}
                                                    }
                                                }
                                            }
                                            span { class: "text-xs font-semibold", "{author_username}" }
                                            span { class: "text-xs text-base-content/50",
                                                {created_at.get(..10).unwrap_or(&created_at).to_string()}
                                            }
                                            if edited {
                                                span { class: "text-xs text-base-content/40 italic", "(edited)" }
                                            }
                                            if is_mine && !is_editing && !is_pending_delete && !saving_comment() {
                                                div { class: "ml-auto flex gap-1",
                                                    button {
                                                        class: "btn btn-ghost btn-xs",
                                                        onclick: move |_| {
                                                            comment_edit_draft.set(body_for_edit.clone());
                                                            editing_comment_id.set(Some(cid_edit.clone()));
                                                        },
                                                        "Edit"
                                                    }
                                                    button {
                                                        class: "btn btn-ghost btn-xs text-error",
                                                        onclick: move |_| {
                                                            confirm_delete_comment_id
                                                                .set(Some(cid_confirm.clone()));
                                                        },
                                                        "Delete"
                                                    }
                                                }
                                            }
                                        }

                                        if is_editing {
                                            textarea {
                                                class: "textarea textarea-bordered textarea-sm w-full text-sm",
                                                rows: 3,
                                                disabled: saving_comment(),
                                                value: "{comment_edit_draft}",
                                                oninput: move |e| comment_edit_draft.set(e.value()),
                                            }
                                            div { class: "flex gap-2 mt-2 justify-end",
                                                button {
                                                    disabled: saving_comment(),
                                                    class: "btn btn-ghost btn-xs",
                                                    onclick: move |_| {
                                                        editing_comment_id.set(None);
                                                        comment_edit_draft.set(String::new());
                                                    },
                                                    "Cancel"
                                                }
                                                button {
                                                    disabled: saving_comment(),
                                                    class: "btn btn-primary btn-xs",
                                                    onclick: move |_| {
                                                        let cid = cid_save.clone();
                                                        let new_body =
                                                            comment_edit_draft.peek().trim().to_string();
                                                        if new_body.is_empty() || *saving_comment.peek() {
                                                            return;
                                                        }
                                                        saving_comment.set(true);
                                                        let tid = tid_sig.peek().clone();
                                                        spawn(async move {
                                                            let result = use_tasks::update_comment(&cid, &new_body).await;
                                                            if tid != *tid_sig.peek() { return; }
                                                            saving_comment.set(false);
                                                            match result {
                                                                Ok(updated) => {
                                                                    editing_comment_id.set(None);
                                                                    comment_edit_draft.set(String::new());
                                                                    action_error.set(None);
                                                                    let mut cw = comments.write();
                                                                    if let Some(c) = cw.iter_mut().find(|c| c.id == updated.id) {
                                                                        *c = updated;
                                                                    }
                                                                }
                                                                Err(e) => action_error.set(Some(e)),
                                                            }
                                                        });
                                                    },
                                                    "Save"
                                                }
                                            }
                                        } else {
                                            p { class: "text-sm whitespace-pre-wrap", "{body}" }
                                            if is_pending_delete {
                                                div { class: "flex gap-2 mt-2 items-center",
                                                    span { class: "text-xs text-error", "Delete this comment?" }
                                                    button {
                                                        class: "btn btn-error btn-xs",
                                                        onclick: move |_| {
                                                            let cid = cid_delete.clone();
                                                            confirm_delete_comment_id.set(None);
                                                            spawn(async move {
                                                                match use_tasks::delete_comment(&cid).await {
                                                                    Ok(()) => comments.write().retain(|c| c.id != cid),
                                                                    Err(e) => action_error.set(Some(e)),
                                                                }
                                                            });
                                                        },
                                                        "Confirm"
                                                    }
                                                    button {
                                                        class: "btn btn-ghost btn-xs",
                                                        onclick: move |_| {
                                                            confirm_delete_comment_id.set(None);
                                                        },
                                                        "Cancel"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        if comments.read().is_empty() {
                            p { class: "text-sm text-base-content/40 py-2", "No comments yet" }
                        }

                        // Add comment
                        div { class: "flex gap-2",
                            input {
                                class: "input input-bordered input-sm flex-1",
                                r#type: "text",
                                placeholder: "Write a comment...",
                                // A disabled field would lose the focus.
                                readonly: sending_comment(),
                                value: "{new_comment}",
                                oninput: move |e| new_comment.set(e.value()),
                                onkeydown: move |e: KeyboardEvent| {
                                    if e.key() == Key::Enter && !e.is_auto_repeating() {
                                        post_comment.call(());
                                    }
                                },
                            }
                            button {
                                class: "btn btn-primary btn-sm",
                                disabled: sending_comment(),
                                onclick: move |_| post_comment.call(()),
                                "Send"
                            }
                        }
                    }

                    // Delete task
                    if can_edit() {
                    div { class: "divider" }
                    {
                        let tid_del = task_id.clone();
                        rsx! {
                            if *confirm_delete.read() {
                                div { class: "flex items-center gap-2",
                                    span { class: "text-sm text-error", "Delete this task?" }
                                    button {
                                        class: "btn btn-error btn-sm",
                                        onclick: move |_| {
                                            let tid = tid_del.clone();
                                            spawn(async move {
                                                match use_tasks::delete_task(&tid).await {
                                                    Ok(()) => {
                                                        on_deleted.call(tid);
                                                        on_close.call(());
                                                    }
                                                    Err(e) => action_error.set(Some(e)),
                                                }
                                            });
                                        },
                                        "Delete"
                                    }
                                    button {
                                        class: "btn btn-ghost btn-sm",
                                        onclick: move |_| confirm_delete.set(false),
                                        "Cancel"
                                    }
                                }
                            } else {
                                button {
                                    class: "btn btn-ghost btn-sm text-error",
                                    onclick: move |_| confirm_delete.set(true),
                                    "Delete task"
                                }
                                }
                                }
                                }
                                }
                }
            }
        }

        FileOpenViewer { target: viewer_target }

        if *show_attach_picker.read() {
            {
                let tid_picker = task_id.clone();
                let already_attached: Vec<String> = task
                    .read()
                    .as_ref()
                    .map(|t| t.attachments.clone())
                    .unwrap_or_default();
                rsx! {
                    TaskFilePicker {
                        task_id: tid_picker,
                        already_attached,
                        on_attach: move |file: FileResponse| {
                            let fid = file.id.clone();
                            if let Some(t) = task.write().as_mut() {
                                if !t.attachments.contains(&fid) {
                                    t.attachments.push(fid.clone());
                                }
                            }
                            attachment_files.write().insert(fid, file);
                            on_updated.call(());
                        },
                        on_detach: move |fid: String| {
                            if let Some(t) = task.write().as_mut() {
                                t.attachments.retain(|x| x != &fid);
                            }
                            attachment_files.write().remove(&fid);
                            on_updated.call(());
                        },
                        on_close: move |_| show_attach_picker.set(false),
                    }
                }
            }
        }
    }
}

// ── File picker for task attachments ─────────────────────────────────────────

#[component]
fn TaskFilePicker(
    task_id: String,
    already_attached: Vec<String>,
    on_attach: EventHandler<FileResponse>,
    on_detach: EventHandler<String>,
    on_close: EventHandler<()>,
) -> Element {
    let mut current_parent: Signal<Option<String>> = use_signal(|| None);
    let mut folders: Signal<Vec<FolderResponse>> = use_signal(Vec::new);
    let mut files: Signal<Vec<FileResponse>> = use_signal(Vec::new);
    let mut breadcrumb: Signal<Vec<FolderResponse>> = use_signal(Vec::new);
    let mut loading = use_signal(|| false);
    let mut busy_id: Signal<Option<String>> = use_signal(|| None);
    let mut attached: Signal<Vec<String>> = use_signal(|| already_attached.clone());

    use_effect(move || {
        let parent = current_parent();
        spawn(async move {
            loading.set(true);
            if let Ok(flds) = use_files::list_folders(parent.as_deref()).await {
                folders.set(flds);
            }
            if let Ok(fls) = use_files::list_files(parent.as_deref()).await {
                files.set(fls);
            }
            match &parent {
                Some(pid) => {
                    if let Ok(crumbs) = use_files::get_breadcrumb(pid).await {
                        breadcrumb.set(crumbs);
                    }
                }
                None => breadcrumb.set(Vec::new()),
            }
            loading.set(false);
        });
    });

    rsx! {
        div { class: "modal modal-open",
            div {
                class: "modal-box max-w-md",
                onclick: move |e| e.stop_propagation(),

                h3 { class: "font-bold text-lg mb-3", "Attach Files" }

                // Breadcrumb
                div { class: "text-sm breadcrumbs px-0 mb-1",
                    ul {
                        li {
                            a {
                                class: "cursor-pointer",
                                onclick: move |_| current_parent.set(None),
                                "Files"
                            }
                        }
                        for folder in breadcrumb() {
                            {
                                let id = folder.id.clone();
                                rsx! {
                                    li {
                                        a {
                                            class: "cursor-pointer",
                                            onclick: move |_| current_parent.set(Some(id.clone())),
                                            "{folder.name}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                div { class: "min-h-40 border border-base-300 rounded-box overflow-y-auto max-h-72",
                    if loading() {
                        div { class: "flex justify-center items-center h-28",
                            span { class: "loading loading-spinner loading-md" }
                        }
                    } else if folders().is_empty() && files().is_empty() {
                        div { class: "flex justify-center items-center h-28 text-base-content/40 text-sm",
                            "Empty folder"
                        }
                    } else {
                        ul { class: "menu menu-sm p-1",
                            for folder in folders() {
                                {
                                    let id = folder.id.clone();
                                    rsx! {
                                        li {
                                            a {
                                                onclick: move |_| current_parent.set(Some(id.clone())),
                                                span { "{folder.name}" }
                                                span { class: "ml-auto opacity-40 text-xs", "›" }
                                            }
                                        }
                                    }
                                }
                            }
                            for file in files() {
                                {
                                    let fid = file.id.clone();
                                    let fid_busy = fid.clone();
                                    let file_clone = file.clone();
                                    let is_attached = attached.read().contains(&fid);
                                    let is_busy = busy_id.read().as_deref() == Some(fid.as_str());
                                    let tid = task_id.clone();
                                    rsx! {
                                        li {
                                            a {
                                                class: if is_attached { "active" } else { "" },
                                                onclick: move |_| {
                                                    if is_busy {
                                                        return;
                                                    }
                                                    busy_id.set(Some(fid_busy.clone()));
                                                    let tid = tid.clone();
                                                    let fid = fid.clone();
                                                    let file = file_clone.clone();
                                                    spawn(async move {
                                                        if is_attached {
                                                            if use_tasks::detach_file(&tid, &fid)
                                                                .await
                                                                .is_ok()
                                                            {
                                                                attached.write().retain(|x| x != &fid);
                                                                on_detach.call(fid);
                                                            }
                                                        } else {
                                                            if use_tasks::attach_files(&tid, &[&fid])
                                                                .await
                                                                .is_ok()
                                                            {
                                                                attached.write().push(fid.clone());
                                                                on_attach.call(file);
                                                            }
                                                        }
                                                        busy_id.set(None);
                                                    });
                                                },
                                                span { class: "font-medium", "{file.name}" }
                                                if is_busy {
                                                    span { class: "ml-auto loading loading-spinner loading-xs" }
                                                } else if is_attached {
                                                    span { class: "ml-auto badge badge-xs badge-primary",
                                                        "Attached"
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

                div { class: "modal-action",
                    button {
                        class: "btn",
                        onclick: move |_| on_close.call(()),
                        "Done"
                    }
                }
            }
            div { class: "modal-backdrop", onclick: move |_| on_close.call(()) }
        }
    }
}
