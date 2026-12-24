//! Finding and merging finance entries that record the same payment twice.

mod common;

use axum::http::StatusCode;
use axum_test::multipart::{MultipartForm, Part};
use common::TestApp;
use serde_json::{json, Value};

const F: &str = "/api/finance";

async fn create(app: &TestApp, path: &str, body: Value) -> String {
    let created: Value = app
        .server
        .post(&format!("{F}/{path}"))
        .json(&body)
        .await
        .json();
    created["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_string()
}

async fn get(app: &TestApp, path: &str) -> Value {
    app.server.get(&format!("{F}/{path}")).await.json()
}

async fn account(app: &TestApp, name: &str) -> String {
    let body = json!({"name": name, "account_type": "checking", "currency": "EUR"});
    create(app, "accounts", body).await
}

async fn entry(app: &TestApp, account: &str, amount: i64, text: &str) -> String {
    let body = json!({"account_id": account, "date": "2026-03-05", "amount_minor": amount, "description": text});
    create(app, "transactions", body).await
}

async fn import(app: &TestApp, account: &str, rows: &str) -> Value {
    let schemas = get(app, "import-schemas").await;
    let csv = format!("h;;;;;;;;;;;;;;;;\n{rows}");
    app.server
        .post(&format!("{F}/import"))
        .multipart(
            MultipartForm::new()
                .add_part("account_id", Part::text(account.to_string()))
                .add_part(
                    "schema_id",
                    Part::text(schemas[0]["id"].as_str().unwrap().to_string()),
                )
                .add_part("csv", Part::bytes(csv.into_bytes()).file_name("a.csv")),
        )
        .await
        .json()
}

fn bank_row(text: &str) -> String {
    format!("DE1;05.03.26;05.03.26;LASTSCHRIFT;{text};;;;;;;Shop;DE2;X;-9,99;EUR;Umsatz gebucht\n")
}

async fn merge(app: &TestApp, keep: &str, remove: &[&str]) -> axum_test::TestResponse {
    app.server
        .post(&format!("{F}/transactions/merge"))
        .json(&json!({"merges": [{"keep_id": keep, "remove_ids": remove}]}))
        .await
}

#[tokio::test]
async fn an_imported_duplicate_is_merged_and_not_imported_again() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let account = account(&app, "Giro").await;
    let manual = entry(&app, &account, -999, "Headphones").await;
    // Two equal rows are two payments, so only one of them can be the duplicate.
    let rows = bank_row("Order 77").repeat(2);
    assert_eq!(import(&app, &account, &rows).await["imported"], 2);

    let found = get(&app, "transactions/duplicates").await;
    assert_eq!(found["total"], 1, "{found}");
    let group = &found["groups"][0];
    assert_eq!(group["exact"], false);
    let entries = group["transactions"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["id"], manual);
    let imported = entries[1]["id"].as_str().unwrap();

    let category = create(&app, "categories", json!({"name": "Tech"})).await;
    app.server
        .put(&format!("{F}/transactions/{imported}"))
        .json(&json!({"category_id": category, "notes": "gift"}))
        .await
        .assert_status_ok();
    let settlement = create(
        &app,
        "settlements",
        json!({"counterparty": "Ann", "direction": "owed_to_me", "amount_minor": 999, "currency": "EUR",
               "description": "Headphones", "opened_at": "2026-03-05", "source_transaction_id": imported}),
    )
    .await;

    let merged = merge(&app, &manual, &[imported]).await;
    merged.assert_status_ok();
    assert_eq!(merged.json::<Value>()["removed"], 1);

    let list = get(&app, "transactions").await;
    assert_eq!(list["total"], 2);
    let kept = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == manual)
        .unwrap();
    assert_eq!(kept["category_id"], category);
    assert_eq!(kept["notes"], "gift");
    let detail = get(&app, &format!("settlements/{settlement}")).await;
    assert!(detail.to_string().contains(&manual), "{detail}");

    assert_eq!(get(&app, "transactions/duplicates").await["total"], 0);
    let again = import(&app, &account, &rows).await;
    assert_eq!(
        (&again["imported"], &again["skipped"]),
        (&json!(0), &json!(2))
    );
    app.cleanup().await;
}

#[tokio::test]
async fn only_matching_entries_of_the_owner_can_be_merged() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let (giro, cash) = (account(&app, "Giro").await, account(&app, "Cash").await);
    let kept = entry(&app, &giro, -500, "Lunch").await;
    let twin = entry(&app, &giro, -500, "Lunch").await;
    let elsewhere = entry(&app, &cash, -500, "Lunch").await;
    let other_amount = entry(&app, &giro, -501, "Lunch").await;

    let found = get(&app, "transactions/duplicates").await;
    assert_eq!(found["total"], 1, "{found}");
    assert_eq!(found["groups"][0]["exact"], true);
    let scoped = get(&app, &format!("transactions/duplicates?account_id={cash}")).await;
    assert_eq!(scoped["total"], 0);
    for bad in [&elsewhere, &other_amount, &kept] {
        merge(&app, &kept, &[&twin, bad])
            .await
            .assert_status(StatusCode::BAD_REQUEST);
    }
    app.server
        .get(&format!("{F}/transactions/duplicates?days=400"))
        .await
        .assert_status(StatusCode::BAD_REQUEST);

    app.register_and_login("mallory").await;
    assert_eq!(get(&app, "transactions/duplicates").await["total"], 0);
    merge(&app, &kept, &[&twin])
        .await
        .assert_status(StatusCode::CONFLICT);

    app.login("alice", "password123!").await;
    assert_eq!(get(&app, "transactions").await["total"], 4);
    merge(&app, &kept, &[&twin]).await.assert_status_ok();
    merge(&app, &kept, &[&twin])
        .await
        .assert_status(StatusCode::CONFLICT);
    assert_eq!(get(&app, "transactions").await["total"], 3);
    app.cleanup().await;
}
