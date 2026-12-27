# Uncloud — Testing Guide

## Strategy

API integration tests run against a real MongoDB instance managed by Docker via the
`testcontainers` crate. Each test function gets a fresh database (UUID-named); the
Docker container itself is started once per test binary and reused across tests in
that run.

File storage uses a `TempDir` per `TestApp` instance, so every test runs against its
own isolated directory.

The processing pipeline is disabled in tests (no processors registered) to prevent
background thumbnail tasks from racing test assertions.

## Running Tests

```bash
# Requires Docker to be running
cargo test -p uncloud-server
```

Docker must be accessible without `sudo` (user should be in the `docker` group).

```bash
# Logic of the web frontend; its own target directory keeps it from
# rebuilding what `dx` builds
CARGO_TARGET_DIR=target/uc-webtest cargo test -p uncloud-web
```

Browser tests (Playwright) live in `tests/playwright/`. `./tests/playwright/run.sh`
starts a temporary server and runs all of them; `BASE_URL`, `MONGO_URI` and
`MONGO_DB` point `npx playwright test` at a server that is already running. Use a
throwaway database, because the tests register a user and make it an admin.

`file-manager.spec.ts` covers the item menu, uploads, the text editor, dialogs and
duplicates; `shares.spec.ts`, `gallery.spec.ts` and `music.spec.ts` their pages.
`helpers/files.ts` creates files, folders, images and sounds.

The mail browser tests are skipped unless they are given a mail server, and the
Uncloud server they talk to needs `secrets.master_key` in its config:

```bash
docker run --rm -p 3143:3143 -p 3025:3025 \
  -e GREENMAIL_OPTS='-Dgreenmail.setup.test.all -Dgreenmail.hostname=0.0.0.0 -Dgreenmail.users.login=email' \
  greenmail/standalone:2.1.5
MAIL_IMAP_PORT=3143 MAIL_SMTP_PORT=3025 npx playwright test mail
```

## Test Structure

```
crates/uncloud-server/
  src/
    lib.rs                ← library crate; exports AppState + all modules
    main.rs               ← binary entry point only
  tests/
    common/
      mod.rs              ← TestApp helper (container, TempDir, TestServer)
    auth.rs               ← Authentication tests (login/logout/sessions)
    auth_e2e.rs           ← Extended auth: registration modes, password change, admin user lifecycle
    access_control.rs     ← Credential limits: OAuth scopes, disabled users, password change, TOTP
    device_sign_in.rs     ← How the native sync engine stays signed in, with and without TOTP
    shares.rs             ← Public share links: anonymous access, passwords, folder browsing, limits
    files.rs              ← File upload/download/CRUD + duplicate-name constraints
    upload_streaming.rs   ← Streamed single-request uploads: integrity, temp cleanup on failure, client disconnect
    folders.rs            ← Folder management tests
    shared_folders.rs     ← What people a folder is shared with may see, move, delete and configure
    playlists.rs          ← Playlist tracks: access, order
    duplicates.rs         ← Duplicate report names the copies and nothing else in their folders
    sync.rs               ← Sync strategy tests (effective_strategy, sync/tree)
    sync_engine.rs        ← End-to-end two-way sync algorithm tests (uncloud-sync against a real server)
    storage_integrity.rs  ← Trash, versions, moves, purges and chunked uploads never lose or overwrite content
    s3_api.rs             ← S3-compatible API driven by the official AWS SDK
    storage_migration.rs  ← Offline `migrate` subcommand: idempotency, hash verification, version archives, cleanup
    storage_s3.rs         ← S3Storage backend against a MinIO container
    storage_sftp.rs       ← SftpStorage backend (password + private-key auth, TOFU host-key pinning)
    finance_*.rs          ← CSV import, categories, rules, balance checks and settlements
    mail.rs               ← Mail sync, reading and forwarding against a GreenMail container
    backup.rs             ← Backup commands end to end (init, create, check, restore) and dump round-trip
```

## Dependencies (dev)

| Crate | Purpose |
|---|---|
| `testcontainers` | Start/stop Docker containers from Rust |
| `axum-test` | In-process TestServer with cookie jar |
| `tempfile` | Isolated storage directories per test |

## Coverage

### Authentication (`tests/auth.rs`)

| Test | Route | Expected |
|---|---|---|
| `register_success` | `POST /api/auth/register` | 201 + user fields |
| `register_duplicate_username` | `POST /api/auth/register` | 409 |
| `register_duplicate_email` | `POST /api/auth/register` | 409 |
| `register_short_password` | `POST /api/auth/register` | 400 |
| `login_success` | `POST /api/auth/login` | 200 + session cookie |
| `login_wrong_password` | `POST /api/auth/login` | 401 |
| `login_unknown_user` | `POST /api/auth/login` | 401 |
| `me_authenticated` | `GET /api/auth/me` | 200 + current user |
| `me_unauthenticated` | `GET /api/auth/me` | 401 |
| `logout_clears_session` | `POST /api/auth/logout` | 204; /me → 401 after |
| `session_list` | `GET /api/auth/sessions` | includes current session |
| `revoke_session` | `DELETE /api/auth/sessions/{id}` | 204; /me → 401 after |

### Files (`tests/files.rs`)

| Test | Route | Expected |
|---|---|---|
| `upload_creates_file` | `POST /api/uploads/simple` | 201; appears in listing |
| `download_returns_content` | `GET /api/files/{id}/download` | bytes match upload |
| `rename_file` | `PUT /api/files/{id}` | new name in listing |
| `delete_file` | `DELETE /api/files/{id}` | 204; absent from listing |
| `user_isolation` | `GET /api/files/{id}` | user B gets 404 for user A's file |
| `auth_required` | all file routes | 401 without session cookie |

### Streaming uploads (`tests/upload_streaming.rs`)

`POST /api/uploads/simple` and `POST /api/files/{id}/content` stream the body into a storage temp file. Every test except the ignored memory one ends by asserting the backend's `.tmp/` directory is empty.

| Test | Behaviour |
|---|---|
| `simple_upload_stores_multi_megabyte_body_intact` | 9 MiB upload: size, SHA-256, blob on disk, download, `used_bytes`, audit event |
| `simple_upload_resolves_folder_named_after_the_file_part` | `parent_id` sent after `file` still lands under the folder |
| `simple_upload_accepts_empty_file` | zero-byte upload still creates a file |
| `content_update_stores_multi_megabyte_body_and_archives_previous` | 9 MiB replacement: new size/checksum, previous content downloadable as version 1 |
| `quota_exceeded_upload_leaves_no_temp_and_no_file` | 403; no temp, no blob, no record, `used_bytes` unchanged |
| `duplicate_name_upload_leaves_no_temp_and_keeps_existing_content` | 409; existing blob untouched |
| `upload_to_missing_folder_leaves_no_temp` | 404 |
| `upload_without_file_part_is_rejected` | 400 |
| `content_update_without_a_file_is_rejected_and_keeps_existing_content` | 400; no version created |
| `upload_into_folder_pinned_to_another_storage_lands_there` | two local storages; body staged on the default, committed to the pinned one (and directly when `parent_id` comes first) |
| `chunked_simple_upload_without_content_length_arrives_intact` | real HTTP, chunked transfer encoding, 11 MiB in ~48 KiB frames |
| `chunked_content_update_without_content_length_arrives_intact` | same for content replacement |
| `disconnect_during_simple_upload_leaves_no_temp_and_no_file` | client abandons the request after 6 MiB; temp removed |
| `disconnect_during_content_update_keeps_existing_content` | same for content replacement; current content and version list unchanged |
| `disconnect_after_a_complete_body_never_leaves_a_half_replaced_file` | client disconnects at 40 points around the replacement; content, checksum and version list always agree |
| `large_upload_does_not_grow_resident_memory` (`#[ignore]`, Linux) | 256 MiB upload must grow peak RSS by less than 48 MiB |

The ignored memory test writes 256 MiB to the temp dir; run it with:

```bash
cargo test -p uncloud-server --test upload_streaming -- --ignored large_upload --nocapture
```

`storage::staging` also has unit tests (`cargo test -p uncloud-server --lib staging`) for the hash/size bookkeeping across append-buffer flushes, replace-on-commit, cross-storage commit, and temp removal on drop.

### Folders (`tests/folders.rs`)

| Test | Route | Expected |
|---|---|---|
| `create_folder` | `POST /api/folders` | 201; appears in listing |
| `folder_breadcrumb` | `GET /api/folders/{id}/breadcrumb` | correct ancestor chain |
| `nested_folders` | `POST /api/folders` twice | parent/child relationship |
| `delete_folder` | `DELETE /api/folders/{id}` | 204; absent from listing |

### Sync (`tests/sync.rs`)

| Test | Route | Expected |
|---|---|---|
| `default_effective_strategy` | `GET /api/folders/{id}` | `effective_strategy` = TwoWay |
| `explicit_strategy_roundtrip` | `PUT /api/folders/{id}` | stored strategy returned |
| `child_inherits_parent_strategy` | `GET /api/folders/{child_id}` | inherits parent's value |
| `effective_strategy_route` | `GET /api/folders/{id}/effective-strategy` | resolves correctly |
| `sync_tree_structure` | `GET /api/sync/tree` | all user folders present |

### Auth (extended, `tests/auth_e2e.rs`)

Covers registration modes (`open` / `disabled` / `approval` / `invite_only`), the `pending` user lifecycle, login by email, change-password, and admin-side user management (list/create/reset-password/change-role). Exercises the `auth.registration` config switch and the admin endpoints under `/api/admin/users/...`.

### Access control (`tests/access_control.rs`)

Checks that credentials end when they should and reach no further than intended: OAuth-scoped tokens are refused outside the file routes, a disabled user's API tokens stop working, a password change ends every other session, usernames cannot escape the storage root, and TOTP covers setup, login, single-use recovery codes, disabling with a recovery code and the attempt limit.

### Public shares (`tests/shares.rs`)

Opens share links as an anonymous visitor: file view and download, password protection (including that one share's grant does not open another), folder browsing without access to anything outside the shared folder, the download limit under parallel requests, and links to trashed or unshared items.

### Tasks (`tests/tasks.rs`)

Two users in one project: who may edit, comment and manage members, what happens to the tasks of a removed member, references to sections, parents and assignees of other projects, repeat rules (validation, removal, overdue tasks, the caller's date), and which events reach whom.

### Shopping (`tests/shopping.rs`)

Shared lists from both sides (who owns what, leaving, live events), duplicate names, adding a bought item again, quantities, and category or shop changes reaching items and shops.

### Native sign-in (`tests/device_sign_in.rs`)

Drives `Client::sign_in` against a real server with an in-memory credential store: a TOTP account syncs and survives the end of its session, a stored password is traded for a credential that still works after TOTP is enabled, a revoked credential or a password alone asks for a new sign-in, an outage or a locked keyring keeps the credential, and a session renewed by somebody else is picked up instead of renewed twice.

### Sync engine (`tests/sync_engine.rs`)

End-to-end coverage of the two-way sync algorithm in `uncloud-sync` against a real `TestApp` server.

| Test | Behaviour |
|---|---|
| `upload_local_file_appears_on_server` | local create → server upload |
| `modify_local_file_updates_server` | local edit → server new version |
| `server_file_downloads_to_local` | server upload → local mirror |
| `server_file_in_inherit_folder_downloads_to_local` | inherited TwoWay strategy still pulls |
| `server_file_in_nested_inherit_folders_downloads` | inheritance walks the chain |
| `server_delete_removes_local_file` | server delete → local removal |
| `conflict_creates_copy` | both sides edited → conflict copy retains both |
| `do_not_sync_folder_skips_download` | DoNotSync prevents pulls |
| `server_to_client_folder_blocks_local_upload` | one-way strategy enforced |
| `idempotent_sync` | second run is a no-op |
| `two_clients_share_files` | bidirectional propagation between two engines |
| `local_folder_rename_renames_server_folder` | local rename → server rename in place, ids kept, nothing re-uploaded |
| `large_file_round_trips_between_clients` | a multi-megabyte file is uploaded and downloaded as a stream and arrives intact |
| `sync_tree_reports_content_checksums` | the tree carries each file's SHA-256, used to fill in journal rows that predate checksums |
| `local_folder_rename_and_move_reach_second_client` | incoming rename/move relocates nested contents and empty folders without recreating the old remote name |
| `local_folder_delete_removes_server_folder_once_confirmed` | local folder delete → one cascading server delete after confirmation |

The engine's deletion, restore and rename rules are covered in more depth by `crates/uncloud-sync/tests/` (`local_deletion_tracking.rs`, `client_creates_local.rs`), which run against an in-process fake server and need no containers: `cargo test -p uncloud-sync`.

Regression coverage includes interrupted copy moves with edits at either location or both, error cleanup and manual resolution of ambiguous copies after a kill (including shortened and empty destination edits), a killed re-copy over a destination that still holds the synced content being redone, files an interrupted copy never carried being downloaded again instead of deleted on the server, unlisted destination files and folders requiring confirmed absence before their rows are forgotten, a native directory that permits direct file access but not enumeration, a stuck move not being re-read on every run, a recovered move leaving files without a recorded checksum alone, same-mtime edits after a failed recovery, restart after a failed move-completion transaction including missing-row cleanup, folders a copy cannot carry in full (symlinks, files the walk did not list), source edits that preserve mtimes, case-only renames on a backend that needs a temporary name, swapped folders with subfolders, rejection of unrelated destinations for empty folders, repeated custom-path remapping across restarts and the release of retired paths, leftover download files in a folder the server deleted, a conflict copy that cannot be written, and uploads that declare their length. Filesystem tests check staging-file isolation and sweeping, a copy replacing its destination in one step, permission bits surviving a download, and what a copy would leave behind; journal tests check atomic retirement of old mapping paths and atomic completion of missing-row cleanup, paths, mtimes, and move intents, with failures injected at every stage.

### Storage migration (`tests/storage_migration.rs`)

Covers the offline `uncloud-server migrate` subcommand. Asserts idempotency, hash-verify failure handling, version-archive co-migration, source delete after the atomic pointer flip, repin of pinned folders, and orphan cleanup (incl. version blobs).

### S3 backend (`tests/storage_s3.rs`)

Runs `S3Storage` against a `MinIO` testcontainer. Covers write/read/delete round-trip, range reads, the temp-upload finalize sequence, reading a temp back before finalize, rename+archive_version, key scanning, and fast-fail behaviour against a missing bucket.

### SFTP backend (`tests/storage_sftp.rs`)

Runs `SftpStorage` against an `atmoz/sftp` testcontainer. Covers password auth and private-key auth, range reads, temp-upload finalize (including finalizing over an existing file), reading a temp back before finalize, rename+archive, key scanning, and the TOFU host-key pin: first connect records the key in `sftp_host_keys`; subsequent connects validate against the pinned key.

### Backup (`tests/backup.rs`)

`second_snapshot_has_changes_of_the_same_size` runs the real `backup init`, `create`, `check` and `restore` commands against a repository on local disk: a second snapshot must contain a new text and a move that leave all sizes unchanged, and `check --read-data` must fail once the repository is damaged.

The document-level dump tests (`dump_roundtrips_real_documents_via_ejson`, `dump_all_writes_manifest_with_counts`, …) are marked `#[ignore]`; run them with:

```bash
cargo test -p uncloud-server --test backup -- --ignored
```

SFTP, S3 and REST repositories, `prune`, and repositories written by an older release are only checked by hand, when `rustic_core` or `rustic_backend` is updated.

### Desktop app (`crates/uncloud-desktop/src/`)

Unit tests for the startup auto-login policy: the retry schedule (`auto_login_retry_delay_doubles_to_a_minute`) and which login errors end the retries (`only_a_refusal_of_the_credentials_ends_auto_login`).

`reading_the_folder_is_not_a_change` (`file_watcher.rs`) checks that the filesystem watcher reports writes but not reads, so that a sync does not trigger the next one.

```bash
cargo test -p uncloud-desktop --lib
```

The retry loop itself is checked by hand: run the debug binary on a private session bus (`dbus-run-session`) with no Secret Service provider and no server, then start both late.
