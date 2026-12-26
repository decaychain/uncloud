//! Integration tests for shopping lists, the item catalogue and sharing.

mod common;

use axum::http::StatusCode;
use bson::oid::ObjectId;
use common::TestApp;
use serde_json::{json, Value};
use tokio::sync::broadcast::Receiver;
use uncloud_server::models::UserRole;
use uncloud_server::services::events::Event;

const PASSWORD: &str = "password123!";

fn id(value: &Value) -> String {
    value["id"].as_str().expect("id").to_string()
}

async fn create(app: &TestApp, path: &str, body: Value) -> Value {
    let res = app.server.post(path).json(&body).await;
    res.assert_status(StatusCode::CREATED);
    res.json()
}

async fn get(app: &TestApp, path: &str) -> Value {
    let res = app.server.get(path).await;
    res.assert_status_ok();
    res.json()
}

async fn list(app: &TestApp, name: &str) -> String {
    id(&create(app, "/api/shopping/lists", json!({ "name": name })).await)
}

async fn add(app: &TestApp, list: &str, name: &str) -> Value {
    create(
        app,
        &format!("/api/shopping/lists/{list}/items"),
        json!({ "name": name, "categories": [], "shop_ids": [] }),
    )
    .await
}

async fn items(app: &TestApp, list: &str) -> Vec<Value> {
    get(app, &format!("/api/shopping/lists/{list}/items")).await["items"]
        .as_array()
        .unwrap()
        .clone()
}

/// Alice shares "Groceries" with Bob and stays signed in.
async fn shared_list(app: &TestApp) -> String {
    app.register_and_login("bob").await;
    app.register_and_login("alice").await;
    let groceries = list(app, "Groceries").await;
    app.server
        .post(&format!("/api/shopping/lists/{groceries}/share"))
        .json(&json!({ "username": "bob" }))
        .await
        .assert_status_ok();
    groceries
}

async fn listen(app: &TestApp, username: &str) -> Receiver<Event> {
    let user = app
        .db
        .collection::<bson::Document>("users")
        .find_one(bson::doc! { "username": username })
        .await
        .unwrap()
        .expect("user");
    let id: ObjectId = user.get_object_id("_id").unwrap();
    app.state.events.subscribe(id, UserRole::User).await
}

fn heard(events: &mut Receiver<Event>) -> bool {
    let mut heard = false;
    while let Ok(event) = events.try_recv() {
        heard |= matches!(event, Event::ShoppingChanged { .. });
    }
    heard
}

#[tokio::test]
async fn category_changes_reach_shops_and_items() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let category = create(
        &app,
        "/api/shopping/categories",
        json!({ "name": "Cheese" }),
    )
    .await;
    create(
        &app,
        "/api/shopping/shops",
        json!({ "name": "Corner shop", "categories": ["Cheese"] }),
    )
    .await;
    create(
        &app,
        "/api/shopping/items",
        json!({ "name": "Gouda", "categories": ["Cheese"], "shop_ids": [] }),
    )
    .await;

    app.server
        .put(&format!("/api/shopping/categories/{}", id(&category)))
        .json(&json!({ "name": "Dairy & cheese" }))
        .await
        .assert_status_ok();
    for path in ["/api/shopping/shops", "/api/shopping/items"] {
        let list = get(&app, path).await;
        assert_eq!(list[0]["categories"], json!(["Dairy & cheese"]), "{path}");
    }

    app.server
        .delete(&format!("/api/shopping/categories/{}", id(&category)))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    for path in ["/api/shopping/shops", "/api/shopping/items"] {
        let list = get(&app, path).await;
        assert_eq!(list[0]["categories"], json!([]), "{path}");
    }
}

#[tokio::test]
async fn deleting_a_shop_takes_it_off_the_items() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let shop = id(&create(
        &app,
        "/api/shopping/shops",
        json!({ "name": "Corner shop", "categories": [] }),
    )
    .await);
    create(
        &app,
        "/api/shopping/items",
        json!({ "name": "Gouda", "categories": [], "shop_ids": [shop] }),
    )
    .await;

    app.server
        .delete(&format!("/api/shopping/shops/{shop}"))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    assert_eq!(
        get(&app, "/api/shopping/items").await[0]["shop_ids"],
        json!([])
    );
}

#[tokio::test]
async fn names_that_are_taken_are_a_conflict() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    list(&app, "Groceries").await;
    let other = list(&app, "Party").await;
    app.server
        .put(&format!("/api/shopping/lists/{other}"))
        .json(&json!({ "name": "Groceries" }))
        .await
        .assert_status(StatusCode::CONFLICT);

    add(&app, &other, "Milk").await;
    let bread = add(&app, &other, "Bread").await;
    app.server
        .put(&format!(
            "/api/shopping/items/{}",
            bread["item_id"].as_str().unwrap()
        ))
        .json(&json!({ "name": "Milk" }))
        .await
        .assert_status(StatusCode::CONFLICT);
}

#[tokio::test]
async fn adding_a_bought_item_again_unchecks_it() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let groceries = list(&app, "Groceries").await;
    let milk = id(&add(&app, &groceries, "Milk").await);
    let path = format!("/api/shopping/lists/{groceries}/items");
    let again = json!({ "name": "milk", "categories": [], "shop_ids": [] });

    app.server
        .post(&path)
        .json(&again)
        .await
        .assert_status(StatusCode::BAD_REQUEST);

    app.server
        .patch(&format!("{path}/{milk}"))
        .json(&json!({ "checked": true }))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    let res = app.server.post(&path).json(&again).await;
    res.assert_status_ok();
    assert_eq!(res.json::<Value>()["id"], milk.as_str());

    let items = items(&app, &groceries).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["checked"], false);
}

#[tokio::test]
async fn a_quantity_can_be_set_and_removed() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let groceries = list(&app, "Groceries").await;
    let milk = id(&add(&app, &groceries, "Milk").await);
    let path = format!("/api/shopping/lists/{groceries}/items/{milk}");

    for (sent, stored) in [("2x", json!("2x")), (" ", Value::Null)] {
        app.server
            .patch(&path)
            .json(&json!({ "quantity": sent }))
            .await
            .assert_status(StatusCode::NO_CONTENT);
        assert_eq!(items(&app, &groceries).await[0]["quantity"], stored);
    }
}

#[tokio::test]
async fn shared_lists_say_who_owns_what() {
    let app = TestApp::new().await;
    let groceries = shared_list(&app).await;
    let milk = add(&app, &groceries, "Milk").await;
    assert!(milk["added_by"].is_null());
    let own = get(&app, "/api/shopping/lists").await;
    assert!(own[0]["shared_by"].is_null());
    assert_eq!(own[0]["shared_with"], json!(["bob"]));

    app.login("bob", PASSWORD).await;
    let lists = get(&app, "/api/shopping/lists").await;
    assert_eq!(lists[0]["shared_by"], "alice");
    let seen = items(&app, &groceries).await;
    assert_eq!(seen[0]["added_by"], "alice");

    // The same thing from another catalogue is still the same thing.
    app.server
        .post(&format!("/api/shopping/lists/{groceries}/items"))
        .json(&json!({ "name": "Milk", "categories": [], "shop_ids": [] }))
        .await
        .assert_status(StatusCode::BAD_REQUEST);

    app.server
        .patch(&format!(
            "/api/shopping/lists/{groceries}/items/{}",
            id(&seen[0])
        ))
        .json(&json!({ "quantity": "2x" }))
        .await
        .assert_status(StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn everybody_on_a_list_hears_about_changes() {
    let app = TestApp::new().await;
    let groceries = shared_list(&app).await;
    let mut bob = listen(&app, "bob").await;

    let milk = add(&app, &groceries, "Milk").await;
    assert!(heard(&mut bob));

    app.server
        .put(&format!(
            "/api/shopping/items/{}",
            milk["item_id"].as_str().unwrap()
        ))
        .json(&json!({ "name": "Oat milk" }))
        .await
        .assert_status_ok();
    assert!(heard(&mut bob));

    app.server
        .delete(&format!("/api/shopping/lists/{groceries}"))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    assert!(heard(&mut bob));

    list(&app, "Private").await;
    assert!(!heard(&mut bob));
}

#[tokio::test]
async fn members_can_leave_but_not_remove_others() {
    let app = TestApp::new().await;
    let groceries = shared_list(&app).await;
    app.register("carol", "carol@example.com", PASSWORD).await;
    app.login("alice", PASSWORD).await;
    app.server
        .post(&format!("/api/shopping/lists/{groceries}/share"))
        .json(&json!({ "username": "carol" }))
        .await
        .assert_status_ok();

    app.login("bob", PASSWORD).await;
    app.server
        .delete(&format!("/api/shopping/lists/{groceries}/share/carol"))
        .await
        .assert_status(StatusCode::NOT_FOUND);
    app.server
        .delete(&format!("/api/shopping/lists/{groceries}/share/bob"))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    assert_eq!(get(&app, "/api/shopping/lists").await, json!([]));

    app.login("alice", PASSWORD).await;
    assert_eq!(
        get(&app, "/api/shopping/lists").await[0]["shared_with"],
        json!(["carol"])
    );
}

async fn mark_bought(app: &TestApp, path: &str, item: &str) {
    app.server
        .patch(&format!("{path}/{item}"))
        .json(&json!({"checked":true}))
        .await
        .assert_status(StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn readding_an_item_after_its_contributor_leaves_reuses_the_row() {
    let app = TestApp::new().await;
    let groceries = shared_list(&app).await;
    app.login("bob", PASSWORD).await;
    let milk = id(&add(&app, &groceries, "Milk").await);
    let path = format!("/api/shopping/lists/{groceries}/items");
    mark_bought(&app, &path, &milk).await;
    app.server
        .delete(&format!("/api/shopping/lists/{groceries}/share/bob"))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    app.login("alice", PASSWORD).await;
    let res = app
        .server
        .post(&path)
        .json(&json!({"name":"milk","categories":[],"shop_ids":[]}))
        .await;
    res.assert_status_ok();
    assert_eq!(res.json::<Value>()["id"], milk);
    let rows = items(&app, &groceries).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["checked"], false);
}

#[tokio::test]
async fn readding_can_turn_recurrence_on_but_not_off() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let groceries = list(&app, "Groceries").await;
    let milk = id(&add(&app, &groceries, "Milk").await);
    let path = format!("/api/shopping/lists/{groceries}/items");
    for (requested, expected) in [
        (Some(false), false),
        (Some(true), true),
        (None, true),
        (Some(false), true),
    ] {
        mark_bought(&app, &path, &milk).await;
        let mut body = json!({"name":"Milk","categories":[],"shop_ids":[]});
        if let Some(value) = requested {
            body["recurring"] = json!(value);
        }
        let res = app.server.post(&path).json(&body).await;
        res.assert_status_ok();
        assert_eq!(res.json::<Value>()["recurring"], expected);
        assert_eq!(items(&app, &groceries).await[0]["recurring"], expected);
    }
}
