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
    import_with(app, account, schemas[0]["id"].as_str().unwrap(), rows).await
}

async fn import_with(app: &TestApp, account: &str, schema: &str, rows: &str) -> Value {
    let csv = format!("h;;;;;;;;;;;;;;;;\n{rows}");
    app.server
        .post(&format!("{F}/import"))
        .multipart(
            MultipartForm::new()
                .add_part("account_id", Part::text(account.to_string()))
                .add_part("schema_id", Part::text(schema.to_string()))
                .add_part("csv", Part::bytes(csv.into_bytes()).file_name("a.csv")),
        )
        .await
        .json()
}

fn bank_row(text: &str) -> String {
    format!("DE1;05.03.26;05.03.26;LASTSCHRIFT;{text};;;;;;;Shop;DE2;X;-9,99;EUR;Umsatz gebucht\n")
}

async fn merge(
    app: &TestApp,
    preview: &Value,
    keep: &str,
    remove: &[&str],
) -> axum_test::TestResponse {
    app.server
        .post(&format!("{F}/transactions/merge"))
        .json(&json!({"merges": [{"keep_id": keep, "remove_ids": remove, "days": 0, "revisions": preview["groups"][0]["revisions"]}]}))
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

    let reviewed = get(&app, "transactions/duplicates").await;
    let merged = merge(&app, &reviewed, &manual, &[imported]).await;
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
        merge(&app, &found, &kept, &[&twin, bad])
            .await
            .assert_status(StatusCode::BAD_REQUEST);
    }
    app.server
        .get(&format!("{F}/transactions/duplicates?days=400"))
        .await
        .assert_status(StatusCode::BAD_REQUEST);

    app.register_and_login("mallory").await;
    assert_eq!(get(&app, "transactions/duplicates").await["total"], 0);
    merge(&app, &found, &kept, &[&twin])
        .await
        .assert_status(StatusCode::CONFLICT);

    app.login("alice", "password123!").await;
    assert_eq!(get(&app, "transactions").await["total"], 4);
    merge(&app, &found, &kept, &[&twin])
        .await
        .assert_status_ok();
    merge(&app, &found, &kept, &[&twin])
        .await
        .assert_status(StatusCode::CONFLICT);
    assert_eq!(get(&app, "transactions").await["total"], 3);
    app.cleanup().await;
}

#[tokio::test]
async fn opposing_merges_leave_one_survivor() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    let x = entry(&app, &a, -500, "Tea").await;
    let y = entry(&app, &a, -500, "Tea").await;
    let preview = get(&app, "transactions/duplicates").await;
    let (left, right) = tokio::join!(async { merge(&app, &preview, &x, &[&y]).await }, async {
        merge(&app, &preview, &y, &[&x]).await
    });
    let mut statuses = [left.status_code(), right.status_code()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    assert_eq!(get(&app, "transactions").await["total"], 1);
    app.cleanup().await;
}

#[tokio::test]
async fn stale_merge_rejected_even_when_only_notes_changed() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    let x = entry(&app, &a, -500, "Tea").await;
    let y = entry(&app, &a, -500, "Tea").await;
    for edit in [
        json!({"notes":"Reviewed"}),
        json!({"date":"2026-04-05","description":"Coffee"}),
    ] {
        let preview = get(&app, "transactions/duplicates").await;
        assert_eq!(preview["total"], 1);
        app.server
            .put(&format!("{F}/transactions/{y}"))
            .json(&edit)
            .await
            .assert_status_ok();
        merge(&app, &preview, &x, &[&y])
            .await
            .assert_status(StatusCode::CONFLICT);
        assert_eq!(get(&app, "transactions").await["total"], 2);
    }
    assert_eq!(get(&app, "transactions/duplicates").await["total"], 0);
    let z = entry(&app, &a, -500, "Tea").await;
    let preview = get(&app, "transactions/duplicates").await;
    app.server
        .put(&format!("{F}/transactions/{x}"))
        .json(&json!({"amount_minor": -501}))
        .await
        .assert_status_ok();
    merge(&app, &preview, &x, &[&z])
        .await
        .assert_status(StatusCode::CONFLICT);
    app.cleanup().await;
}

#[tokio::test]
async fn overlapping_statements_protect_skipped_rows_and_merged_survivors() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    let first = bank_row("ticket");
    let second = first.replace("DE2", "DE3");
    let third = first.replace("DE2", "DE4");
    assert_eq!(import(&app, &a, &first).await["imported"], 1);
    let r = import(&app, &a, &format!("{first}{second}")).await;
    assert_eq!(r["imported"], 1);
    assert_eq!(r["skipped"], 1);
    assert_eq!(get(&app, "transactions/duplicates").await["total"], 0);

    let manual = entry(&app, &a, -999, "Shop / ticket").await;
    let preview = get(&app, "transactions/duplicates").await;
    let imported = preview["groups"][0]["transactions"][0]["id"]
        .as_str()
        .unwrap();
    merge(&app, &preview, &manual, &[imported])
        .await
        .assert_status_ok();
    assert_eq!(get(&app, "transactions/duplicates").await["total"], 0);
    assert_eq!(import(&app, &a, &third).await["imported"], 1);
    let before = get(&app, "transactions/duplicates").await;
    assert_eq!(before["total"], 1);
    let combined = import(&app, &a, &format!("{first}{second}{third}")).await;
    assert_eq!(combined["skipped"], 3);
    assert_eq!(get(&app, "transactions/duplicates").await["total"], 0);
    let rows = before["groups"][0]["transactions"].as_array().unwrap();
    merge(
        &app,
        &before,
        rows[0]["id"].as_str().unwrap(),
        &[rows[1]["id"].as_str().unwrap()],
    )
    .await
    .assert_status(StatusCode::CONFLICT);
    app.cleanup().await;
}

#[tokio::test]
async fn older_groups_are_reachable_without_removing_recent_entries() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    for n in 1..=101 {
        entry(&app, &a, -n, "Tea").await;
        entry(&app, &a, -n, "Coffee").await;
    }
    let first = get(&app, "transactions/duplicates").await;
    let last = get(&app, "transactions/duplicates?offset=100").await;
    assert_eq!(first["total"], 101);
    assert_eq!(last["total"], 101);
    assert_eq!(first["groups"].as_array().unwrap().len(), 100);
    assert_eq!(last["groups"].as_array().unwrap().len(), 1);
    assert_eq!(last["groups"][0]["transactions"][0]["amount_minor"], -1);
    assert_eq!(get(&app, "transactions").await["total"], 202);
    app.cleanup().await;
}

#[tokio::test]
async fn a_file_imported_again_with_a_corrected_schema_has_duplicates() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    let schemas = get(&app, "import-schemas").await;
    let builtin = schemas[0]["id"].as_str().unwrap();
    let mut schema: Value = app
        .server
        .post(&format!("{F}/import-schemas/{builtin}/clone"))
        .await
        .json();
    let corrected = schema["id"].as_str().unwrap().to_string();
    schema["encoding"] = json!("utf-8");
    app.server
        .put(&format!("{F}/import-schemas/{corrected}"))
        .json(&schema)
        .await
        .assert_status_ok();

    // The built-in schema reads the umlaut wrongly.
    let rows = format!("{}{}", bank_row("Bücher"), bank_row("Books"));
    assert_eq!(import(&app, &a, &rows).await["imported"], 2);
    let again = import_with(&app, &a, &corrected, &rows).await;
    assert_eq!(again["imported"], 1);
    assert_eq!(again["skipped"], 1);

    let found = get(&app, "transactions/duplicates").await;
    assert_eq!(found["total"], 1);
    let texts: Vec<&str> = found["groups"][0]["transactions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["description"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["Shop / BÃ¼cher", "Shop / Bücher"]);
    app.cleanup().await;
}

async fn revert(app: &TestApp, import: &Value) {
    let run = import["run_id"].as_str().unwrap();
    app.server
        .post(&format!("{F}/imports/{run}/revert"))
        .await
        .assert_status_ok();
}

#[tokio::test]
async fn reverting_an_import_keeps_what_was_also_entered_by_hand() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    let rows = format!(
        "{}{}",
        bank_row("ticket"),
        bank_row("other").replace("-9,99", "-5,00")
    );
    let run = import(&app, &a, &rows).await;
    let manual = entry(&app, &a, -999, "Train").await;
    let found = get(&app, "transactions/duplicates").await;
    let imported = found["groups"][0]["transactions"][0]["id"]
        .as_str()
        .unwrap();
    assert_ne!(imported, manual);
    merge(&app, &found, imported, &[&manual])
        .await
        .assert_status_ok();

    revert(&app, &run).await;
    let left = get(&app, "transactions").await;
    assert_eq!(left["total"], 1);
    assert_eq!(left["items"][0]["id"], imported);
    let again = import(&app, &a, &rows).await;
    assert_eq!(
        (&again["imported"], &again["skipped"]),
        (&json!(1), &json!(1))
    );
    app.cleanup().await;
}

#[tokio::test]
async fn an_entry_of_several_imports_goes_when_all_are_reverted() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    let first = import(&app, &a, &bank_row("ticket")).await;
    let second = import(&app, &a, &bank_row("ticket 0099")).await;
    let found = get(&app, "transactions/duplicates").await;
    let rows = found["groups"][0]["transactions"].as_array().unwrap();
    merge(
        &app,
        &found,
        rows[0]["id"].as_str().unwrap(),
        &[rows[1]["id"].as_str().unwrap()],
    )
    .await
    .assert_status_ok();

    revert(&app, &first).await;
    assert_eq!(get(&app, "transactions").await["total"], 1);
    let mut again = Vec::new();
    for text in ["ticket", "ticket 0099"] {
        let run = import(&app, &a, &bank_row(text)).await;
        assert_eq!(run["skipped"], 1);
        again.push(run);
    }
    revert(&app, &second).await;
    revert(&app, &again[0]).await;
    assert_eq!(get(&app, "transactions").await["total"], 1);
    revert(&app, &again[1]).await;
    assert_eq!(get(&app, "transactions").await["total"], 0);
    app.cleanup().await;
}

#[tokio::test]
async fn different_date_columns_cannot_pair_separate_rows_of_the_same_file() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    let schemas = get(&app, "import-schemas").await;
    let builtin = schemas[0]["id"].as_str().unwrap();
    let mut schema: Value = app
        .server
        .post(&format!("{F}/import-schemas/{builtin}/clone"))
        .await
        .json();
    let corrected = schema["id"].as_str().unwrap().to_string();
    schema["date_column"] = json!(2);
    app.server
        .put(&format!("{F}/import-schemas/{corrected}"))
        .json(&schema)
        .await
        .assert_status_ok();
    // Each schema accepts just one row. Both describe the same amount
    // and date, but the tickets have different counterparty accounts.
    let rows = format!(
        "{}{}",
        bank_row("ticket").replace("05.03.26;05.03.26", "05.03.26;"),
        bank_row("ticket")
            .replace("05.03.26;05.03.26", ";05.03.26")
            .replace("DE2", "DE3")
    );
    let first = import_with(&app, &a, builtin, &rows).await;
    let second = import_with(&app, &a, &corrected, &rows).await;
    assert_eq!(first["imported"], 1, "{first}");
    assert_eq!(second["imported"], 1, "{second}");
    let found = get(&app, "transactions/duplicates").await;
    app.cleanup().await;
    assert_eq!(found["total"], 0, "{found}");
}

#[tokio::test]
async fn reverting_a_legacy_import_preserves_same_statement_protection() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    let rows = format!(
        "{}{}",
        bank_row("ticket"),
        bank_row("ticket").replace("DE2", "DE3")
    );
    let run = import(&app, &a, &rows).await;
    assert_eq!(run["imported"], 2);
    // Simulate records created before either form of statement history.
    use mongodb::bson::{doc, Document};
    app.db
        .collection::<Document>("finance_transactions")
        .update_many(doc! {}, doc! {"$unset":{"statement_rows":""}})
        .await
        .unwrap();
    for _ in 0..2 {
        let manual = entry(&app, &a, -999, "Shop / ticket").await;
        let found = get(&app, "transactions/duplicates").await;
        let imported = found["groups"][0]["transactions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["source_ref"].is_string())
            .unwrap()["id"]
            .as_str()
            .unwrap();
        merge(&app, &found, &manual, &[imported])
            .await
            .assert_status_ok();
    }
    assert_eq!(get(&app, "transactions/duplicates").await["total"], 0);
    revert(&app, &run).await;
    assert_eq!(get(&app, "transactions/duplicates").await["total"], 0);
    // Separate reimports add new history without erasing the original run.
    for row in [bank_row("ticket"), bank_row("ticket").replace("DE2", "DE3")] {
        assert_eq!(import(&app, &a, &row).await["skipped"], 1);
    }
    assert_eq!(get(&app, "transactions").await["total"], 2);
    let after = get(&app, "transactions/duplicates").await;
    app.cleanup().await;
    assert_eq!(after["total"], 0, "{after}");
}

async fn schema_with(app: &TestApp, field: &str, value: Value) -> String {
    let schemas = get(app, "import-schemas").await;
    let builtin = schemas[0]["id"].as_str().unwrap();
    let mut schema: Value = app
        .server
        .post(&format!("{F}/import-schemas/{builtin}/clone"))
        .await
        .json();
    let id = schema["id"].as_str().unwrap().to_string();
    schema[field] = value;
    app.server
        .put(&format!("{F}/import-schemas/{id}"))
        .json(&schema)
        .await
        .assert_status_ok();
    id
}

async fn descriptions(app: &TestApp) -> Vec<String> {
    let mut found: Vec<String> = get(app, "transactions").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["description"].as_str().unwrap().to_string())
        .collect();
    found.sort();
    found
}

#[tokio::test]
async fn rows_that_shared_a_reference_have_duplicates_after_a_corrected_import() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    let schemas = get(&app, "import-schemas").await;
    let builtin = schemas[0]["id"].as_str().unwrap();
    // The mandate stays the same for every payment to the gym.
    let by_mandate = schema_with(&app, "bank_ref_column", json!(6)).await;
    let row = |day: &str, amount: &str| {
        format!(
            "DE1;{day}.03.26;{day}.03.26;LASTSCHRIFT;gym;;M7;;;;;Shop;DE2;X;-{amount};EUR;Umsatz gebucht\n"
        )
    };
    let rows = format!("{}{}", row("05", "9,99"), row("12", "12,50"));
    let first = import_with(&app, &a, &by_mandate, &rows).await;
    assert_eq!(first["imported"], 1);
    assert_eq!(first["skipped"], 0);
    assert_eq!(first["errors"], 1);
    assert_eq!(first["error_details"][0]["line"], 3);
    let second = import_with(&app, &a, builtin, &rows).await;
    assert_eq!(second["imported"], 2);
    assert_eq!(get(&app, "transactions/duplicates").await["total"], 1);
    app.cleanup().await;
}

#[tokio::test]
async fn reverting_an_import_keeps_what_another_one_lists() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    let rows = |texts: &[&str]| texts.iter().map(|t| bank_row(t)).collect::<String>();
    let first = import(&app, &a, &rows(&["breakfast", "ticket"])).await;
    let second = import(&app, &a, &rows(&["ticket", "lunch"])).await;
    let third = import(&app, &a, &rows(&["ticket"])).await;

    revert(&app, &third).await;
    assert_eq!(get(&app, "transactions").await["total"], 3);
    revert(&app, &first).await;
    assert_eq!(descriptions(&app).await, ["Shop / lunch", "Shop / ticket"]);
    revert(&app, &second).await;
    assert_eq!(get(&app, "transactions").await["total"], 0);
    app.cleanup().await;
}

#[tokio::test]
async fn reverting_a_misread_import_leaves_the_corrected_one() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    let corrected = schema_with(&app, "encoding", json!("utf-8")).await;
    let rows = format!("{}{}", bank_row("Bücher"), bank_row("Books"));
    let first = import(&app, &a, &rows).await;
    import_with(&app, &a, &corrected, &rows).await;
    revert(&app, &first).await;
    assert_eq!(descriptions(&app).await, ["Shop / Books", "Shop / Bücher"]);
    app.cleanup().await;
}

fn assert_reference_conflict(result: &Value) {
    assert_eq!(result["errors"], 1, "{result}");
    assert_eq!(result["imported"], 0);
    assert_eq!(result["skipped"], 0);
    assert!(result["error_details"][0]["message"]
        .as_str()
        .unwrap()
        .contains("different date or amount"));
}

#[tokio::test]
async fn corrected_sign_requires_review_and_retry_instead_of_inheriting_wrong_amount() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    let builtin = get(&app, "import-schemas").await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let wrong = schema_with(&app, "amount_sign_convention", json!("positive_debit")).await;
    let rows = bank_row("ticket");
    let first = import_with(&app, &a, &wrong, &rows).await;
    let second = import_with(&app, &a, &builtin, &rows).await;
    assert_reference_conflict(&second);
    assert_eq!(
        get(&app, "transactions").await["items"][0]["amount_minor"],
        999
    );
    revert(&app, &first).await;
    assert_eq!(get(&app, "transactions").await["total"], 0);
    assert_eq!(import_with(&app, &a, &builtin, &rows).await["imported"], 1);
    assert_eq!(
        get(&app, "transactions").await["items"][0]["amount_minor"],
        -999
    );
    app.cleanup().await;
}

#[tokio::test]
async fn reused_mandate_cannot_claim_a_different_payment_or_merged_alias() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    let schema = schema_with(&app, "bank_ref_column", json!(6)).await;
    let row = |day: &str, amount: &str| {
        format!("DE1;{day}.03.26;{day}.03.26;LASTSCHRIFT;gym;;M7;;;;;Shop;DE2;X;-{amount};EUR;Umsatz gebucht\n")
    };
    let first = import_with(&app, &a, &schema, &row("05", "9,99")).await;
    for other in [row("12", "12,50"), row("12", "9,99"), row("05", "12,50")] {
        assert_reference_conflict(&import_with(&app, &a, &schema, &other).await);
    }
    revert(&app, &first).await;
    assert_eq!(get(&app, "transactions").await["total"], 0);
    let manual = entry(&app, &a, -999, "Gym").await;
    import_with(&app, &a, &schema, &row("05", "9,99")).await;
    let preview = get(&app, "transactions/duplicates").await;
    let imported = preview["groups"][0]["transactions"][1]["id"]
        .as_str()
        .unwrap();
    merge(&app, &preview, &manual, &[imported])
        .await
        .assert_status_ok();
    assert_reference_conflict(&import_with(&app, &a, &schema, &row("12", "12,50")).await);
    assert_eq!(
        import_with(&app, &a, &schema, &row("05", "9,99")).await["skipped"],
        1
    );
    app.cleanup().await;
}

#[tokio::test]
async fn repeated_payment_uses_original_bank_values_and_preserves_edits() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    let rows = bank_row("ticket");
    let first = import(&app, &a, &rows).await;
    let list = get(&app, "transactions").await;
    let id = list["items"][0]["id"].as_str().unwrap();
    app.server
        .put(&format!("{F}/transactions/{id}"))
        .json(&json!({"amount_minor":-850,"date":"2026-03-06","notes":"edited"}))
        .await
        .assert_status_ok();
    let second = import(&app, &a, &rows).await;
    assert_eq!(second["skipped"], 1);
    revert(&app, &first).await;
    let after = get(&app, "transactions").await;
    assert_eq!(after["items"][0]["amount_minor"], -850);
    assert_eq!(after["items"][0]["notes"], "edited");
    revert(&app, &second).await;
    assert_eq!(get(&app, "transactions").await["total"], 0);
    app.cleanup().await;
}

#[tokio::test]
async fn failed_final_write_leaves_reversible_run_that_cannot_inherit_payments() {
    use mongodb::bson::doc;
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    let rows = bank_row("ticket");
    let first = import(&app, &a, &rows).await;
    // Allow the pending record and transaction writes, reject finalization.
    app.db
        .run_command(
            doc! {"collMod":"finance_import_runs","validator":{"summary.skipped_duplicate":0}},
        )
        .await
        .unwrap();
    let failed = import(&app, &a, &format!("{rows}{}", bank_row("lunch"))).await;
    assert!(failed["error"].is_string(), "{failed}");
    let runs = get(&app, "imports").await;
    let pending = runs
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["status"] == "pending")
        .unwrap();
    assert_eq!(get(&app, "transactions").await["total"], 2);
    revert(&app, &first).await;
    assert_eq!(descriptions(&app).await, ["Shop / lunch"]);
    revert(&app, &json!({"run_id":pending["id"]})).await;
    assert_eq!(get(&app, "transactions").await["total"], 0);
    app.cleanup().await;
}

#[tokio::test]
async fn missing_or_other_account_run_cannot_inherit_payments() {
    use mongodb::bson::{doc, oid::ObjectId, Document};
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    let b = account(&app, "Other").await;
    let rows = bank_row("ticket");
    let first = import(&app, &a, &rows).await;
    let other = import(&app, &b, &rows).await;
    let other_id = ObjectId::parse_str(other["run_id"].as_str().unwrap()).unwrap();
    // Simulate an interrupted older import and an unrelated run id.
    app.db
        .collection::<Document>("finance_transactions")
        .update_one(
            doc! {"account_id":ObjectId::parse_str(&a).unwrap()},
            doc! {"$push":{"statement_rows":{"$each":[
                {"file_sha256":"old","line":2,"import_run_id":ObjectId::new()},
                {"file_sha256":"other","line":2,"import_run_id":other_id}
            ]}}},
        )
        .await
        .unwrap();
    revert(&app, &first).await;
    let list = get(&app, "transactions").await;
    assert_eq!(list["total"], 1);
    assert_eq!(list["items"][0]["account_id"], b);
    app.cleanup().await;
}

/// Imports made by 0.3.2 and earlier recorded no statement history.
async fn forget_history(app: &TestApp) {
    use mongodb::bson::{doc, Document};
    app.db
        .collection::<Document>("finance_transactions")
        .update_many(
            doc! {},
            doc! {"$unset": {"statement_rows": "", "merged_imports": ""}},
        )
        .await
        .unwrap();
}

async fn change_date(app: &TestApp) {
    let list = get(app, "transactions").await;
    let id = list["items"][0]["id"].as_str().unwrap();
    app.server
        .put(&format!("{F}/transactions/{id}"))
        .json(&json!({"date": "2026-03-04"}))
        .await
        .assert_status_ok();
}

/// Merges the only imported entry into one entered two days earlier.
async fn merge_into_earlier_entry(app: &TestApp, account: &str) {
    let body = json!({"account_id": account, "date": "2026-03-03", "amount_minor": -999, "description": "Train"});
    let manual = create(app, "transactions", body).await;
    let found = get(app, "transactions/duplicates?days=3").await;
    let group = &found["groups"][0];
    let imported = group["transactions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .find(|id| *id != manual)
        .unwrap();
    app.server
        .post(&format!("{F}/transactions/merge"))
        .json(&json!({"merges": [{"keep_id": manual, "remove_ids": [imported], "days": 3, "revisions": group["revisions"]}]}))
        .await
        .assert_status_ok();
}

#[tokio::test]
async fn an_older_import_that_was_edited_or_merged_is_still_recognized() {
    for merged in [false, true] {
        let app = TestApp::new().await;
        app.register_and_login("alice").await;
        let a = account(&app, "Account").await;
        let wrong = schema_with(&app, "amount_sign_convention", json!("positive_debit")).await;
        let rows = bank_row("ticket");
        import(&app, &a, &rows).await;
        forget_history(&app).await;
        if merged {
            merge_into_earlier_entry(&app, &a).await;
        } else {
            change_date(&app).await;
        }
        let before = get(&app, "transactions").await["items"][0]["date"].clone();
        for _ in 0..2 {
            let again = import(&app, &a, &rows).await;
            assert_eq!(
                (&again["skipped"], &again["errors"]),
                (&json!(1), &json!(0))
            );
        }
        // The bank's values are known from now on.
        assert_reference_conflict(&import_with(&app, &a, &wrong, &rows).await);
        let after = get(&app, "transactions").await;
        assert_eq!(after["total"], 1);
        assert_eq!(after["items"][0]["date"], before);
        app.cleanup().await;
    }
}

#[tokio::test]
async fn a_bank_reference_alone_does_not_claim_an_edited_older_payment() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    let schema = schema_with(&app, "bank_ref_column", json!(6)).await;
    let row = |day: &str| {
        format!("DE1;{day}.03.26;{day}.03.26;LASTSCHRIFT;gym;;M7;;;;;Shop;DE2;X;-9,99;EUR;Umsatz gebucht\n")
    };
    import_with(&app, &a, &schema, &row("05")).await;
    forget_history(&app).await;
    change_date(&app).await;
    let other = import_with(&app, &a, &schema, &row("12")).await;
    assert_reference_conflict(&other);
    assert!(other["error_details"][0]["message"]
        .as_str()
        .unwrap()
        .contains("changed after its import"));
    app.cleanup().await;
}

#[tokio::test]
async fn a_merged_older_payment_keeps_its_booking_date_for_the_bank_reference() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    let schema = schema_with(&app, "bank_ref_column", json!(4)).await;
    let rows = bank_row("ticket");
    import_with(&app, &a, &schema, &rows).await;
    forget_history(&app).await;
    merge_into_earlier_entry(&app, &a).await;
    assert_eq!(import_with(&app, &a, &schema, &rows).await["skipped"], 1);
    app.cleanup().await;
}

#[tokio::test]
async fn description_edit_does_not_hide_a_legacy_sign_conflict() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    let builtin = get(&app, "import-schemas").await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let wrong = schema_with(&app, "amount_sign_convention", json!("positive_debit")).await;
    let rows = bank_row("ticket");
    let first = import_with(&app, &a, &wrong, &rows).await;
    forget_history(&app).await;
    let id = get(&app, "transactions").await["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    app.server
        .put(&format!("{F}/transactions/{id}"))
        .json(&json!({"description":"Train"}))
        .await
        .assert_status_ok();
    let second = import_with(&app, &a, &builtin, &rows).await;
    assert_reference_conflict(&second);
    revert(&app, &first).await;
    assert_eq!(get(&app, "transactions").await["total"], 0);
    assert_eq!(import_with(&app, &a, &builtin, &rows).await["imported"], 1);
    assert_eq!(
        get(&app, "transactions").await["items"][0]["amount_minor"],
        -999
    );
    app.cleanup().await;
}

#[tokio::test]
async fn promoting_a_legacy_import_preserves_its_booking_date() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    let schema = schema_with(&app, "bank_ref_column", json!(4)).await;
    let first = import_with(
        &app,
        &a,
        &schema,
        &bank_row("early").replace("05.03", "03.03"),
    )
    .await;
    let keep = get(&app, "transactions").await["items"][0]["id"].clone();
    let rows = bank_row("late");
    import_with(&app, &a, &schema, &rows).await;
    forget_history(&app).await;
    let found = get(&app, "transactions/duplicates?days=3").await;
    let g = &found["groups"][0];
    let remove = g["transactions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] != keep)
        .unwrap()["id"]
        .clone();
    app.server
        .post(&format!("{F}/transactions/merge"))
        .json(&json!({"merges": [{
            "keep_id": keep, "remove_ids": [remove], "days": 3, "revisions": g["revisions"]
        }]}))
        .await
        .assert_status_ok();
    revert(&app, &first).await;
    let ledger = get(&app, "transactions").await;
    assert!(ledger["items"][0]["date"]
        .as_str()
        .unwrap()
        .starts_with("2026-03-03"));
    let again = import_with(&app, &a, &schema, &rows).await;
    assert_eq!(again["skipped"], 1, "{again}");
    app.cleanup().await;
}

#[tokio::test]
async fn repeated_legacy_amount_edits_preserve_the_first_known_amount() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = account(&app, "Account").await;
    let rows = bank_row("ticket");
    import(&app, &a, &rows).await;
    forget_history(&app).await;
    let list = get(&app, "transactions").await;
    let id = list["items"][0]["id"].as_str().unwrap();
    for amount in [-900, -800] {
        app.server
            .put(&format!("{F}/transactions/{id}"))
            .json(&json!({"amount_minor": amount}))
            .await
            .assert_status_ok();
    }
    assert_eq!(import(&app, &a, &rows).await["skipped"], 1);
    let after = get(&app, "transactions").await;
    assert_eq!(after["items"][0]["amount_minor"], -800);
    app.cleanup().await;
}
