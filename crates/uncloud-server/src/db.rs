use crate::config::{DatabaseConfig, SyncAuditConfig};
use crate::error::{AppError, Result};
use mongodb::{options::IndexOptions, Client, Database, IndexModel};

pub async fn connect(config: &DatabaseConfig) -> Result<Database> {
    let client = Client::with_uri_str(&config.uri)
        .await
        .map_err(|e| AppError::Internal(format!("Failed to connect to MongoDB: {}", e)))?;

    // Verify connection
    client
        .database("admin")
        .run_command(mongodb::bson::doc! { "ping": 1 })
        .await
        .map_err(|e| AppError::Internal(format!("Failed to ping MongoDB: {}", e)))?;

    let db = client.database(&config.name);

    tracing::info!("Connected to MongoDB database: {}", config.name);

    Ok(db)
}

pub async fn setup_indexes(db: &Database) -> Result<()> {
    // Users indexes
    let users = db.collection::<mongodb::bson::Document>("users");
    users
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "username": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    // Drop the old non-partial email index if it exists, then create a partial
    // unique index that only covers documents where email is a non-null string.
    // This allows multiple users to have no email (null) without collisions.
    let _ = users.drop_index("email_1").await;
    users
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "email": 1 })
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(mongodb::bson::doc! {
                            "email": { "$type": "string" }
                        })
                        .build(),
                )
                .build(),
        )
        .await?;

    // Sessions indexes
    let sessions = db.collection::<mongodb::bson::Document>("sessions");
    sessions
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "token": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    sessions
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "user_id": 1 })
                .build(),
        )
        .await?;
    sessions
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(std::time::Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;

    // Long-lived native-device credentials. The raw refresh secret never
    // reaches MongoDB; only its SHA-256 hash is stored.
    let device_tokens = db.collection::<mongodb::bson::Document>("device_refresh_tokens");
    device_tokens
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "user_id": 1, "device_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    device_tokens
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "session_id": 1 })
                .build(),
        )
        .await?;
    device_tokens
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(std::time::Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;

    // Files indexes
    let files = db.collection::<mongodb::bson::Document>("files");
    files
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "parent_id": 1 })
                .build(),
        )
        .await?;
    files
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "storage_id": 1, "storage_path": 1 })
                .build(),
        )
        .await?;
    files
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! {
                    "parent_id": 1,
                    "deleted_at": 1,
                    "mime_type": 1,
                    "metadata.audio.title": 1,
                    "created_at": -1,
                })
                .build(),
        )
        .await?;
    files
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! {
                    "parent_id": 1,
                    "deleted_at": 1,
                    "mime_type": 1,
                    "metadata.audio.artist": 1,
                    "metadata.audio.album": 1,
                })
                .build(),
        )
        .await?;
    // Accelerates the duplicate-detection aggregation (one-pass `$group` on
    // checksum). Partial-filtered to live, non-empty files — the duplicate
    // pipeline ignores trash, soft-deletes, and empty-file hashes anyway.
    files
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "checksum_sha256": 1 })
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(mongodb::bson::doc! {
                            "deleted_at": mongodb::bson::Bson::Null,
                            "size_bytes": { "$gt": 0 },
                        })
                        .build(),
                )
                .build(),
        )
        .await?;
    // Live-file uniqueness — the on-disk layout (`{username}/{chain}/{name}`)
    // assumes one document per logical path. A *partial* index restricts
    // uniqueness to live (non-soft-deleted) rows so trash entries don't
    // block re-using a name. If creation fails, the most likely cause is
    // residual duplicates from before this constraint existed — run
    // `uncloud-server dedupe-files` once before re-starting.
    files
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "parent_id": 1, "name": 1 })
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(
                            mongodb::bson::doc! { "deleted_at": mongodb::bson::Bson::Null },
                        )
                        .build(),
                )
                .build(),
        )
        .await?;

    // Folders indexes
    //
    // Same shape as the files unique index above: a partial filter on
    // `deleted_at: null` so that soft-deleted (trashed) folders don't occupy
    // their (owner, parent, name) slot. Without the filter, a trashed folder
    // blocks any later attempt to recreate a folder with the same name —
    // notably during a storage rescan, where the import would E11000 on the
    // soft-deleted record. Older deployments may already have a non-partial
    // index under the same name; drop it before re-creating so MongoDB doesn't
    // reject the new options.
    let folders = db.collection::<mongodb::bson::Document>("folders");
    let _ = folders.drop_index("owner_id_1_parent_id_1_name_1").await;
    folders
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "parent_id": 1, "name": 1 })
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(
                            mongodb::bson::doc! { "deleted_at": mongodb::bson::Bson::Null },
                        )
                        .build(),
                )
                .build(),
        )
        .await?;

    // Shares indexes
    let shares = db.collection::<mongodb::bson::Document>("shares");
    shares
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "token": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    shares
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1 })
                .build(),
        )
        .await?;

    // Upload chunks indexes
    let upload_chunks = db.collection::<mongodb::bson::Document>("upload_chunks");
    upload_chunks
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "upload_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    upload_chunks
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "created_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(std::time::Duration::from_secs(24 * 60 * 60))
                        .build(),
                )
                .build(),
        )
        .await?;

    // Storages indexes
    let storages = db.collection::<mongodb::bson::Document>("storages");
    storages
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "name": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    // API tokens indexes
    let api_tokens = db.collection::<mongodb::bson::Document>("api_tokens");
    api_tokens
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "token_hash": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    api_tokens
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "user_id": 1 })
                .build(),
        )
        .await?;
    // Lookup OAuth-issued tokens by refresh token (sparse — only OAuth rows
    // have one).
    api_tokens
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "refresh_token_hash": 1 })
                .options(IndexOptions::builder().unique(true).sparse(true).build())
                .build(),
        )
        .await?;
    // List connected clients per user.
    api_tokens
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "user_id": 1, "client_id": 1 })
                .build(),
        )
        .await?;

    // OAuth client registrations
    let oauth_clients = db.collection::<mongodb::bson::Document>("oauth_clients");
    oauth_clients
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "client_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    // OAuth authorization codes — TTL on expires_at so consumed/expired rows
    // are cleaned up automatically.
    let oauth_codes = db.collection::<mongodb::bson::Document>("oauth_authorization_codes");
    oauth_codes
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "code_hash": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    oauth_codes
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(std::time::Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;

    // S3 credentials indexes
    let s3_creds = db.collection::<mongodb::bson::Document>("s3_credentials");
    s3_creds
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "access_key_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    s3_creds
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "user_id": 1 })
                .build(),
        )
        .await?;

    // Subsonic app passwords and numeric compatibility IDs.
    let subsonic_creds = db.collection::<mongodb::bson::Document>("subsonic_credentials");
    subsonic_creds
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "created_at": -1 })
                .build(),
        )
        .await?;

    let subsonic_ids = db.collection::<mongodb::bson::Document>("subsonic_ids");
    subsonic_ids
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "numeric_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    subsonic_ids
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "kind": 1, "internal_key": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    // SFTP host-key TOFU pin (one row per storage_id).
    let sftp_keys = db.collection::<mongodb::bson::Document>("sftp_host_keys");
    sftp_keys
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "storage_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    // Migration locks — singleton-by-scope guards against concurrent migrations
    // and against the server starting up while one is in progress.
    let migration_locks = db.collection::<mongodb::bson::Document>("migration_locks");
    migration_locks
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "scope": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    // Kept past their own 5-minute expiry: the TOTP throttle sums attempts over
    // every challenge a user received inside the window.
    let totp_challenges = db.collection::<mongodb::bson::Document>("totp_challenges");
    totp_challenges
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "created_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(std::time::Duration::from_secs(
                            crate::services::auth::TOTP_ATTEMPT_WINDOW_MINUTES as u64 * 60,
                        ))
                        .build(),
                )
                .build(),
        )
        .await?;

    // Backup locks — same singleton-by-scope shape; mutually exclusive with
    // migration_locks. Server refuses to start if either is held; backup and
    // migrate refuse to start if the other is held.
    let backup_locks = db.collection::<mongodb::bson::Document>("backup_locks");
    backup_locks
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "scope": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    // Apps indexes
    let apps = db.collection::<mongodb::bson::Document>("apps");
    apps.create_index(
        IndexModel::builder()
            .keys(mongodb::bson::doc! { "name": 1 })
            .options(IndexOptions::builder().unique(true).build())
            .build(),
    )
    .await?;

    // Webhooks indexes
    let webhooks = db.collection::<mongodb::bson::Document>("webhooks");
    webhooks
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "app_name": 1 })
                .build(),
        )
        .await?;
    webhooks
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "events": 1 })
                .build(),
        )
        .await?;

    // Shopping indexes
    let shopping_items = db.collection::<mongodb::bson::Document>("shopping_items");
    shopping_items
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "name": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    let shopping_lists = db.collection::<mongodb::bson::Document>("shopping_lists");
    shopping_lists
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "name": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    shopping_lists
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "shared_with": 1 })
                .build(),
        )
        .await?;

    let shopping_list_items = db.collection::<mongodb::bson::Document>("shopping_list_items");
    shopping_list_items
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "list_id": 1, "item_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    shopping_list_items
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "list_id": 1, "position": 1 })
                .build(),
        )
        .await?;

    // Shopping categories
    let shopping_categories = db.collection::<mongodb::bson::Document>("shopping_categories");
    shopping_categories
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "name": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    shopping_categories
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "position": 1 })
                .build(),
        )
        .await?;

    // Shops
    let shops = db.collection::<mongodb::bson::Document>("shops");
    shops
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "name": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    // Invites indexes
    let invites = db.collection::<mongodb::bson::Document>("invites");
    invites
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "token": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    invites
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(std::time::Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;

    // TOTP challenges indexes (short-lived, auto-expire)
    let totp_challenges = db.collection::<mongodb::bson::Document>("totp_challenges");
    totp_challenges
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "token": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    totp_challenges
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(std::time::Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;

    // Folder shares indexes
    let folder_shares = db.collection::<mongodb::bson::Document>("folder_shares");
    folder_shares
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "folder_id": 1, "grantee_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    folder_shares
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "grantee_id": 1 })
                .build(),
        )
        .await?;
    folder_shares
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1 })
                .build(),
        )
        .await?;

    // Task projects indexes
    let task_projects = db.collection::<mongodb::bson::Document>("task_projects");
    task_projects
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1 })
                .build(),
        )
        .await?;
    task_projects
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "members.user_id": 1 })
                .build(),
        )
        .await?;

    // Task sections indexes
    let task_sections = db.collection::<mongodb::bson::Document>("task_sections");
    task_sections
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "project_id": 1, "position": 1 })
                .build(),
        )
        .await?;

    // Tasks indexes
    let tasks = db.collection::<mongodb::bson::Document>("tasks");
    tasks
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "project_id": 1, "status": 1, "position": 1 })
                .build(),
        )
        .await?;
    tasks
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "project_id": 1, "section_id": 1, "position": 1 })
                .build(),
        )
        .await?;
    tasks
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "parent_task_id": 1 })
                .build(),
        )
        .await?;
    tasks
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "assignee_id": 1, "due_date": 1 })
                .build(),
        )
        .await?;
    tasks
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "due_date": 1, "status": 1 })
                .build(),
        )
        .await?;

    // Task comments indexes
    let task_comments = db.collection::<mongodb::bson::Document>("task_comments");
    task_comments
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "task_id": 1, "created_at": 1 })
                .build(),
        )
        .await?;

    // Task labels indexes
    let task_labels = db.collection::<mongodb::bson::Document>("task_labels");
    task_labels
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "project_id": 1 })
                .build(),
        )
        .await?;

    // Finance tracker indexes
    let finance_accounts = db.collection::<mongodb::bson::Document>("finance_accounts");
    finance_accounts
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "name": 1 })
                .build(),
        )
        .await?;
    // Partial unique index: at most one account per (owner, IBAN) so the
    // CSV importer can use IBAN as a stable account key. Accounts without
    // an IBAN are unaffected.
    finance_accounts
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "iban": 1 })
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(mongodb::bson::doc! {
                            "iban": { "$type": "string" }
                        })
                        .build(),
                )
                .build(),
        )
        .await?;

    let finance_categories = db.collection::<mongodb::bson::Document>("finance_categories");
    finance_categories
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "name": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    finance_categories
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "parent_id": 1 })
                .build(),
        )
        .await?;

    let finance_transactions = db.collection::<mongodb::bson::Document>("finance_transactions");
    finance_transactions
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "account_id": 1, "date": -1 })
                .build(),
        )
        .await?;
    finance_transactions
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "date": -1 })
                .build(),
        )
        .await?;
    // (account_id, source_ref) UPSERT key for CSV import. Partial filter
    // so manual transactions with no source_ref coexist without colliding
    // on `null`.
    finance_transactions
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "account_id": 1, "source_ref": 1 })
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(mongodb::bson::doc! {
                            "source_ref": { "$type": "string" }
                        })
                        .build(),
                )
                .build(),
        )
        .await?;

    // Lets revert delete every transaction tied to a run in one pass.
    finance_transactions
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "import_run_id": 1 })
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(mongodb::bson::doc! {
                            "import_run_id": { "$type": "objectId" }
                        })
                        .build(),
                )
                .build(),
        )
        .await?;

    let finance_rules = db.collection::<mongodb::bson::Document>("finance_rules");
    finance_rules
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "priority": 1, "_id": 1 })
                .build(),
        )
        .await?;

    let finance_balance_snapshots =
        db.collection::<mongodb::bson::Document>("finance_balance_snapshots");
    finance_balance_snapshots
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "account_id": 1, "on_date": -1 })
                .build(),
        )
        .await?;

    let finance_settlements = db.collection::<mongodb::bson::Document>("finance_settlements");
    finance_settlements
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "status": 1, "opened_at": -1 })
                .build(),
        )
        .await?;
    finance_settlements
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "counterparty": 1, "currency": 1, "status": 1 })
                .build(),
        )
        .await?;
    finance_settlements
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "source_transaction_id": 1 })
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(mongodb::bson::doc! {
                            "source_transaction_id": { "$type": "objectId" }
                        })
                        .build(),
                )
                .build(),
        )
        .await?;

    let finance_settlement_entries =
        db.collection::<mongodb::bson::Document>("finance_settlement_entries");
    finance_settlement_entries
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "settlement_id": 1, "date": 1 })
                .build(),
        )
        .await?;

    let finance_import_runs = db.collection::<mongodb::bson::Document>("finance_import_runs");
    finance_import_runs
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "created_at": -1 })
                .build(),
        )
        .await?;
    finance_import_runs
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "account_id": 1, "created_at": -1 })
                .build(),
        )
        .await?;

    let finance_import_schemas = db.collection::<mongodb::bson::Document>("finance_import_schemas");
    finance_import_schemas
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "name": 1 })
                .build(),
        )
        .await?;
    // Partial unique key so we never seed the same builtin twice per user.
    finance_import_schemas
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "builtin_id": 1 })
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(mongodb::bson::doc! {
                            "builtin_id": { "$type": "string" }
                        })
                        .build(),
                )
                .build(),
        )
        .await?;

    // Mail client foundation indexes.
    let mail_accounts = db.collection::<mongodb::bson::Document>("mail_accounts");
    mail_accounts
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "email_address": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    let mail_identities = db.collection::<mongodb::bson::Document>("mail_identities");
    mail_identities
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "account_id": 1 })
                .build(),
        )
        .await?;
    mail_identities
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "account_id": 1, "email_address": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    let mail_folders = db.collection::<mongodb::bson::Document>("mail_folders");
    mail_folders
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "account_id": 1, "path": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    mail_folders
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "account_id": 1, "parent_path": 1 })
                .build(),
        )
        .await?;

    let mail_messages = db.collection::<mongodb::bson::Document>("mail_messages");
    mail_accounts
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "mail_storage_id": 1 })
                .build(),
        )
        .await?;
    mail_messages
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "account_id": 1, "folder_id": 1, "uid": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    mail_messages
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "account_id": 1, "folder_id": 1, "internal_date": -1 })
                .build(),
        )
        .await?;
    mail_messages
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "account_id": 1, "folder_id": 1, "flags": 1 })
                .build(),
        )
        .await?;
    mail_messages
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "mail_storage_id": 1 })
                .build(),
        )
        .await?;
    mail_messages
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "account_id": 1, "message_id": 1 })
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(mongodb::bson::doc! {
                            "message_id": { "$type": "string" }
                        })
                        .build(),
                )
                .build(),
        )
        .await?;

    let mail_attachments = db.collection::<mongodb::bson::Document>("mail_attachments");
    mail_attachments
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "message_id": 1 })
                .build(),
        )
        .await?;
    mail_attachments
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "storage_id": 1 })
                .build(),
        )
        .await?;

    let mail_drafts = db.collection::<mongodb::bson::Document>("mail_drafts");
    mail_drafts
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "account_id": 1, "updated_at": -1 })
                .build(),
        )
        .await?;
    mail_drafts
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "source_message_id": 1 })
                .build(),
        )
        .await?;

    let mail_draft_attachments = db.collection::<mongodb::bson::Document>("mail_draft_attachments");
    mail_draft_attachments
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "draft_id": 1, "created_at": 1 })
                .build(),
        )
        .await?;
    mail_draft_attachments
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "storage_id": 1 })
                .build(),
        )
        .await?;

    tracing::info!("Database indexes created successfully");
    Ok(())
}

/// Creates / refreshes the `sync_events` collection indexes. The TTL expiry
/// must match `SyncAuditConfig::retention_days`, so this is split out from
/// `setup_indexes` and called separately after the config is loaded.
pub async fn setup_sync_audit_indexes(db: &Database, cfg: &SyncAuditConfig) -> Result<()> {
    let sync_events = db.collection::<mongodb::bson::Document>("sync_events");

    sync_events
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "timestamp": -1 })
                .build(),
        )
        .await?;
    sync_events
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "path": 1 })
                .build(),
        )
        .await?;
    sync_events
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "owner_id": 1, "client_id": 1, "timestamp": -1 })
                .build(),
        )
        .await?;

    // TTL index. The retention may change at runtime via config — MongoDB
    // rejects create_index on an existing TTL with different expireAfterSeconds,
    // so drop-and-recreate if needed.
    let ttl_seconds = (cfg.retention_days as u64) * 86_400;
    let ttl_index_name = "timestamp_ttl";
    let _ = sync_events.drop_index(ttl_index_name).await;
    sync_events
        .create_index(
            IndexModel::builder()
                .keys(mongodb::bson::doc! { "timestamp": 1 })
                .options(
                    IndexOptions::builder()
                        .name(ttl_index_name.to_string())
                        .expire_after(std::time::Duration::from_secs(ttl_seconds))
                        .build(),
                )
                .build(),
        )
        .await?;

    Ok(())
}
