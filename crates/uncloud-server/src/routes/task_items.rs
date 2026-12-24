use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use bson::doc;
use chrono::{Datelike, NaiveDate, Utc};
use mongodb::bson::oid::ObjectId;
use serde::Deserialize;

use crate::error::{AppError, Result};
use crate::middleware::AuthUser;
use crate::models::{
    File, NthWeek, ProjectPermission, RecurrenceRule, Task, TaskComment, TaskProject, TaskSection,
    TaskStatus, User,
};
use crate::AppState;
use uncloud_common::{
    AttachFilesRequest, CreateTaskCommentRequest, CreateTaskRequest, ReorderTasksRequest,
    TaskCommentResponse, TaskPriority as ApiTaskPriority, TaskResponse, TaskScheduleResponse,
    TaskStatus as ApiTaskStatus, UpdateTaskCommentRequest, UpdateTaskRequest,
    UpdateTaskStatusRequest,
};

const MAX_INTERVAL_DAYS: u32 = 3650;

// ── Helpers ─────────────────────────────────────────────────────────────────

async fn get_project_permission(
    state: &AppState,
    project_id: ObjectId,
    user_id: ObjectId,
) -> Result<(TaskProject, ProjectPermission)> {
    let coll = state.db.collection::<TaskProject>("task_projects");
    let project = coll
        .find_one(doc! { "_id": project_id })
        .await?
        .ok_or(AppError::NotFound("Project".into()))?;
    if project.owner_id == user_id {
        return Ok((project, ProjectPermission::Admin));
    }
    let perm = project
        .members
        .iter()
        .find(|m| m.user_id == user_id)
        .map(|m| m.permission.clone())
        .ok_or(AppError::Forbidden("Not a member of this project".into()))?;
    Ok((project, perm))
}

fn require_editor(perm: &ProjectPermission) -> Result<()> {
    match perm {
        ProjectPermission::Editor | ProjectPermission::Admin => Ok(()),
        ProjectPermission::Viewer => Err(AppError::Forbidden("Editor permission required".into())),
    }
}

async fn verify_task_access(
    state: &AppState,
    task_id: ObjectId,
    user_id: ObjectId,
) -> Result<(Task, TaskProject, ProjectPermission)> {
    let task_coll = state.db.collection::<Task>("tasks");
    let task = task_coll
        .find_one(doc! { "_id": task_id })
        .await?
        .ok_or(AppError::NotFound("Task".into()))?;
    let (project, perm) = get_project_permission(state, task.project_id, user_id).await?;
    Ok((task, project, perm))
}

fn status_to_model(s: &ApiTaskStatus) -> TaskStatus {
    match s {
        ApiTaskStatus::Todo => TaskStatus::Todo,
        ApiTaskStatus::InProgress => TaskStatus::InProgress,
        ApiTaskStatus::Blocked => TaskStatus::Blocked,
        ApiTaskStatus::Done => TaskStatus::Done,
        ApiTaskStatus::Cancelled => TaskStatus::Cancelled,
    }
}

fn status_to_api(s: &TaskStatus) -> ApiTaskStatus {
    match s {
        TaskStatus::Todo => ApiTaskStatus::Todo,
        TaskStatus::InProgress => ApiTaskStatus::InProgress,
        TaskStatus::Blocked => ApiTaskStatus::Blocked,
        TaskStatus::Done => ApiTaskStatus::Done,
        TaskStatus::Cancelled => ApiTaskStatus::Cancelled,
    }
}

fn priority_to_api(p: &Option<crate::models::TaskPriority>) -> ApiTaskPriority {
    match p {
        Some(crate::models::TaskPriority::High) => ApiTaskPriority::High,
        Some(crate::models::TaskPriority::Medium) => ApiTaskPriority::Medium,
        Some(crate::models::TaskPriority::Low) | None => ApiTaskPriority::Low,
    }
}

fn nth_to_api(n: NthWeek) -> uncloud_common::NthWeek {
    match n {
        NthWeek::First => uncloud_common::NthWeek::First,
        NthWeek::Second => uncloud_common::NthWeek::Second,
        NthWeek::Third => uncloud_common::NthWeek::Third,
        NthWeek::Fourth => uncloud_common::NthWeek::Fourth,
        NthWeek::Last => uncloud_common::NthWeek::Last,
    }
}

fn nth_from_api(n: uncloud_common::NthWeek) -> NthWeek {
    match n {
        uncloud_common::NthWeek::First => NthWeek::First,
        uncloud_common::NthWeek::Second => NthWeek::Second,
        uncloud_common::NthWeek::Third => NthWeek::Third,
        uncloud_common::NthWeek::Fourth => NthWeek::Fourth,
        uncloud_common::NthWeek::Last => NthWeek::Last,
    }
}

fn recurrence_to_api(r: &Option<RecurrenceRule>) -> Option<uncloud_common::RecurrenceRule> {
    r.as_ref().map(|rule| match rule {
        RecurrenceRule::Daily => uncloud_common::RecurrenceRule::Daily,
        RecurrenceRule::Weekly { days } => {
            uncloud_common::RecurrenceRule::Weekly { days: days.clone() }
        }
        RecurrenceRule::Monthly { day_of_month } => uncloud_common::RecurrenceRule::Monthly {
            day_of_month: *day_of_month,
        },
        RecurrenceRule::MonthlyByWeekday { nth, weekday } => {
            uncloud_common::RecurrenceRule::MonthlyByWeekday {
                nth: nth_to_api(*nth),
                weekday: *weekday,
            }
        }
        RecurrenceRule::Yearly { month, day } => uncloud_common::RecurrenceRule::Yearly {
            month: *month,
            day: *day,
        },
        RecurrenceRule::Custom { interval_days } => uncloud_common::RecurrenceRule::Custom {
            interval_days: *interval_days,
        },
    })
}

fn recurrence_from_api(r: &Option<uncloud_common::RecurrenceRule>) -> Option<RecurrenceRule> {
    r.as_ref().map(|rule| match rule {
        uncloud_common::RecurrenceRule::Daily => RecurrenceRule::Daily,
        uncloud_common::RecurrenceRule::Weekly { days } => {
            RecurrenceRule::Weekly { days: days.clone() }
        }
        uncloud_common::RecurrenceRule::Monthly { day_of_month } => RecurrenceRule::Monthly {
            day_of_month: *day_of_month,
        },
        uncloud_common::RecurrenceRule::MonthlyByWeekday { nth, weekday } => {
            RecurrenceRule::MonthlyByWeekday {
                nth: nth_from_api(*nth),
                weekday: *weekday,
            }
        }
        uncloud_common::RecurrenceRule::Yearly { month, day } => RecurrenceRule::Yearly {
            month: *month,
            day: *day,
        },
        uncloud_common::RecurrenceRule::Custom { interval_days } => RecurrenceRule::Custom {
            interval_days: *interval_days,
        },
    })
}

fn task_to_response(
    task: &Task,
    subtask_count: u32,
    subtask_done_count: u32,
    comment_count: u32,
) -> TaskResponse {
    TaskResponse {
        id: task.id.to_hex(),
        project_id: task.project_id.to_hex(),
        project_name: None,
        section_id: task.section_id.map(|id| id.to_hex()),
        parent_task_id: task.parent_task_id.map(|id| id.to_hex()),
        title: task.title.clone(),
        description: task.description.clone(),
        status: status_to_api(&task.status),
        status_note: task.status_note.clone(),
        priority: priority_to_api(&task.priority),
        assignee_id: task.assignee_id.map(|id| id.to_hex()),
        assignee_username: None,
        labels: task.labels.clone(),
        due_date: task.due_date.map(|d| d.format("%Y-%m-%d").to_string()),
        recurrence_rule: recurrence_to_api(&task.recurrence_rule),
        position: task.position,
        attachments: task.attachments.iter().map(|id| id.to_hex()).collect(),
        subtask_count,
        subtask_done_count,
        comment_count,
        created_by: task.created_by.to_hex(),
        created_at: task.created_at.to_rfc3339(),
        updated_at: task.updated_at.to_rfc3339(),
        completed_at: task.completed_at.map(|dt| dt.to_rfc3339()),
        completion_history: task
            .completion_history
            .iter()
            .map(|dt| dt.to_rfc3339())
            .collect(),
    }
}

fn comment_to_response(comment: &TaskComment, username: &str) -> TaskCommentResponse {
    TaskCommentResponse {
        id: comment.id.to_hex(),
        task_id: comment.task_id.to_hex(),
        author_id: comment.author_id.to_hex(),
        author_username: username.to_string(),
        body: comment.body.clone(),
        created_at: comment.created_at.to_rfc3339(),
        updated_at: comment
            .updated_at
            .map(|dt| dt.to_rfc3339())
            .unwrap_or_default(),
    }
}

fn validate_recurrence(rule: &uncloud_common::RecurrenceRule) -> Result<()> {
    use uncloud_common::RecurrenceRule as Rule;
    let valid = match rule {
        Rule::Daily => true,
        Rule::Weekly { days } => days.iter().all(|d| *d < 7),
        Rule::Monthly { day_of_month } => (1..=31).contains(day_of_month),
        Rule::MonthlyByWeekday { weekday, .. } => *weekday < 7,
        // A leap year, so that 29 February is allowed.
        Rule::Yearly { month, day } => {
            NaiveDate::from_ymd_opt(2024, *month as u32, *day as u32).is_some()
        }
        Rule::Custom { interval_days } => (1..=MAX_INTERVAL_DAYS).contains(interval_days),
    };
    if valid {
        Ok(())
    } else {
        Err(AppError::BadRequest("Invalid repeat rule".into()))
    }
}

/// The date a repeating task moves to when it is completed on `today`. Dates
/// that have already gone by are skipped, so that a task nobody ticked off for
/// a while is not overdue again right away.
fn next_due_date(rule: &RecurrenceRule, due: Option<NaiveDate>, today: NaiveDate) -> NaiveDate {
    let mut next = following_occurrence(rule, due.unwrap_or(today));
    while next <= today {
        next = following_occurrence(rule, next);
    }
    next
}

/// Always later than `current`.
fn following_occurrence(rule: &RecurrenceRule, current: NaiveDate) -> NaiveDate {
    let days = |n: i64| current + chrono::Duration::days(n);
    match rule {
        RecurrenceRule::Daily => days(1),
        RecurrenceRule::Weekly { days: weekdays } => {
            let today = current.weekday().num_days_from_monday() as i64;
            weekdays
                .iter()
                .filter(|d| **d < 7)
                .map(|d| match *d as i64 - today {
                    ahead if ahead > 0 => ahead,
                    behind => behind + 7,
                })
                .min()
                .map_or_else(|| days(7), days)
        }
        RecurrenceRule::Monthly { day_of_month } => {
            let (year, month) = following_month(current);
            clamped_date(year, month, *day_of_month as u32)
        }
        RecurrenceRule::MonthlyByWeekday { nth, weekday } => {
            let (year, month) = following_month(current);
            nth_weekday_of_month(year, month, nth, *weekday).unwrap_or_else(|| days(30))
        }
        RecurrenceRule::Yearly { month, day } => {
            let month = (*month as u32).clamp(1, 12);
            let this_year = clamped_date(current.year(), month, *day as u32);
            if this_year > current {
                this_year
            } else {
                clamped_date(current.year() + 1, month, *day as u32)
            }
        }
        RecurrenceRule::Custom { interval_days } => {
            days((*interval_days).clamp(1, MAX_INTERVAL_DAYS) as i64)
        }
    }
}

fn following_month(date: NaiveDate) -> (i32, u32) {
    match date.month() {
        12 => (date.year() + 1, 1),
        month => (date.year(), month + 1),
    }
}

/// `month` has to be valid; a day past its end becomes the last one.
fn clamped_date(year: i32, month: u32, day: u32) -> NaiveDate {
    let day = day.clamp(1, last_day_of_month(year, month));
    NaiveDate::from_ymd_opt(year, month, day).expect("day clamped to the month")
}

/// The caller's local date. Time zones are at most a day away from UTC, so
/// anything else is a wrong clock.
fn caller_today(today: Option<&str>) -> Result<NaiveDate> {
    let utc = Utc::now().date_naive();
    Ok(match today {
        Some(date) => {
            let date = parse_date(date)?;
            if (date - utc).num_days().abs() <= 1 {
                date
            } else {
                utc
            }
        }
        None => utc,
    })
}

fn last_day_of_month(year: i32, month: u32) -> u32 {
    if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)
    }
    .map(|d| d.pred_opt().unwrap().day())
    .unwrap_or(28)
}

/// Map our 0=Mon..6=Sun encoding to chrono's `Weekday`.
fn weekday_from_index(i: u8) -> Option<chrono::Weekday> {
    use chrono::Weekday::*;
    match i {
        0 => Some(Mon),
        1 => Some(Tue),
        2 => Some(Wed),
        3 => Some(Thu),
        4 => Some(Fri),
        5 => Some(Sat),
        6 => Some(Sun),
        _ => None,
    }
}

/// Resolve "1st/2nd/.../last <weekday> of <year>-<month>" to a concrete date.
/// Every month has at least four of every weekday (28 days = 4*7), so
/// First/Second/Third/Fourth always succeed; Last walks back from month-end.
fn nth_weekday_of_month(year: i32, month: u32, nth: &NthWeek, weekday: u8) -> Option<NaiveDate> {
    let target = weekday_from_index(weekday)?;
    match nth {
        NthWeek::Last => {
            let last = last_day_of_month(year, month);
            let last_date = NaiveDate::from_ymd_opt(year, month, last)?;
            let offset = (last_date.weekday().num_days_from_monday() as i32
                - target.num_days_from_monday() as i32)
                .rem_euclid(7) as u32;
            NaiveDate::from_ymd_opt(year, month, last - offset)
        }
        _ => {
            let n: u32 = match nth {
                NthWeek::First => 0,
                NthWeek::Second => 1,
                NthWeek::Third => 2,
                NthWeek::Fourth => 3,
                NthWeek::Last => unreachable!(),
            };
            let first = NaiveDate::from_ymd_opt(year, month, 1)?;
            let offset = (target.num_days_from_monday() as i32
                - first.weekday().num_days_from_monday() as i32)
                .rem_euclid(7) as u32;
            NaiveDate::from_ymd_opt(year, month, 1 + offset + n * 7)
        }
    }
}

/// Count subtasks and done-subtasks for a set of parent task IDs.
/// Returns a map of parent_id -> (total, done).
async fn count_subtasks_for(
    state: &AppState,
    parent_ids: &[ObjectId],
) -> Result<HashMap<ObjectId, (u32, u32)>> {
    let mut result: HashMap<ObjectId, (u32, u32)> = HashMap::new();
    if parent_ids.is_empty() {
        return Ok(result);
    }
    let bson_ids: Vec<bson::Bson> = parent_ids
        .iter()
        .map(|id| bson::Bson::ObjectId(*id))
        .collect();
    let task_coll = state.db.collection::<Task>("tasks");
    let mut cursor = task_coll
        .find(doc! { "parent_task_id": { "$in": &bson_ids } })
        .await?;
    while cursor.advance().await? {
        let sub: Task = cursor.deserialize_current()?;
        if let Some(pid) = sub.parent_task_id {
            let entry = result.entry(pid).or_insert((0, 0));
            entry.0 += 1;
            if sub.status == TaskStatus::Done {
                entry.1 += 1;
            }
        }
    }
    Ok(result)
}

/// Count comments for a set of task IDs.
async fn count_comments_for(
    state: &AppState,
    task_ids: &[ObjectId],
) -> Result<HashMap<ObjectId, u32>> {
    let mut result: HashMap<ObjectId, u32> = HashMap::new();
    if task_ids.is_empty() {
        return Ok(result);
    }
    let bson_ids: Vec<bson::Bson> = task_ids
        .iter()
        .map(|id| bson::Bson::ObjectId(*id))
        .collect();
    let coll = state.db.collection::<TaskComment>("task_comments");
    let mut cursor = coll.find(doc! { "task_id": { "$in": &bson_ids } }).await?;
    while cursor.advance().await? {
        let c: TaskComment = cursor.deserialize_current()?;
        *result.entry(c.task_id).or_insert(0) += 1;
    }
    Ok(result)
}

async fn usernames_for(
    state: &AppState,
    user_ids: impl Iterator<Item = ObjectId>,
) -> Result<HashMap<ObjectId, String>> {
    let ids: Vec<ObjectId> = user_ids.collect::<HashSet<_>>().into_iter().collect();
    let mut names = HashMap::new();
    if ids.is_empty() {
        return Ok(names);
    }
    let coll = state.db.collection::<User>("users");
    let mut cursor = coll.find(doc! { "_id": { "$in": ids } }).await?;
    while cursor.advance().await? {
        let user: User = cursor.deserialize_current()?;
        names.insert(user.id, user.username);
    }
    Ok(names)
}

/// Responses with subtask and comment counts and the assignee's name.
async fn task_responses(state: &AppState, tasks: &[Task]) -> Result<Vec<TaskResponse>> {
    let ids: Vec<ObjectId> = tasks.iter().map(|t| t.id).collect();
    let subtasks = count_subtasks_for(state, &ids).await?;
    let comments = count_comments_for(state, &ids).await?;
    let names = usernames_for(state, tasks.iter().filter_map(|t| t.assignee_id)).await?;

    Ok(tasks
        .iter()
        .map(|task| {
            let (total, done) = subtasks.get(&task.id).copied().unwrap_or((0, 0));
            let comment_count = comments.get(&task.id).copied().unwrap_or(0);
            let mut response = task_to_response(task, total, done, comment_count);
            response.assignee_username = task.assignee_id.map(|id| {
                names
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| "unknown".to_string())
            });
            response
        })
        .collect())
}

async fn task_response(state: &AppState, task: &Task) -> Result<TaskResponse> {
    let mut responses = task_responses(state, std::slice::from_ref(task)).await?;
    Ok(responses.remove(0))
}

/// Parse a date from a "YYYY-MM-DD" string.
fn parse_date(s: &str) -> Result<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .ok()
        .filter(|date| (1900..=9999).contains(&date.year()))
        .ok_or_else(|| AppError::BadRequest("Invalid date format, expected YYYY-MM-DD".into()))
}

fn parse_assignee(project: &TaskProject, id: &str) -> Result<ObjectId> {
    let id =
        ObjectId::parse_str(id).map_err(|_| AppError::BadRequest("Invalid assignee_id".into()))?;
    if project.owner_id == id || project.members.iter().any(|m| m.user_id == id) {
        Ok(id)
    } else {
        Err(AppError::BadRequest(
            "Tasks can only be assigned to members of the project".into(),
        ))
    }
}

async fn parse_section(state: &AppState, project_id: ObjectId, id: &str) -> Result<ObjectId> {
    let id =
        ObjectId::parse_str(id).map_err(|_| AppError::BadRequest("Invalid section_id".into()))?;
    state
        .db
        .collection::<TaskSection>("task_sections")
        .find_one(doc! { "_id": id, "project_id": project_id })
        .await?
        .map(|section| section.id)
        .ok_or_else(|| AppError::BadRequest("The section is not part of this project".into()))
}

// ── Query params ────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct ListTasksQuery {
    pub status: Option<String>,
    pub section_id: Option<String>,
    pub assignee_id: Option<String>,
    pub parent_task_id: Option<String>,
    /// When true, return all tasks including subtasks (no parent_task_id filter).
    pub include_subtasks: Option<bool>,
}

// ── Task handlers ───────────────────────────────────────────────────────────

/// `GET /projects/{id}/tasks`
pub async fn list_tasks(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(project_id): Path<String>,
    Query(query): Query<ListTasksQuery>,
) -> Result<Json<Vec<TaskResponse>>> {
    let project_oid =
        ObjectId::parse_str(&project_id).map_err(|_| AppError::BadRequest("Invalid ID".into()))?;
    let (_project, _perm) = get_project_permission(&state, project_oid, user.id).await?;

    let mut filter = doc! { "project_id": project_oid };

    if let Some(ref status) = query.status {
        filter.insert("status", status.as_str());
    }
    if let Some(ref section_id) = query.section_id {
        let oid = ObjectId::parse_str(section_id)
            .map_err(|_| AppError::BadRequest("Invalid section_id".into()))?;
        filter.insert("section_id", oid);
    }
    if let Some(ref assignee_id) = query.assignee_id {
        let oid = ObjectId::parse_str(assignee_id)
            .map_err(|_| AppError::BadRequest("Invalid assignee_id".into()))?;
        filter.insert("assignee_id", oid);
    }
    if let Some(ref parent_task_id) = query.parent_task_id {
        let oid = ObjectId::parse_str(parent_task_id)
            .map_err(|_| AppError::BadRequest("Invalid parent_task_id".into()))?;
        filter.insert("parent_task_id", oid);
    } else if query.include_subtasks != Some(true) {
        // By default, only return top-level tasks (no parent)
        filter.insert("parent_task_id", bson::Bson::Null);
    }

    let task_coll = state.db.collection::<Task>("tasks");
    let options = mongodb::options::FindOptions::builder()
        .sort(doc! { "position": 1 })
        .build();
    let mut cursor = task_coll.find(filter).with_options(options).await?;

    let mut tasks: Vec<Task> = Vec::new();
    while cursor.advance().await? {
        tasks.push(cursor.deserialize_current()?);
    }

    Ok(Json(task_responses(&state, &tasks).await?))
}

/// `POST /projects/{id}/tasks`
pub async fn create_task(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(project_id): Path<String>,
    Json(body): Json<CreateTaskRequest>,
) -> Result<(StatusCode, Json<TaskResponse>)> {
    let project_oid =
        ObjectId::parse_str(&project_id).map_err(|_| AppError::BadRequest("Invalid ID".into()))?;
    let (project, perm) = get_project_permission(&state, project_oid, user.id).await?;
    require_editor(&perm)?;

    let title = body.title.trim().to_string();
    if title.is_empty() {
        return Err(AppError::BadRequest("Task title cannot be empty".into()));
    }

    let section_id = match body.section_id.as_deref() {
        Some(id) => Some(parse_section(&state, project_oid, id).await?),
        None => None,
    };

    let parent_task_id = match body.parent_task_id.as_deref() {
        Some(id) => {
            let id = ObjectId::parse_str(id)
                .map_err(|_| AppError::BadRequest("Invalid parent_task_id".into()))?;
            let parent = state
                .db
                .collection::<Task>("tasks")
                .find_one(doc! { "_id": id, "project_id": project_oid })
                .await?
                .ok_or_else(|| {
                    AppError::BadRequest("The parent task is not part of this project".into())
                })?;
            if parent.parent_task_id.is_some() {
                return Err(AppError::BadRequest(
                    "Cannot create subtask of a subtask (max 1 level nesting)".into(),
                ));
            }
            Some(id)
        }
        None => None,
    };

    let assignee_id = body
        .assignee_id
        .as_deref()
        .map(|id| parse_assignee(&project, id))
        .transpose()?;

    let status = body
        .status
        .as_ref()
        .map(status_to_model)
        .unwrap_or(TaskStatus::Todo);

    let priority = body.priority.as_ref().map(|p| match p {
        ApiTaskPriority::High => crate::models::TaskPriority::High,
        ApiTaskPriority::Medium => crate::models::TaskPriority::Medium,
        ApiTaskPriority::Low => crate::models::TaskPriority::Low,
    });

    let due_date = body.due_date.as_deref().map(parse_date).transpose()?;

    if let Some(rule) = &body.recurrence_rule {
        validate_recurrence(rule)?;
    }
    let recurrence_rule = recurrence_from_api(&body.recurrence_rule);

    // Auto-assign position if not provided
    let position = if let Some(pos) = body.position {
        pos
    } else {
        let task_coll = state.db.collection::<Task>("tasks");
        let mut pos_filter =
            doc! { "project_id": project_oid, "status": bson::to_bson(&status).unwrap() };
        if let Some(sid) = section_id {
            pos_filter.insert("section_id", sid);
        }
        let options = mongodb::options::FindOptions::builder()
            .sort(doc! { "position": -1 })
            .limit(1)
            .build();
        let mut cursor = task_coll.find(pos_filter).with_options(options).await?;
        let max_pos = if cursor.advance().await? {
            let t: Task = cursor.deserialize_current()?;
            t.position
        } else {
            -1
        };
        max_pos + 1
    };

    let now = Utc::now();
    let task = Task {
        id: ObjectId::new(),
        project_id: project_oid,
        section_id,
        parent_task_id,
        title,
        description: body.description.clone(),
        status,
        status_note: None,
        priority,
        assignee_id,
        labels: body.labels.clone().unwrap_or_default(),
        due_date,
        recurrence_rule,
        position,
        attachments: Vec::new(),
        created_by: user.id,
        created_at: now,
        updated_at: now,
        completed_at: None,
        completion_history: Vec::new(),
    };

    let task_coll = state.db.collection::<Task>("tasks");
    task_coll.insert_one(&task).await?;

    state
        .events
        .emit_task_changed(&state.db, task.project_id, Some(task.id))
        .await;

    let response = task_response(&state, &task).await?;
    Ok((StatusCode::CREATED, Json(response)))
}

/// `GET /tasks/{id}`
pub async fn get_task(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
) -> Result<Json<TaskResponse>> {
    let task_id =
        ObjectId::parse_str(&id).map_err(|_| AppError::BadRequest("Invalid ID".into()))?;
    let (task, _project, _perm) = verify_task_access(&state, task_id, user.id).await?;

    Ok(Json(task_response(&state, &task).await?))
}

/// `PUT /tasks/{id}`
pub async fn update_task(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
    Json(body): Json<UpdateTaskRequest>,
) -> Result<Json<TaskResponse>> {
    let task_id =
        ObjectId::parse_str(&id).map_err(|_| AppError::BadRequest("Invalid ID".into()))?;
    let (task, project, perm) = verify_task_access(&state, task_id, user.id).await?;
    require_editor(&perm)?;

    let mut update_doc = doc! {};
    let now = Utc::now();

    if let Some(ref section_id) = body.section_id {
        if section_id.is_empty() {
            update_doc.insert("section_id", bson::Bson::Null);
        } else {
            let oid = parse_section(&state, task.project_id, section_id).await?;
            update_doc.insert("section_id", oid);
        }
    }
    if let Some(ref title) = body.title {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Err(AppError::BadRequest("Task title cannot be empty".into()));
        }
        update_doc.insert("title", trimmed);
    }
    if let Some(ref desc) = body.description {
        update_doc.insert("description", desc);
    }
    if let Some(ref status) = body.status {
        let model_status = status_to_model(status);
        update_doc.insert("status", bson::to_bson(&model_status).unwrap());
        // Handle completed_at transitions
        if model_status == TaskStatus::Done && task.status != TaskStatus::Done {
            update_doc.insert("completed_at", bson::DateTime::from_chrono(now));
        } else if model_status != TaskStatus::Done && task.status == TaskStatus::Done {
            update_doc.insert("completed_at", bson::Bson::Null);
        }
    }
    if let Some(ref status_note) = body.status_note {
        update_doc.insert("status_note", status_note);
    }
    if let Some(ref priority) = body.priority {
        let model_prio = match priority {
            ApiTaskPriority::High => crate::models::TaskPriority::High,
            ApiTaskPriority::Medium => crate::models::TaskPriority::Medium,
            ApiTaskPriority::Low => crate::models::TaskPriority::Low,
        };
        update_doc.insert("priority", bson::to_bson(&model_prio).unwrap());
    }
    if let Some(ref assignee_id) = body.assignee_id {
        if assignee_id.is_empty() {
            update_doc.insert("assignee_id", bson::Bson::Null);
        } else {
            update_doc.insert("assignee_id", parse_assignee(&project, assignee_id)?);
        }
    }
    if let Some(ref labels) = body.labels {
        let bson_labels: Vec<bson::Bson> = labels
            .iter()
            .map(|l| bson::Bson::String(l.clone()))
            .collect();
        update_doc.insert("labels", bson_labels);
    }
    if let Some(ref due_date) = body.due_date {
        if due_date.is_empty() {
            update_doc.insert("due_date", bson::Bson::Null);
        } else {
            let date = parse_date(due_date)?;
            update_doc.insert("due_date", date.format("%Y-%m-%d").to_string());
        }
    }
    if body.clear_recurrence {
        update_doc.insert("recurrence_rule", bson::Bson::Null);
    } else if let Some(ref recurrence) = body.recurrence_rule {
        validate_recurrence(recurrence)?;
        update_doc.insert("recurrence_rule", bson::to_bson(recurrence).unwrap());
    }
    if let Some(pos) = body.position {
        update_doc.insert("position", pos);
    }

    if update_doc.is_empty() {
        return Ok(Json(task_response(&state, &task).await?));
    }

    update_doc.insert("updated_at", bson::DateTime::from_chrono(now));

    // Compare the edited fields in the write itself. An unrelated change
    // (e.g. priority) should not invalidate a pending text edit.
    let mut filter = doc! { "_id": task_id };
    for (field, expected) in [
        ("title", body.expected_title),
        ("description", body.expected_description),
        ("status_note", body.expected_status_note),
    ] {
        if let Some(text) = expected {
            if text.is_empty() && field != "title" {
                filter.insert(field, doc! { "$in": ["", null] });
            } else {
                filter.insert(field, text);
            }
        }
    }
    let task_coll = state.db.collection::<Task>("tasks");
    let result = task_coll
        .update_one(filter, doc! { "$set": update_doc })
        .await?;
    if result.matched_count == 0 {
        return Err(AppError::Conflict("Task text changed before saving".into()));
    }

    // Re-fetch
    let updated = task_coll
        .find_one(doc! { "_id": task_id })
        .await?
        .ok_or(AppError::NotFound("Task".into()))?;

    state
        .events
        .emit_task_changed(&state.db, updated.project_id, Some(task_id))
        .await;

    Ok(Json(task_response(&state, &updated).await?))
}

#[derive(Deserialize)]
pub struct DeleteTaskQuery {
    #[serde(default)]
    done_only: bool,
}

/// `DELETE /tasks/{id}`
pub async fn delete_task(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
    Query(query): Query<DeleteTaskQuery>,
) -> Result<StatusCode> {
    let task_id =
        ObjectId::parse_str(&id).map_err(|_| AppError::BadRequest("Invalid ID".into()))?;
    let (task, _project, perm) = verify_task_access(&state, task_id, user.id).await?;
    require_editor(&perm)?;
    let project_id = task.project_id;

    let task_coll = state.db.collection::<Task>("tasks");
    let comment_coll = state.db.collection::<TaskComment>("task_comments");

    // Find subtask IDs
    let mut subtask_ids: Vec<ObjectId> = Vec::new();
    let mut cursor = task_coll.find(doc! { "parent_task_id": task_id }).await?;
    while cursor.advance().await? {
        let sub: Task = cursor.deserialize_current()?;
        subtask_ids.push(sub.id);
    }

    // Clear may have been confirmed after another member reopened the task.
    // Claim the parent atomically before deleting any comments or subtasks.
    let mut filter = doc! { "_id": task_id };
    if query.done_only {
        filter.insert("status", bson::to_bson(&TaskStatus::Done).unwrap());
    }
    if task_coll.delete_one(filter).await?.deleted_count == 0 {
        return Err(AppError::Conflict(
            "Task changed or was removed before deletion".into(),
        ));
    }

    // Delete comments on this task and its subtasks
    let mut all_task_ids: Vec<bson::Bson> = vec![bson::Bson::ObjectId(task_id)];
    all_task_ids.extend(subtask_ids.iter().map(|id| bson::Bson::ObjectId(*id)));
    comment_coll
        .delete_many(doc! { "task_id": { "$in": &all_task_ids } })
        .await?;

    // Delete subtasks
    if !subtask_ids.is_empty() {
        let bson_sub_ids: Vec<bson::Bson> = subtask_ids
            .iter()
            .map(|id| bson::Bson::ObjectId(*id))
            .collect();
        task_coll
            .delete_many(doc! { "_id": { "$in": &bson_sub_ids } })
            .await?;
    }

    state
        .events
        .emit_task_changed(&state.db, project_id, Some(task_id))
        .await;

    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /tasks/{id}/status`
pub async fn update_task_status(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
    Json(body): Json<UpdateTaskStatusRequest>,
) -> Result<Json<TaskResponse>> {
    let task_id =
        ObjectId::parse_str(&id).map_err(|_| AppError::BadRequest("Invalid ID".into()))?;
    let (task, _project, perm) = verify_task_access(&state, task_id, user.id).await?;
    require_editor(&perm)?;

    let new_status = status_to_model(&body.status);
    let now = Utc::now();
    let task_coll = state.db.collection::<Task>("tasks");

    // A "Done" tick on a recurring task is treated as a completion *event*,
    // not a state change: we log the completion timestamp, advance the due
    // date by one period, and leave the task back at Todo. Subtasks,
    // comments, attachments stay attached to the same doc, and toggling
    // back from Done can't produce a duplicate because no new doc was
    // ever spawned.
    if new_status == TaskStatus::Done && task.recurrence_rule.is_some() {
        let rule = task.recurrence_rule.as_ref().unwrap();
        let next_due = next_due_date(rule, task.due_date, caller_today(body.today.as_deref())?);

        let mut set_doc = doc! {
            "status": bson::to_bson(&TaskStatus::Todo).unwrap(),
            "due_date": next_due.format("%Y-%m-%d").to_string(),
            "updated_at": bson::DateTime::from_chrono(now),
            "completed_at": bson::Bson::Null,
        };
        if let Some(ref note) = body.status_note {
            set_doc.insert("status_note", note);
        }
        task_coll
            .update_one(
                doc! { "_id": task_id },
                doc! {
                    "$set": set_doc,
                    "$push": { "completion_history": bson::DateTime::from_chrono(now) },
                },
            )
            .await?;

        // Also reset every subtask of this recurring task back to Todo.
        // Conceptually this is a fresh occurrence of the parent — keeping
        // the subtasks marked Done from the previous round would defeat
        // the point. We $set across the whole subtree in one update_many
        // to avoid N round-trips.
        task_coll
            .update_many(
                doc! { "parent_task_id": task_id },
                doc! {
                    "$set": {
                        "status": bson::to_bson(&TaskStatus::Todo).unwrap(),
                        "completed_at": bson::Bson::Null,
                        "updated_at": bson::DateTime::from_chrono(now),
                    }
                },
            )
            .await?;
    } else {
        let mut update_doc = doc! {
            "status": bson::to_bson(&new_status).unwrap(),
            "updated_at": bson::DateTime::from_chrono(now),
        };

        if let Some(ref note) = body.status_note {
            update_doc.insert("status_note", note);
        }

        if new_status == TaskStatus::Done && task.status != TaskStatus::Done {
            update_doc.insert("completed_at", bson::DateTime::from_chrono(now));
        } else if new_status != TaskStatus::Done && task.status == TaskStatus::Done {
            update_doc.insert("completed_at", bson::Bson::Null);
        }

        task_coll
            .update_one(doc! { "_id": task_id }, doc! { "$set": &update_doc })
            .await?;
    }

    // Re-fetch
    let updated = task_coll
        .find_one(doc! { "_id": task_id })
        .await?
        .ok_or(AppError::NotFound("Task".into()))?;

    state
        .events
        .emit_task_changed(&state.db, updated.project_id, Some(task_id))
        .await;

    Ok(Json(task_response(&state, &updated).await?))
}

/// `DELETE /tasks/{id}/completion-history`
///
/// Drops the per-task completion log on a recurring task. Used by the
/// "Clear" button next to the history list in the task details panel.
/// Doesn't touch status, due_date, or any other field — purely deletes
/// the recorded timestamps.
pub async fn clear_completion_history(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    let task_id =
        ObjectId::parse_str(&id).map_err(|_| AppError::BadRequest("Invalid ID".into()))?;
    let (task, _project, perm) = verify_task_access(&state, task_id, user.id).await?;
    require_editor(&perm)?;

    let task_coll = state.db.collection::<Task>("tasks");
    let empty: bson::Array = bson::Array::new();
    task_coll
        .update_one(
            doc! { "_id": task_id },
            doc! {
                "$set": {
                    "completion_history": empty,
                    "updated_at": bson::DateTime::from_chrono(Utc::now()),
                }
            },
        )
        .await?;

    state
        .events
        .emit_task_changed(&state.db, task.project_id, Some(task_id))
        .await;

    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /projects/{id}/tasks/reorder`
pub async fn reorder_tasks(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(project_id): Path<String>,
    Json(body): Json<ReorderTasksRequest>,
) -> Result<StatusCode> {
    let project_oid =
        ObjectId::parse_str(&project_id).map_err(|_| AppError::BadRequest("Invalid ID".into()))?;
    let (_project, perm) = get_project_permission(&state, project_oid, user.id).await?;
    require_editor(&perm)?;

    let task_coll = state.db.collection::<Task>("tasks");
    for (i, tid_str) in body.task_ids.iter().enumerate() {
        let tid = ObjectId::parse_str(tid_str)
            .map_err(|_| AppError::BadRequest(format!("Invalid task ID: {}", tid_str)))?;
        task_coll
            .update_one(
                doc! { "_id": tid, "project_id": project_oid },
                doc! { "$set": { "position": i as i32 } },
            )
            .await?;
    }

    state
        .events
        .emit_task_changed(&state.db, project_oid, None)
        .await;

    Ok(StatusCode::NO_CONTENT)
}

/// `POST /tasks/{id}/subtasks`
pub async fn create_subtask(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
    Json(body): Json<CreateTaskRequest>,
) -> Result<(StatusCode, Json<TaskResponse>)> {
    let parent_id =
        ObjectId::parse_str(&id).map_err(|_| AppError::BadRequest("Invalid ID".into()))?;
    let (parent, project, perm) = verify_task_access(&state, parent_id, user.id).await?;
    require_editor(&perm)?;

    // Max 1 level of nesting
    if parent.parent_task_id.is_some() {
        return Err(AppError::BadRequest(
            "Cannot create subtask of a subtask (max 1 level nesting)".into(),
        ));
    }

    let title = body.title.trim().to_string();
    if title.is_empty() {
        return Err(AppError::BadRequest("Task title cannot be empty".into()));
    }

    let assignee_id = body
        .assignee_id
        .as_deref()
        .map(|id| parse_assignee(&project, id))
        .transpose()?;
    if let Some(rule) = &body.recurrence_rule {
        validate_recurrence(rule)?;
    }

    let status = body
        .status
        .as_ref()
        .map(status_to_model)
        .unwrap_or(TaskStatus::Todo);

    let priority = body.priority.as_ref().map(|p| match p {
        ApiTaskPriority::High => crate::models::TaskPriority::High,
        ApiTaskPriority::Medium => crate::models::TaskPriority::Medium,
        ApiTaskPriority::Low => crate::models::TaskPriority::Low,
    });

    let due_date = body.due_date.as_deref().map(parse_date).transpose()?;

    // Auto-position among siblings
    let task_coll = state.db.collection::<Task>("tasks");
    let options = mongodb::options::FindOptions::builder()
        .sort(doc! { "position": -1 })
        .limit(1)
        .build();
    let mut cursor = task_coll
        .find(doc! { "parent_task_id": parent_id })
        .with_options(options)
        .await?;
    let max_pos = if cursor.advance().await? {
        let t: Task = cursor.deserialize_current()?;
        t.position
    } else {
        -1
    };

    let now = Utc::now();
    let task = Task {
        id: ObjectId::new(),
        project_id: parent.project_id,
        section_id: parent.section_id,
        parent_task_id: Some(parent_id),
        title,
        description: body.description.clone(),
        status,
        status_note: None,
        priority,
        assignee_id,
        labels: body.labels.clone().unwrap_or_default(),
        due_date,
        recurrence_rule: recurrence_from_api(&body.recurrence_rule),
        position: body.position.unwrap_or(max_pos + 1),
        attachments: Vec::new(),
        created_by: user.id,
        created_at: now,
        updated_at: now,
        completed_at: None,
        completion_history: Vec::new(),
    };

    task_coll.insert_one(&task).await?;

    state
        .events
        .emit_task_changed(&state.db, task.project_id, Some(task.id))
        .await;

    let response = task_response(&state, &task).await?;
    Ok((StatusCode::CREATED, Json(response)))
}

/// `POST /tasks/{id}/promote`
pub async fn promote_subtask(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
) -> Result<Json<TaskResponse>> {
    let task_id =
        ObjectId::parse_str(&id).map_err(|_| AppError::BadRequest("Invalid ID".into()))?;
    let (task, _project, perm) = verify_task_access(&state, task_id, user.id).await?;
    require_editor(&perm)?;

    if task.parent_task_id.is_none() {
        return Err(AppError::BadRequest(
            "Task is not a subtask, cannot promote".into(),
        ));
    }

    let task_coll = state.db.collection::<Task>("tasks");
    task_coll
        .update_one(
            doc! { "_id": task_id },
            doc! { "$set": { "parent_task_id": bson::Bson::Null, "updated_at": bson::DateTime::from_chrono(Utc::now()) } },
        )
        .await?;

    let updated = task_coll
        .find_one(doc! { "_id": task_id })
        .await?
        .ok_or(AppError::NotFound("Task".into()))?;

    state
        .events
        .emit_task_changed(&state.db, updated.project_id, Some(task_id))
        .await;

    Ok(Json(task_response(&state, &updated).await?))
}

/// `POST /tasks/{id}/attachments`
pub async fn attach_files(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
    Json(body): Json<AttachFilesRequest>,
) -> Result<StatusCode> {
    let task_id =
        ObjectId::parse_str(&id).map_err(|_| AppError::BadRequest("Invalid ID".into()))?;
    let (task, _project, perm) = verify_task_access(&state, task_id, user.id).await?;
    require_editor(&perm)?;
    let project_id = task.project_id;

    let files_coll = state.db.collection::<File>("files");
    let mut new_ids: Vec<bson::Bson> = Vec::new();

    for fid_str in &body.file_ids {
        let file_id = ObjectId::parse_str(fid_str)
            .map_err(|_| AppError::BadRequest(format!("Invalid file ID: {}", fid_str)))?;
        let exists = files_coll
            .find_one(doc! { "_id": file_id, "owner_id": user.id, "deleted_at": bson::Bson::Null })
            .await?;
        if exists.is_none() {
            return Err(AppError::NotFound(format!("File {}", fid_str)));
        }
        new_ids.push(bson::Bson::ObjectId(file_id));
    }

    if !new_ids.is_empty() {
        let task_coll = state.db.collection::<Task>("tasks");
        task_coll
            .update_one(
                doc! { "_id": task_id },
                doc! {
                    "$addToSet": { "attachments": { "$each": &new_ids } },
                    "$set": { "updated_at": bson::DateTime::from_chrono(Utc::now()) }
                },
            )
            .await?;

        state
            .events
            .emit_task_changed(&state.db, project_id, Some(task_id))
            .await;
    }

    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /tasks/{id}/attachments/{file_id}`
pub async fn detach_file(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path((id, file_id)): Path<(String, String)>,
) -> Result<StatusCode> {
    let task_id =
        ObjectId::parse_str(&id).map_err(|_| AppError::BadRequest("Invalid task ID".into()))?;
    let file_oid = ObjectId::parse_str(&file_id)
        .map_err(|_| AppError::BadRequest("Invalid file ID".into()))?;

    let (task, _project, perm) = verify_task_access(&state, task_id, user.id).await?;
    require_editor(&perm)?;
    let project_id = task.project_id;

    let task_coll = state.db.collection::<Task>("tasks");
    task_coll
        .update_one(
            doc! { "_id": task_id },
            doc! {
                "$pull": { "attachments": file_oid },
                "$set": { "updated_at": bson::DateTime::from_chrono(Utc::now()) }
            },
        )
        .await?;

    state
        .events
        .emit_task_changed(&state.db, project_id, Some(task_id))
        .await;

    Ok(StatusCode::NO_CONTENT)
}

// ── Schedule handlers ───────────────────────────────────────────────────────

/// The projects the user takes part in, archived ones left out, with names.
async fn active_projects(state: &AppState, user_id: ObjectId) -> Result<HashMap<ObjectId, String>> {
    let mut cursor = state
        .db
        .collection::<TaskProject>("task_projects")
        .find(doc! {
            "$or": [{ "owner_id": user_id }, { "members.user_id": user_id }],
            "archived": { "$ne": true },
        })
        .await?;
    let mut projects = HashMap::new();
    while cursor.advance().await? {
        let project: TaskProject = cursor.deserialize_current()?;
        projects.insert(project.id, project.name);
    }
    Ok(projects)
}

/// Open tasks matching `filter` in all of the user's projects, by due date.
async fn open_tasks_across_projects(
    state: &AppState,
    user_id: ObjectId,
    mut filter: bson::Document,
) -> Result<Vec<(Option<NaiveDate>, TaskResponse)>> {
    let projects = active_projects(state, user_id).await?;
    let project_ids: Vec<ObjectId> = projects.keys().copied().collect();
    filter.insert("project_id", doc! { "$in": project_ids });
    filter.insert("status", doc! { "$nin": ["done", "cancelled"] });

    let mut cursor = state
        .db
        .collection::<Task>("tasks")
        .find(filter)
        .sort(doc! { "due_date": 1, "position": 1, "_id": 1 })
        .await?;
    let mut tasks: Vec<Task> = Vec::new();
    while cursor.advance().await? {
        tasks.push(cursor.deserialize_current()?);
    }

    let responses = task_responses(state, &tasks).await?;
    Ok(tasks
        .iter()
        .zip(responses)
        .map(|(task, mut response)| {
            response.project_name = projects.get(&task.project_id).cloned();
            (task.due_date, response)
        })
        .collect())
}

#[derive(Debug, Deserialize)]
pub struct ScheduleQuery {
    /// The caller's local date (`YYYY-MM-DD`); UTC decides without it.
    pub today: Option<String>,
}

/// `GET /tasks/schedule`
pub async fn get_schedule(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(query): Query<ScheduleQuery>,
) -> Result<Json<TaskScheduleResponse>> {
    let today = caller_today(query.today.as_deref())?;
    let tomorrow = today + chrono::Duration::days(1);
    let week_end = today + chrono::Duration::days(7);

    let tasks = open_tasks_across_projects(
        &state,
        user.id,
        doc! { "due_date": { "$ne": bson::Bson::Null } },
    )
    .await?;

    let mut schedule = TaskScheduleResponse {
        overdue: Vec::new(),
        today: Vec::new(),
        tomorrow: Vec::new(),
        next_7_days: Vec::new(),
        later: Vec::new(),
    };
    for (due, task) in tasks {
        let Some(due) = due else { continue };
        let group = if due < today {
            &mut schedule.overdue
        } else if due == today {
            &mut schedule.today
        } else if due == tomorrow {
            &mut schedule.tomorrow
        } else if due <= week_end {
            &mut schedule.next_7_days
        } else {
            &mut schedule.later
        };
        group.push(task);
    }

    Ok(Json(schedule))
}

/// `GET /tasks/assigned-to-me`
pub async fn get_assigned_to_me(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
) -> Result<Json<Vec<TaskResponse>>> {
    let tasks =
        open_tasks_across_projects(&state, user.id, doc! { "assignee_id": user.id }).await?;
    Ok(Json(tasks.into_iter().map(|(_, task)| task).collect()))
}

// ── Comment handlers ────────────────────────────────────────────────────────

/// `GET /tasks/{id}/comments`
pub async fn list_comments(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
) -> Result<Json<Vec<TaskCommentResponse>>> {
    let task_id =
        ObjectId::parse_str(&id).map_err(|_| AppError::BadRequest("Invalid ID".into()))?;
    let (_task, _project, _perm) = verify_task_access(&state, task_id, user.id).await?;

    let coll = state.db.collection::<TaskComment>("task_comments");
    let options = mongodb::options::FindOptions::builder()
        .sort(doc! { "created_at": 1 })
        .build();
    let mut cursor = coll
        .find(doc! { "task_id": task_id })
        .with_options(options)
        .await?;

    let mut comments: Vec<TaskComment> = Vec::new();
    while cursor.advance().await? {
        comments.push(cursor.deserialize_current()?);
    }

    let usernames = usernames_for(&state, comments.iter().map(|c| c.author_id)).await?;

    let responses: Vec<TaskCommentResponse> = comments
        .iter()
        .map(|c| {
            let uname = usernames
                .get(&c.author_id)
                .map(|s| s.as_str())
                .unwrap_or("unknown");
            comment_to_response(c, uname)
        })
        .collect();

    Ok(Json(responses))
}

/// `POST /tasks/{id}/comments`
pub async fn create_comment(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
    Json(body): Json<CreateTaskCommentRequest>,
) -> Result<(StatusCode, Json<TaskCommentResponse>)> {
    let task_id =
        ObjectId::parse_str(&id).map_err(|_| AppError::BadRequest("Invalid ID".into()))?;
    let (task, _project, _perm) = verify_task_access(&state, task_id, user.id).await?;
    // Even Viewers can comment — no require_editor check

    let body_text = body.body.trim().to_string();
    if body_text.is_empty() {
        return Err(AppError::BadRequest("Comment body cannot be empty".into()));
    }

    let now = Utc::now();
    let comment = TaskComment {
        id: ObjectId::new(),
        task_id,
        project_id: task.project_id,
        author_id: user.id,
        body: body_text,
        created_at: now,
        updated_at: None,
    };

    let coll = state.db.collection::<TaskComment>("task_comments");
    coll.insert_one(&comment).await?;

    state
        .events
        .emit_task_changed(&state.db, task.project_id, Some(task_id))
        .await;

    let resp = comment_to_response(&comment, &user.username);
    Ok((StatusCode::CREATED, Json(resp)))
}

/// `PUT /tasks/comments/{id}`
pub async fn update_comment(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
    Json(body): Json<UpdateTaskCommentRequest>,
) -> Result<Json<TaskCommentResponse>> {
    let comment_id =
        ObjectId::parse_str(&id).map_err(|_| AppError::BadRequest("Invalid ID".into()))?;

    let coll = state.db.collection::<TaskComment>("task_comments");
    let comment = coll
        .find_one(doc! { "_id": comment_id })
        .await?
        .ok_or(AppError::NotFound("Comment".into()))?;

    if comment.author_id != user.id {
        return Err(AppError::Forbidden(
            "Only the author can edit this comment".into(),
        ));
    }

    let body_text = body.body.trim().to_string();
    if body_text.is_empty() {
        return Err(AppError::BadRequest("Comment body cannot be empty".into()));
    }

    let now = Utc::now();
    coll.update_one(
        doc! { "_id": comment_id },
        doc! { "$set": { "body": &body_text, "updated_at": bson::DateTime::from_chrono(now) } },
    )
    .await?;

    let updated = coll
        .find_one(doc! { "_id": comment_id })
        .await?
        .ok_or(AppError::NotFound("Comment".into()))?;

    state
        .events
        .emit_task_changed(&state.db, comment.project_id, Some(comment.task_id))
        .await;

    Ok(Json(comment_to_response(&updated, &user.username)))
}

/// `DELETE /tasks/comments/{id}`
pub async fn delete_comment(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    let comment_id =
        ObjectId::parse_str(&id).map_err(|_| AppError::BadRequest("Invalid ID".into()))?;

    let coll = state.db.collection::<TaskComment>("task_comments");
    let comment = coll
        .find_one(doc! { "_id": comment_id })
        .await?
        .ok_or(AppError::NotFound("Comment".into()))?;

    // Author can always delete their own comment
    if comment.author_id != user.id {
        // Check if user is Admin of the project
        let (_project, perm) = get_project_permission(&state, comment.project_id, user.id).await?;
        if perm != ProjectPermission::Admin {
            return Err(AppError::Forbidden(
                "Only the author or a project admin can delete this comment".into(),
            ));
        }
    }

    coll.delete_one(doc! { "_id": comment_id }).await?;

    state
        .events
        .emit_task_changed(&state.db, comment.project_id, Some(comment.task_id))
        .await;

    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(s: &str) -> NaiveDate {
        parse_date(s).unwrap()
    }

    fn next(rule: RecurrenceRule, due: &str, today: &str) -> String {
        next_due_date(&rule, Some(date(due)), date(today)).to_string()
    }

    #[test]
    fn repeating_tasks_move_one_step_when_completed_in_time() {
        let day = "2026-12-24"; // a Thursday
        assert_eq!(next(RecurrenceRule::Daily, day, day), "2026-12-25");
        assert_eq!(
            next(RecurrenceRule::Weekly { days: vec![0, 3] }, day, day),
            "2026-12-28"
        );
        assert_eq!(
            next(RecurrenceRule::Weekly { days: vec![] }, day, day),
            "2026-12-31"
        );
        assert_eq!(
            next(RecurrenceRule::Custom { interval_days: 10 }, day, day),
            "2027-01-03"
        );
        // Completed before it was due.
        assert_eq!(
            next(RecurrenceRule::Weekly { days: vec![0] }, "2026-12-28", day),
            "2027-01-04"
        );
    }

    #[test]
    fn overdue_repeating_tasks_skip_the_dates_that_went_by() {
        let today = "2026-12-24";
        assert_eq!(
            next(RecurrenceRule::Daily, "2026-12-01", today),
            "2026-12-25"
        );
        assert_eq!(
            next(
                RecurrenceRule::Weekly { days: vec![3] },
                "2026-12-10",
                today
            ),
            "2026-12-31"
        );
        assert_eq!(
            next(
                RecurrenceRule::Custom { interval_days: 7 },
                "2026-12-14",
                today
            ),
            "2026-12-28"
        );
        assert_eq!(
            next(
                RecurrenceRule::Monthly { day_of_month: 1 },
                "2026-09-01",
                today
            ),
            "2027-01-01"
        );
    }

    #[test]
    fn days_missing_from_a_month_become_its_last_day() {
        let monthly = RecurrenceRule::Monthly { day_of_month: 31 };
        assert_eq!(
            next(monthly.clone(), "2027-01-31", "2027-01-31"),
            "2027-02-28"
        );
        assert_eq!(next(monthly, "2027-02-28", "2027-02-28"), "2027-03-31");

        let leap_day = RecurrenceRule::Yearly { month: 2, day: 29 };
        assert_eq!(
            next(leap_day.clone(), "2026-12-24", "2026-12-24"),
            "2027-02-28"
        );
        assert_eq!(next(leap_day, "2027-02-28", "2027-02-28"), "2028-02-29");
    }

    #[test]
    fn stored_rules_with_bad_values_still_move_forward() {
        let day = "2026-12-24";
        for rule in [
            RecurrenceRule::Weekly { days: vec![200] },
            RecurrenceRule::Monthly { day_of_month: 0 },
            RecurrenceRule::MonthlyByWeekday {
                nth: NthWeek::First,
                weekday: 99,
            },
            RecurrenceRule::Yearly { month: 0, day: 0 },
            RecurrenceRule::Custom { interval_days: 0 },
            RecurrenceRule::Custom {
                interval_days: u32::MAX,
            },
        ] {
            assert!(
                next_due_date(&rule, None, date(day)) > date(day),
                "{rule:?}"
            );
        }
    }
}
