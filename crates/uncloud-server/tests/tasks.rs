//! Integration tests for projects, tasks and the cross-project task lists.

mod common;

use axum::http::StatusCode;
use bson::oid::ObjectId;
use chrono::{Duration, Utc};
use common::TestApp;
use serde_json::{json, Value};
use tokio::sync::broadcast::Receiver;
use uncloud_server::models::UserRole;
use uncloud_server::services::events::Event;

const PASSWORD: &str = "password123!";

fn id(value: &Value) -> String {
    value["id"].as_str().expect("id").to_string()
}

async fn user_id(app: &TestApp, username: &str) -> String {
    let user = app
        .db
        .collection::<bson::Document>("users")
        .find_one(bson::doc! { "username": username })
        .await
        .unwrap()
        .expect("user");
    user.get_object_id("_id").unwrap().to_hex()
}

async fn create(app: &TestApp, path: &str, body: Value) -> Value {
    let res = app.server.post(path).json(&body).await;
    res.assert_status(StatusCode::CREATED);
    res.json()
}

async fn project(app: &TestApp, name: &str) -> String {
    id(&create(app, "/api/tasks/projects", json!({ "name": name })).await)
}

async fn task(app: &TestApp, project: &str, body: Value) -> Value {
    create(app, &format!("/api/tasks/projects/{project}/tasks"), body).await
}

async fn get(app: &TestApp, path: &str) -> Value {
    let res = app.server.get(path).await;
    res.assert_status_ok();
    res.json()
}

async fn update(app: &TestApp, task: &str, body: Value) -> Value {
    let res = app
        .server
        .put(&format!("/api/tasks/{task}"))
        .json(&body)
        .await;
    res.assert_status_ok();
    res.json()
}

/// Alice owns a project in which Bob is an editor; Alice is signed in.
async fn shared_project(app: &TestApp) -> (String, String) {
    app.register_and_login("bob").await;
    app.register_and_login("alice").await;
    let project = project(app, "House").await;
    let bob = user_id(app, "bob").await;
    create(
        app,
        &format!("/api/tasks/projects/{project}/members"),
        json!({ "user_id": bob, "permission": "editor" }),
    )
    .await;
    (project, bob)
}

async fn listen(app: &TestApp, user: &str) -> Receiver<Event> {
    app.state
        .events
        .subscribe(ObjectId::parse_str(user).unwrap(), UserRole::User)
        .await
}

fn task_changes(events: &mut Receiver<Event>) -> usize {
    let mut count = 0;
    while let Ok(event) = events.try_recv() {
        if matches!(event, Event::TaskChanged { .. }) {
            count += 1;
        }
    }
    count
}

#[tokio::test]
async fn a_repeat_rule_can_be_removed() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let project = project(&app, "House").await;
    let task = task(
        &app,
        &project,
        json!({ "title": "Water plants", "recurrence_rule": { "type": "daily" } }),
    )
    .await;

    let renamed = update(&app, &id(&task), json!({ "title": "Water the plants" })).await;
    assert_eq!(renamed["recurrence_rule"]["type"], "daily");

    let cleared = update(&app, &id(&task), json!({ "clear_recurrence": true })).await;
    assert!(cleared["recurrence_rule"].is_null());

    let done = app
        .server
        .put(&format!("/api/tasks/{}/status", id(&task)))
        .json(&json!({ "status": "done" }))
        .await;
    assert_eq!(done.json::<Value>()["status"], "done");
}

#[tokio::test]
async fn an_overdue_repeating_task_moves_past_today() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let project = project(&app, "House").await;
    // The caller's evening can already be the next day in UTC.
    let today = Utc::now().date_naive() - Duration::days(1);
    let task = task(
        &app,
        &project,
        json!({
            "title": "Water plants",
            "due_date": (today - Duration::days(9)).to_string(),
            "recurrence_rule": { "type": "daily" },
        }),
    )
    .await;

    let res = app
        .server
        .put(&format!("/api/tasks/{}/status", id(&task)))
        .json(&json!({ "status": "done", "today": today.to_string() }))
        .await;
    res.assert_status_ok();
    let task: Value = res.json();
    assert_eq!(task["status"], "todo");
    assert_eq!(task["due_date"], (today + Duration::days(1)).to_string());
    assert_eq!(task["completion_history"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn invalid_repeat_rules_are_rejected() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let project = project(&app, "House").await;
    let task = task(&app, &project, json!({ "title": "Water plants" })).await;

    for rule in [
        json!({ "type": "custom", "interval_days": 0 }),
        json!({ "type": "custom", "interval_days": 4_000_000_000u32 }),
        json!({ "type": "weekly", "days": [7] }),
        json!({ "type": "monthly", "day_of_month": 0 }),
        json!({ "type": "monthly_by_weekday", "nth": "first", "weekday": 9 }),
        json!({ "type": "yearly", "month": 4, "day": 31 }),
    ] {
        app.server
            .put(&format!("/api/tasks/{}", id(&task)))
            .json(&json!({ "recurrence_rule": rule }))
            .await
            .assert_status(StatusCode::BAD_REQUEST);
    }
    update(
        &app,
        &id(&task),
        json!({ "recurrence_rule": { "type": "yearly", "month": 2, "day": 29 } }),
    )
    .await;
}

#[tokio::test]
async fn tasks_only_refer_to_their_own_project() {
    let app = TestApp::new().await;
    app.register_and_login("mallory").await;
    app.register_and_login("alice").await;
    let house = project(&app, "House").await;
    let garden = project(&app, "Garden").await;
    let section = id(&create(
        &app,
        &format!("/api/tasks/projects/{garden}/sections"),
        json!({ "name": "Beds" }),
    )
    .await);
    let foreign_task = id(&task(&app, &garden, json!({ "title": "Dig" })).await);
    let stranger = user_id(&app, "mallory").await;

    for extra in [
        json!({ "title": "x", "section_id": section }),
        json!({ "title": "x", "parent_task_id": foreign_task }),
        json!({ "title": "x", "assignee_id": stranger }),
    ] {
        app.server
            .post(&format!("/api/tasks/projects/{house}/tasks"))
            .json(&extra)
            .await
            .assert_status(StatusCode::BAD_REQUEST);
    }

    let own = id(&task(&app, &house, json!({ "title": "Paint" })).await);
    for change in [
        json!({ "section_id": section }),
        json!({ "assignee_id": stranger }),
    ] {
        app.server
            .put(&format!("/api/tasks/{own}"))
            .json(&change)
            .await
            .assert_status(StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn a_task_can_leave_its_section() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let project = project(&app, "House").await;
    let section = id(&create(
        &app,
        &format!("/api/tasks/projects/{project}/sections"),
        json!({ "name": "Kitchen" }),
    )
    .await);
    let task = task(
        &app,
        &project,
        json!({ "title": "Paint", "section_id": section }),
    )
    .await;
    assert_eq!(task["section_id"], section.as_str());

    let moved = update(&app, &id(&task), json!({ "section_id": "" })).await;
    assert!(moved["section_id"].is_null());
}

#[tokio::test]
async fn every_answer_names_the_assignee() {
    let app = TestApp::new().await;
    let (project, bob) = shared_project(&app).await;
    let task = task(
        &app,
        &project,
        json!({ "title": "Paint", "assignee_id": bob }),
    )
    .await;
    assert_eq!(task["assignee_username"], "bob");
    let id = id(&task);

    assert_eq!(
        update(&app, &id, json!({ "priority": "high" })).await["assignee_username"],
        "bob"
    );
    let status = app
        .server
        .put(&format!("/api/tasks/{id}/status"))
        .json(&json!({ "status": "in_progress" }))
        .await;
    assert_eq!(status.json::<Value>()["assignee_username"], "bob");
    let list = get(&app, &format!("/api/tasks/projects/{project}/tasks")).await;
    assert_eq!(list[0]["assignee_username"], "bob");
}

#[tokio::test]
async fn schedule_uses_the_callers_date_and_names_projects() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let house = project(&app, "House").await;
    let utc = Utc::now().date_naive();
    let yesterday = utc - Duration::days(1);
    task(
        &app,
        &house,
        json!({ "title": "Paint", "due_date": yesterday.to_string() }),
    )
    .await;

    let schedule = get(&app, &format!("/api/tasks/schedule?today={yesterday}")).await;
    assert_eq!(schedule["today"][0]["project_name"], "House");
    assert_eq!(schedule["overdue"].as_array().unwrap().len(), 0);

    let schedule = get(&app, "/api/tasks/schedule").await;
    assert_eq!(schedule["overdue"][0]["title"], "Paint");

    // A clock that is off by more than any time zone is not believed.
    let schedule = get(&app, "/api/tasks/schedule?today=2001-01-01").await;
    assert_eq!(schedule["overdue"][0]["title"], "Paint");

    app.server
        .put(&format!("/api/tasks/projects/{house}"))
        .json(&json!({ "archived": true }))
        .await
        .assert_status_ok();
    let schedule = get(&app, "/api/tasks/schedule").await;
    assert_eq!(schedule["overdue"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn removing_a_member_unassigns_their_tasks() {
    let app = TestApp::new().await;
    let (project, bob) = shared_project(&app).await;
    let task = task(
        &app,
        &project,
        json!({ "title": "Paint", "assignee_id": bob }),
    )
    .await;
    let mut events = listen(&app, &bob).await;

    app.server
        .delete(&format!("/api/tasks/projects/{project}/members/{bob}"))
        .await
        .assert_status(StatusCode::NO_CONTENT);

    let task = get(&app, &format!("/api/tasks/{}", id(&task))).await;
    assert!(task["assignee_id"].is_null());
    assert_eq!(task_changes(&mut events), 1, "the removed member is told");

    app.server
        .delete(&format!("/api/tasks/projects/{project}/members/{bob}"))
        .await
        .assert_status(StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_owners_permission_cannot_be_changed() {
    let app = TestApp::new().await;
    let (project, _) = shared_project(&app).await;
    let alice = user_id(&app, "alice").await;
    app.server
        .put(&format!("/api/tasks/projects/{project}/members/{alice}"))
        .json(&json!({ "permission": "viewer" }))
        .await
        .assert_status(StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn members_hear_about_project_and_comment_changes() {
    let app = TestApp::new().await;
    let (project, bob) = shared_project(&app).await;
    let task = id(&task(&app, &project, json!({ "title": "Paint" })).await);
    let mut events = listen(&app, &bob).await;

    app.server
        .put(&format!("/api/tasks/projects/{project}"))
        .json(&json!({ "name": "Home" }))
        .await
        .assert_status_ok();
    assert_eq!(task_changes(&mut events), 1);

    let comment = id(&create(
        &app,
        &format!("/api/tasks/{task}/comments"),
        json!({ "body": "Which colour?" }),
    )
    .await);
    assert_eq!(task_changes(&mut events), 1);

    app.server
        .put(&format!("/api/tasks/comments/{comment}"))
        .json(&json!({ "body": "Which colour, please?" }))
        .await
        .assert_status_ok();
    app.server
        .delete(&format!("/api/tasks/comments/{comment}"))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    assert_eq!(task_changes(&mut events), 2);

    app.server
        .delete(&format!("/api/tasks/projects/{project}"))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    assert_eq!(task_changes(&mut events), 1);
}

#[tokio::test]
async fn viewers_can_comment_but_not_edit() {
    let app = TestApp::new().await;
    let (project, bob) = shared_project(&app).await;
    let task = id(&task(&app, &project, json!({ "title": "Paint" })).await);
    app.server
        .put(&format!("/api/tasks/projects/{project}/members/{bob}"))
        .json(&json!({ "permission": "viewer" }))
        .await
        .assert_status(StatusCode::NO_CONTENT);

    app.login("bob", PASSWORD).await;
    create(
        &app,
        &format!("/api/tasks/{task}/comments"),
        json!({ "body": "Nice" }),
    )
    .await;
    app.server
        .put(&format!("/api/tasks/{task}"))
        .json(&json!({ "title": "Do not paint" }))
        .await
        .assert_status(StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn clear_skips_reopened_tasks_and_their_children() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let project = project(&app, "House").await;
    let parent = id(&task(&app, &project, json!({"title":"Paint"})).await);
    let child = id(&task(
        &app,
        &project,
        json!({"title":"Buy paint","parent_task_id":parent}),
    )
    .await);
    let path = format!("/api/tasks/{parent}");
    create(&app, &format!("{path}/comments"), json!({"body":"Blue"})).await;
    for status in ["done", "todo"] {
        update(&app, &parent, json!({"status":status})).await;
    }
    app.server
        .delete(&format!("{path}?done_only=true"))
        .await
        .assert_status(StatusCode::CONFLICT);
    assert_eq!(get(&app, &path).await["status"], "todo");
    assert_eq!(
        get(&app, &format!("/api/tasks/{child}")).await["title"],
        "Buy paint"
    );
    assert_eq!(
        get(&app, &format!("{path}/comments")).await[0]["body"],
        "Blue"
    );
    update(&app, &parent, json!({"status":"done"})).await;
    app.server
        .delete(&format!("{path}?done_only=true"))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    app.server
        .get(&format!("/api/tasks/{child}"))
        .await
        .assert_status(StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn text_edits_only_require_the_edited_field_to_match() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let project = project(&app, "House").await;
    let tid = id(&task(&app, &project, json!({"title":"Paint"})).await);
    update(&app, &tid, json!({"priority":"high"})).await;
    let path = format!("/api/tasks/{tid}");
    for (field, original) in [("title", "Paint"), ("description", ""), ("status_note", "")] {
        let expected = format!("expected_{field}");
        let changed = update(
            &app,
            &tid,
            json!({(field):"remote",(expected.clone()):original}),
        )
        .await;
        assert_eq!(changed[field], "remote");
        app.server
            .put(&path)
            .json(&json!({(field):"local",(expected.clone()):original,"priority":"low"}))
            .await
            .assert_status(StatusCode::CONFLICT);
        let saved = get(&app, &path).await;
        assert_eq!(saved[field], "remote");
        assert_eq!(saved["priority"], "high");
        let resolved = update(&app, &tid, json!({(field):"local",(expected):"remote"})).await;
        assert_eq!(resolved[field], "local");
    }
}
