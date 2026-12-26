# Architecture

Repository layout, key conventions, storage design, API route summary, and config reference.

## Repository Layout

```
Uncloud/
  config.yaml                  ← runtime config (storage paths, auth, DB URI, apps, sync_audit)
  config.example.yaml
  build-desktop.sh             ← dx build → copy to src-frontend → cargo build desktop
  Cargo.toml                   ← workspace manifest
  crates/
    uncloud-common/
      src/
        lib.rs                 ← re-exports api::*, client::ApiClient
        client.rs              ← ApiClient (shared HTTP client type)
        validation.rs          ← input validation helpers
        api/                   ← shared request/response types
          auth.rs              ← LoginRequest, RegisterRequest, UserResponse, UserRole,
                                 ServerInfoResponse, RegistrationMode, TOTP types, InviteResponse
          files.rs             ← FileResponse, UploadInit/Complete, GalleryResponse
          folders.rs           ← FolderResponse, SyncStrategy
          folder_shares.rs     ← FolderShareResponse, SharePermission, Create/Update requests
          music.rs             ← TrackResponse, MusicArtistResponse, MusicAlbumResponse
          playlists.rs         ← PlaylistResponse, CreatePlaylist, PlaylistTrack
          shares.rs            ← ShareResponse, CreateShareRequest (public links)
          events.rs            ← ServerEvent enum + event payload structs
          search.rs            ← SearchResponse, SearchStatus
          versions.rs          ← VersionResponse
          shopping.rs          ← ShoppingList/Item/Category/Shop request/response types
          tasks.rs             ← TaskProjectResponse, TaskResponse, TaskLabelResponse,
                                 ProjectMember, ProjectView, RecurrenceRule, etc.
          sync_events.rs       ← SyncEventResponse, SyncOperation, SyncEventSource, SyncClientOs
          preferences.rs       ← UserPreferences, UpdatePreferencesRequest (dashboard_tiles)
          vault_recents.rs     ← RecentVaultEntry, AddRecentVaultRequest
    uncloud-server/
      src/
        main.rs                ← AppState, startup, trash auto-purge, sync-audit prune,
                                 demo cleanup, managed-app supervisor
        config.rs              ← Config struct, RegistrationMode, AppsConfig (managed apps)
        db.rs                  ← MongoDB connection + index setup (incl. sync_events TTL,
                                 s3_credentials, api_tokens, apps, etc.)
        error.rs               ← AppError → HTTP status mapping
        routes/                ← Axum handlers
          auth.rs              ← register/login/refresh/logout/me/sessions, change-password,
                                 demo-login, server-info, TOTP setup/enable/disable/verify,
                                 invite validation, update_my_features, update_my_preferences
          files.rs             ← CRUD, upload (simple + chunked), download, thumb, gallery
          folders.rs           ← CRUD, copy, breadcrumb, sync strategy, sync tree
          folder_shares.rs     ← share folder with another user (with permission level)
          music.rs             ← tracks, folders, artists, albums
          playlists.rs         ← CRUD, add/remove/reorder tracks
          shares.rs            ← create/list/delete public share links + public download
          trash.rs             ← list, restore, permanently delete, empty
          versions.rs          ← list, download, restore versions
          search.rs            ← search files, search status, admin reindex
          storages.rs          ← admin: CRUD storage backends + rescan jobs
          users.rs             ← admin: CRUD users + approve/disable/enable/reset-totp/
                                 reset-password/change-role; non-admin: list_usernames
          events.rs            ← SSE stream
          shopping.rs          ← lists/items/categories/shops + list sharing, mark-purchased
          tasks.rs             ← projects, sections, labels (CRUD + member management)
          task_items.rs        ← tasks, subtasks, comments, attachments, schedule, reorder
          tokens.rs            ← scoped Bearer API tokens (create/list/revoke)
          oauth.rs             ← OAuth 2.1 surface (discovery, dynamic registration,
                                 authorize, token, revoke, connected-apps mgmt) — see docs/oauth.md
          s3.rs                ← S3-compatible API handler (mounted at /s3)
          s3_credentials.rs    ← /api/v1/s3/credentials CRUD
          apps.rs              ← app registration, webhook registration, list_apps,
                                 reverse proxy_handler, deliver_webhooks
          invites.rs           ← admin invite CRUD; public invite validation in auth.rs
          audit.rs             ← internal helpers for emitting sync_events from handlers
          sync_events.rs       ← list sync events for the current user
          vault_recents.rs     ← per-user "recent password vaults" list
          admin_processing.rs  ← admin: rerun all processing tasks
          duplicates.rs        ← duplicate detection: hash-grouped sets, mirror clusters, subset pairs
          mail.rs              ← experimental mail accounts, identities, IMAP folder refresh,
                                 latest-first read-only summary sync, MIME body fetch
        services/
          auth.rs              ← AuthService (sessions, native-device refresh credentials,
                                 password hashing, TOTP, invites, demo accounts, user bytes)
          storage.rs           ← StorageService (config-driven backend registry, parent-chain resolution)
          events.rs            ← EventService (per-user SSE broadcast channels)
          search.rs            ← SearchService (Meilisearch SDK wrapper)
          sharing.rs           ← FolderShare resolution (effective permission for a path)
          sync_log.rs          ← SyncLogService (append events, prune, broadcast)
          rescan.rs            ← RescanService (background storage rescan jobs)
          mail.rs              ← MailService (experimental IMAP provider boundary)
        storage/
          mod.rs               ← StorageBackend trait
          local.rs             ← LocalStorage impl (filesystem)
          s3.rs                ← S3Storage impl (AWS S3 / R2 / B2 / MinIO)
          sftp.rs              ← SftpStorage impl (russh; password or key auth; TOFU host-key pin in MongoDB)
        models/
          user.rs              ← User, UserRole, totp_enabled, disabled_features, status
          session.rs           ← Session
          device_refresh_token.rs ← Hashed, rotating native-device credentials
          file.rs              ← File, FileVersion, ProcessingTask, TaskType, ProcessingStatus
          folder.rs            ← Folder, SyncStrategy
          folder_share.rs      ← FolderShare, SharePermissionModel
          storage.rs           ← Storage (backend config doc)
          sftp_host_key.rs     ← SFTP TOFU host-key pin (per storage_id)
          share.rs             ← Share (public link), ShareResourceType
          playlist.rs          ← Playlist, PlaylistTrack
          music_category.rs    ← MusicCategory (user-defined library scope: name + folder_ids)
          shopping.rs          ← ShoppingCategory, Shop, ShoppingItem, ShoppingList,
                                 ShoppingListItem
          task.rs              ← TaskProject, TaskSection, Task, TaskComment, TaskLabel,
                                 ProjectMember, TaskStatus, TaskPriority, RecurrenceRule
          api_token.rs         ← ApiToken (SHA-256 hashed Bearer tokens; OAuth-issued
                                 tokens add optional client_id/scopes/expires_at/refresh_hash)
          oauth_client.rs      ← OAuthClient (dynamically-registered clients)
          oauth_authorization_code.rs ← short-lived authorization codes (TTL'd)
          s3_credential.rs     ← S3Credential (access_key_id + plaintext secret for SigV4)
          app.rs               ← App (registered sidecar app: name, base_url, nav_label, icon)
          webhook.rs           ← Webhook (URL + events + secret per app)
          invite.rs            ← Invite (token, role, expires_at)
          totp_challenge.rs    ← short-lived two-step-login challenge
          user_preferences.rs  ← UserPreferences (dashboard_tiles), VaultRecentsDoc
          sync_event.rs        ← SyncEvent (audit log row, TTL-purged)
          backup_lock.rs       ← single-writer lock for backup runs (heartbeat-based)
          migration_lock.rs    ← single-writer lock for offline storage migrations
          mail.rs              ← experimental mail accounts, identities, folders,
                                 low/high UID sync state, message metadata, attachment metadata
        middleware/
          auth.rs              ← AuthUser extractor; cookie + Bearer-token auth_middleware;
                                 admin_middleware
          sigv4.rs             ← AWS SigV4 verifier + S3User extractor + sigv4_middleware
          request_meta.rs      ← parses User-Agent / IP into client metadata for audit log
        processing/
          mod.rs               ← FileProcessor trait, re-exports all processors
          service.rs           ← ProcessingService (enqueue, recover, run_task)
          thumbnail.rs         ← ThumbnailProcessor (image/*)
          audio_metadata.rs    ← AudioMetadataProcessor (audio/*, ID3/Vorbis tags + cover art)
          text_extract.rs      ← TextExtractProcessor (text/*, PDF, DOCX)
          search_index.rs      ← SearchIndexProcessor (Meilisearch)
    uncloud-web/
      src/
        app.rs                 ← App root, provides AuthState + ThemeState + PlayerState contexts
        router.rs              ← Dioxus Router (Home, Dashboard, Folder, Shares, Gallery,
                                 Music, Trash, Passwords, Tasks, Shopping, Settings)
        finance_summary.rs     ← Category names and sums per currency
        local_time.rs          ← Dates in the user's time zone
        mail_text.rs           ← Mail logic without UI (addresses, replies, list merging)
        money.rs               ← Reading and writing amounts
        vault.rs               ← KeePass vault logic without UI (open, edit, TOTP, generator)
        state.rs               ← AuthState, ThemeState, Section, FileBrowserState, ViewMode,
                                 PlayerState
        components/
          layout.rs            ← Drawer shell + Navbar (search bar, theme toggle)
          sidebar.rs           ← Section-aware sidebar nav + StorageUsage; data-driven
                                 app-platform entries via /api/v1/apps
          activity.rs          ← Sync-activity indicator
          file_browser.rs      ← File listing (grid/list), selection, bulk actions, modals
          file_item.rs         ← Individual file card/row (thumbnail, context menu trigger)
          file_properties.rs   ← File details panel
          file_viewer.rs       ← File viewer (image lightbox, text, PDF, audio, password vault)
          file_open_viewer.rs  ← Open-file dispatcher (chooses viewer or native handoff)
          upload.rs            ← Drop target, hidden file input, upload progress panel
          context_menu.rs      ← Menu placed inside the window; closes on Escape or a click elsewhere
          load_error.rs        ← "Could not load" message with Retry
          permission_badge.rs  ← Folder share permission badge
          share_dialog.rs      ← Public share-link modal (password, expiry, download limit)
          folder_share_dialog.rs ← Share folder with another user (permission level)
          public_share.rs      ← Landing page behind a public share link
          shares_page.rs       ← My public links + folder shares overview
          lightbox.rs          ← Image lightbox overlay
          search.rs            ← Search results overlay / page
          gallery.rs           ← Gallery page (timeline + album tree + folder inclusion)
          dashboard.rs         ← Configurable tile dashboard (default homepage)
          icons.rs             ← Icon component library
          right_drawer.rs      ← Reusable safe-area-aware right drawer
          music/
            mod.rs             ← Music page shell + tab navigation
            artist_list.rs     ← Artist grid/list
            artist_view.rs     ← Artist detail (albums for an artist)
            album_grid.rs      ← Album grid display
            album_view.rs      ← Album detail (track listing)
            folder_tree.rs     ← Lazy music folder browser with inline tracks
            playlist_list.rs   ← Playlist index
            playlist_view.rs   ← Playlist detail (track list + reorder)
            playlist_panel.rs  ← Persistent right-side playlist panel
            track_list.rs      ← Reusable track list component
            manage_categories.rs ← Modal: toggle a folder's category memberships, create new category
          player.rs            ← Audio player bar (play/pause, skip, queue, progress)
          tasks/
            mod.rs             ← Tasks page shell
            board_view.rs      ← Kanban board (sections as columns)
            board_card.rs      ← Single task card
            list_view.rs       ← Flat list view
            schedule_view.rs   ← Date-grouped schedule
            assigned_view.rs   ← Cross-project "assigned to me" feed
            task_detail.rs     ← Task drawer (description, comments, attachments, subtasks)
            project_settings.rs ← Per-project settings (members, sections, view)
          settings.rs          ← Settings page (profile, TOTP, S3 keys, sessions, sync,
                                 admin: storages, users, invites, processing rerun)
          setup.rs             ← First-run onboarding (Tauri desktop only)
          trash.rs             ← Trash view (restore / permanently delete)
          duplicates.rs        ← Duplicates view (mirror folders / subsets / stray hash sets, with bulk delete)
          version_history.rs   ← Version history panel for a file
          shopping.rs          ← Shopping page: lists, items, categories, shops, share list
          mail.rs              ← Experimental IMAP/SMTP mail client page
          mail_compose.rs      ← Compose window and its draft saver
                                 with account/folder navigation and folder settings
          passwords.rs         ← KeePass-format password vaults (picker, browser, entry editor)
          auth/
            login.rs
            register.rs
        hooks/
          api.rs               ← API base URL helpers (seed_api_base for desktop)
          tauri.rs             ← Tauri JS bridge (invoke, get_config, autostart)
          biometric.rs         ← Biometric unlock bridge (desktop / Android)
          clipboard.rs         ← Copy text, also on plain http where navigator.clipboard is missing
          device_auth.rs       ← Session refresh bridge (Android Keystore, desktop via the engine)
          native_session.rs    ← Signs the native sync engine in after a web view login
          use_auth.rs          ← login/logout/register, TOTP, change-password, server-info
          use_files.rs         ← fetch/upload/delete/move/copy file API calls
          use_file_opener.rs   ← native open-with handoff (desktop / Android)
          use_drag_cleanup.rs  ← document-level pointerup safety net for drag operations
          use_window_keydown.rs ← window key listener that is removed with its component
          use_uploads.rs       ← app-level upload queue (progress, retry)
          use_library_changes.rs ← throttled "files changed" counter for gallery and music
          use_events.rs        ← SSE subscription hook (FnMut handler)
          use_vault.rs         ← open, save and lock the password vault; idle lock
          use_music.rs         ← music track/artist/album API calls (with LibraryScope)
          use_music_categories.rs ← music category CRUD
          use_player.rs        ← audio player state management
          use_playlists.rs     ← playlist CRUD API calls
          use_playlist.rs      ← state of one open playlist (remove, reorder, retry)
          use_search.rs        ← search API calls
          use_shares.rs        ← public share link API calls
          use_folder_shares.rs ← folder-share-with-user API calls
          use_shopping.rs      ← shopping lists/items/categories/shops API calls
          use_mail.rs          ← experimental mail accounts/folders/sync/message API calls
          use_tasks.rs         ← projects, sections, tasks, comments, schedule
          use_apps.rs          ← /api/v1/apps for sidebar
          use_s3.rs            ← /api/v1/s3/credentials CRUD
          use_storages.rs      ← admin storages + rescan jobs
          use_processing.rs    ← admin processing rerun
          use_sync_events.rs   ← sync audit log
          use_preferences.rs   ← dashboard_tiles persistence
          use_duplicates.rs    ← duplicate report fetch + parallel-delete wrapper
          media_session.rs     ← Browser MediaSession API (lock-screen / Bluetooth controls)
          native_audio.rs      ← Tauri/Android native-audio bridge for background playback
      assets/
        tailwind.css           ← generated; do not edit by hand
      input.css                ← Tailwind entry point + safe-area utilities
      tailwind.config.js       ← content: ["./src/**/*.rs"], plugin: daisyui
      build.rs                 ← auto-runs npm install + npx tailwindcss at cargo build time
      Dioxus.toml              ← proxy: http://localhost:8080/api/
    uncloud-client/
      src/
        lib.rs                 ← reqwest-based HTTP client with cookie jar
        error.rs               ← client error types
    uncloud-sync/
      src/
        lib.rs                 ← SyncEngine public API + SyncActivity
        engine.rs              ← Two-way sync algorithm + activity broadcast (Idle/Polling/
                                 Transferring) via tokio::sync::watch
        journal.rs             ← SQLite journal (tracks local state)
        fs.rs                  ← LocalFs / NativeFs trait + WalkEntry (testing seam); chunked read/write/hash/copy
    uncloud-desktop/
      src/
        main.rs                ← Tauri entry point (env vars, tray icon, event handler)
        lib.rs                 ← App logic (commands, state, window management, autostart,
                                 sync-on-start, tray activity indicator)
        file_watcher.rs        ← notify-based filesystem watcher with 2s debounce
      src-frontend/            ← Bundled Dioxus web build output (copied by build-desktop.sh)
      icons/                   ← App + tray icons (tray-idle, tray-syncing)
      tauri.conf.json          ← Tauri config (frontendDist: src-frontend, tray icon)
```

---

## Key Conventions

- **Error handling**: `AppError` in `error.rs` maps to HTTP status codes. `AppError::NotFound` -> 404, `AppError::BadRequest` -> 400, etc.
- **Auth**: cookie-based sessions via `AuthUser` extractor; `Authorization: Bearer <token>` is also accepted (used by native apps and sidecar integrations). Android additionally receives a rotating device credential after login. Its raw value is encrypted by Android Keystore and only a SHA-256 hash is stored in MongoDB; it can mint a new short-lived session after inactivity without storing the user's password. The native sync engine on desktop and Android has a credential and session of its own, which the web view obtains for it after the user signed in (see [Features → Two-Factor Auth](Features.md#two-factor-auth-totp)). Refreshing a credential invalidates the previous one, so the app serialises it with `DesktopState.auth_lock`. Public auth routes are login, register, refresh, TOTP verify, invite validation, server info, and demo login. All other API routes require auth.
- **Versioned API**: every authenticated route is mounted under both `/api/...` and `/api/v1/...`. The unversioned form is the legacy/internal surface; `/api/v1/` is the long-term stability contract for sidecar apps. A small set of routes are **v1-only**: `auth/tokens`, `s3/credentials`, `apps`, `auth/me/features`, `auth/me/preferences`. Public-only-on-v1: `apps/register`, `apps/webhooks`.
- **Admin routes**: guarded by `admin_middleware` (`user.role == Admin`). Mounted under `/api/admin/*` and `/api/v1/admin/*`.
- **App reverse proxy**: requests to `/apps/{name}/*` are authenticated via cookies and proxied to the registered app's `base_url`. This gives sidecar apps single-origin auth for free.
- **S3-compatible API**: `/s3` and `/s3/{*rest}` are auth'd by `sigv4_middleware` (NOT cookies/Bearer); the middleware extracts an `S3User` analogous to `AuthUser`. Mounted in parallel with `/api`.
- **Storage**: `StorageService` holds an in-memory map of `ObjectId -> Arc<dyn StorageBackend>`, populated at startup by upserting the storages declared in `config.yaml`. The configured `default` storage receives uploads at root; folders may pin themselves to a different storage via `Folder.storage_id`, and `StorageService::resolve_storage_for_parent` walks the parent chain at upload time to find the closest pinned ancestor (falling back to the default). The admin REST endpoints under `/api/admin/storages` are read-only — `POST`/`PUT`/`DELETE` return 405 with a "configure via config.yaml" message. Removing a storage from config that still has files referencing it is rejected at startup.
- **Events**: SSE stream at `/api/events` for real-time updates. `EventService` broadcasts to per-user channels. Frontend subscribes via `use_events` hook (accepts `FnMut`); all components of a tab share one connection. The `ServerEvent` enum covers file/folder CRUD, processing, folder-share lifecycle, rescan progress, sync-audit appends, and task-project changes (`TaskChanged` fans out to project owner + members).
- **Audit log**: handlers that change a file or folder's existence, name, location, content, or trash status call `audit::file_event` / `audit::folder_event` (or `summary_event` for bulk ops) to append a `SyncEvent` row (capped + TTL-purged); the row is also broadcast as `ServerEvent::SyncEventAppended` so other devices for the same user see it live. Scope is deliberately narrow — covers `Created`, `Renamed`, `Moved`, `Copied`, `ContentReplaced`, `Deleted`, `Restored`, `PermanentlyDeleted`. Explicitly **out of scope**: pure folder-settings changes (`sync_strategy`, `gallery_include`, `music_include` — `ServerEvent::FolderUpdated` covers those); folder-share lifecycle (`FolderShared` / `FolderShareRevoked`); and mutations in non-file domains like tasks, shopping, playlists, music categories — each has its own `ServerEvent` variant where cross-device coherence is needed.
- **Assets**: Dioxus requires `asset!()` macro for any file to appear in the build output. CSS is loaded via `document::Stylesheet { href: TAILWIND }` in `app.rs`.
- **DaisyUI themes**: `light` and `dark` only. Theme state lives in `Signal<ThemeState>` context, written to `data-theme` on the root div.
- **Datetime storage**: All model fields use `chrono::DateTime<Utc>` annotated with `#[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]` (via the `bson` crate's `chrono-0_4` feature). `Option<DateTime<Utc>>` fields use a custom `models::opt_dt` serde module. This keeps domain models free of MongoDB-specific types while storing proper BSON Date objects on disk.
- **Mobile safe-area / Android system bars**: the Android app runs edge-to-edge — web content paints under the status bar (top) and gesture-nav bar (bottom). Any `fixed inset-0`, `fixed top-0`, or `fixed bottom-0` overlay (drawers, modals, full-screen panels, lightboxes) must add `env(safe-area-inset-top)` / `env(safe-area-inset-bottom)` to its top/bottom padding. Use `pt-safe` / `pb-safe` utilities (defined in `input.css`) when no existing padding needs preserving, or inline `style: "padding-top: calc(<base> + env(safe-area-inset-top))"` to add to existing padding. Prefer the shared `RightDrawer` component (`components/right_drawer.rs`) for right-side panels — it already handles this correctly.

---

## Storage Design

### On-Disk Layout

Files are stored at their **logical path** so the filesystem mirrors the user's folder structure. This means data is recoverable by browsing the disk even if MongoDB is completely lost.

```
/data/uncloud/
  alice/
    photos/
      vacation/
        cat.jpg                        <- current version
        dog.jpg
    documents/
      report.pdf
    .uncloud/
      versions/
        photos/vacation/cat.jpg/
          2024-01-15T103000Z-1a2b3c4d   <- previous version blobs
          2024-03-10T092215Z-5e6f7a8b
      trash/
        photos/vacation/old-photo.jpg/
          2024-03-15T142200Z-9c0d1e2f   <- deleted file
  bob/
    ...
```

- **Current file** lives at `{username}/{logical/path/filename}`
- **Previous versions** live at `{username}/.uncloud/versions/{logical/path/filename}/{iso-timestamp}-{random}`
- **Deleted files** live at `{username}/.uncloud/trash/{logical/path/filename}/{deleted-at-iso}-{random}`. The random suffix keeps two deletes or edits of one path within the same second apart
- **Thumbnails** live at `.thumbs/{file_id}.jpg` inside the storage backend
- The `.uncloud/` directory is hidden from the file browser UI but fully navigable on disk

### StorageBackend Trait

```rust
#[async_trait]
pub trait StorageBackend: Send + Sync {
    async fn read(&self, path: &str) -> Result<BoxedAsyncRead>;
    async fn read_range(&self, path: &str, offset: u64, length: u64) -> Result<BoxedAsyncRead>;
    async fn write(&self, path: &str, data: &[u8]) -> Result<()>;
    async fn write_stream(&self, path: &str, reader: BoxedAsyncRead, size: u64) -> Result<()>;
    async fn delete(&self, path: &str) -> Result<()>;
    async fn exists(&self, path: &str) -> Result<bool>;
    async fn available_space(&self) -> Result<Option<u64>>;
    async fn create_temp(&self) -> Result<String>;
    async fn append_temp(&self, temp_path: &str, data: &[u8]) -> Result<()>;
    async fn read_temp(&self, temp_path: &str) -> Result<BoxedAsyncRead>;
    async fn finalize_temp(&self, temp_path: &str, final_path: &str) -> Result<()>;
    async fn abort_temp(&self, temp_path: &str) -> Result<()>;
    async fn rename(&self, from: &str, to: &str) -> Result<()>;
    async fn archive_version(&self, current: &str, version: &str) -> Result<()>;
    async fn copy(&self, from: &str, to: &str) -> Result<()>;
    async fn concat_temps(&self, parts: &[String]) -> Result<(String, String)>;
    async fn move_to_trash(&self, current: &str, trash: &str) -> Result<()>;
    async fn restore_from_trash(&self, trash: &str, restore: &str) -> Result<()>;
}
```

Three backends ship today:

- `LocalStorage` (filesystem) — files live under `data/<username>/<folder-chain>/<name>`.
- `S3Storage` (any S3-compatible service: AWS S3, Cloudflare R2, Backblaze B2, MinIO, Wasabi) — files live as objects keyed by their relative path under a single bucket. Built on `aws-sdk-s3` with `force_path_style(true)` for self-hosted compat. Multipart uploads are not used; chunked uploads buffer to a local staging file then `PutObject` on finalize, so the per-file ceiling is the S3 single-object limit (5 GB on AWS).
- `SftpStorage` (any SSH-accessible host: VPS, NAS, dedicated SFTP service) — files live under a configured `base_path` on the remote host. Built on `russh` + `russh-sftp` with a single long-lived SSH session that is recreated on demand. Supports both password and PEM-encoded private-key authentication (passphrase optional). Host-key verification defaults to **TOFU**: the server's public key is recorded in MongoDB `sftp_host_keys` (keyed by `storage_id`) on first connect and verified on every subsequent connect. Pin explicitly with `host_key:` for strict mode, or set `host_key_check: skip` to disable on trusted networks.

Multiple `Storage` records can coexist (each file's `storage_id` decides where its blob lives). The lineup is configured in `config.yaml`; admin REST endpoints under `/api/admin/storages` are read-only.

### Streaming uploads

`POST /api/uploads/simple` and `POST /api/files/{id}/content` never hold the request body in memory. `storage::staging` (`UploadStaging` → `StagedUpload`) streams the multipart `file` part into a backend temp file, hashing as it goes, and coalesces body frames into 4 MiB appends, so one in-flight upload costs about that much memory whatever the file size. The handlers then run their checks and `commit` the temp to its final path.

- **Size-dependent checks run after the body.** The size is not known up front (clients may send chunked transfer encoding with no `Content-Length`), so the quota check in `simple_upload` runs once the body has been staged, before `commit`. The response is the same 403; the difference is that the rejected bytes sat in a temp file rather than in RAM.
- **Destination resolved late.** Clients send `file` before `parent_id`, so neither the final path nor the folder's pinned storage is known while the body streams. `simple_upload` stages on the storage implied by the fields seen so far (the default storage when `file` comes first). If the folder turns out to be pinned elsewhere, `commit` copies the temp across with `read_temp` + `write_stream` and removes it; otherwise it is a `finalize_temp` rename. A client that sends `parent_id` first skips the copy.
- **No orphaned temps.** The temp is owned by a guard that calls `abort_temp` when dropped unfinalized. That covers every early return (quota, name conflict, missing folder, DB error before `commit`) and the handler future being cancelled when the client disconnects mid-body. Cleanup runs on a spawned task, so it can complete just after the error response is sent.
- **Content replacement.** `update_file_content` stages the new bytes first, then archives the current blob as a version, then finalizes over the existing path. A failed or abandoned upload leaves the current content and version history untouched. Once the whole body has arrived, the replacement runs in its own task (`finish_after_disconnect`, also used by S3 writes, version restore and the MCP `write_file` tool), so a client that disconnects cannot stop it between the blob and the metadata write. S3 multipart completion keeps concatenation, commit and cleanup in that task. Retries and aborts in the same process wait for completion. A failed commit leaves the original parts available for retry. `LocalStorage::finalize_temp` syncs the temp before the rename (matching the durability `write` gave these endpoints before) and replaces the destination atomically; `SftpStorage::finalize_temp` falls back to remove-then-rename because SFTP rename refuses to overwrite.

Other write paths do not go through staging yet. `copy_file`, recursive folder copy, the MCP `write_file` tool and saving a mail attachment to Files each hold one whole file in memory. `upload_chunk` and an S3 multipart part hold one chunk. `complete_upload` hashes by reading the finalized file back (bounded memory, but a second full pass, and a full download on S3/SFTP). The S3-compatible `PutObject` already streams to a temp file.

### Constraint

`(owner_id, parent_id, name)` is the logical identity for a live file — the on-disk layout `{username}/{chain}/{name}` would be ambiguous otherwise. Two layers enforce it:

1. **Handler-level pre-flight check.** `simple_upload`, `complete_upload`, and `copy_file` all call `check_name_conflict` (in `routes/files.rs`) before writing storage / inserting the row, returning **409 Conflict** on collision. The check filters by `deleted_at: null`, so a soft-deleted (trashed) file does not block reusing its name.
2. **MongoDB partial unique index.** `db::setup_indexes` installs a unique index on `files (owner_id, parent_id, name)` with a partial filter `{ deleted_at: null }`. Defence in depth — even if a future handler skips the explicit check, the DB rejects the insert.

If the unique index ever fails to create at server startup against an existing dataset, the most likely cause is residual duplicates from before this constraint existed. Run the one-off cleanup tool first:

```bash
uncloud-server dedupe-files --dry-run   # preview
uncloud-server dedupe-files             # apply
```

It groups live files by `(owner_id, parent_id, name)`, picks the document with the latest `updated_at` as survivor, re-points all `file_versions` of the losers at the survivor, and hard-deletes the losers. Their on-disk bytes live at the same `storage_path` so no filesystem cleanup is needed.

Coverage: `crates/uncloud-server/tests/files.rs` exercises both handler paths (`simple_upload_rejects_duplicate_name`, `complete_upload_rejects_duplicate_name`) plus the partial-filter behaviour (`upload_after_trash_succeeds_partial_filter`).

### Consistency note

There is no two-phase commit across the filesystem and MongoDB. If the disk operation succeeds but the DB update fails (or vice versa), a periodic repair scan reconciles them. In practice this is rare and acceptable for a personal cloud.

---

## API Route Summary

All authenticated routes are mounted under both `/api/...` and `/api/v1/...`. The table below uses the `/api/` form for brevity. **v1-only** routes are explicitly noted.

### Public (no auth)
| Route | Method | Purpose |
|---|---|---|
| `/health` | GET | Health check |
| `/api/auth/server-info` | GET | Public server info (registration mode, version) |
| `/api/auth/register` | POST | User registration |
| `/api/auth/login` | POST | Login (returns session cookie or two-step challenge) |
| `/api/auth/refresh` | POST | Rotate a native-device credential and issue a session |
| `/api/auth/demo` | POST | Create ephemeral demo account (when `registration: demo`) |
| `/api/auth/totp/verify` | POST | Complete two-step login with TOTP code |
| `/api/auth/invite/{token}` | GET | Validate an invite token |
| `/api/public/{token}` | GET | Get public share info |
| `/api/public/{token}/contents` | GET | List a folder inside a shared folder (`?folder_id=`) |
| `/api/public/{token}/download` | GET | Download shared file (`?file_id=` for folder shares) |
| `/api/public/{token}/verify` | POST | Verify share password |
| `/api/v1/apps/register` | POST | **v1-only** — sidecar app registration (secret-protected) |
| `/api/v1/apps/webhooks` | POST | **v1-only** — register a webhook (secret-protected) |

### Authenticated
| Route | Method | Purpose |
|---|---|---|
| `/api/auth/logout` | POST | Logout |
| `/api/auth/me` | GET | Current user info |
| `/api/auth/sessions` | GET | List active sessions |
| `/api/auth/sessions/{id}` | DELETE | Revoke session |
| `/api/auth/device` | POST | Issue a device credential for the current session, or with `new_session` for a new one |
| `/api/auth/change-password` | POST | Change own password |
| `/api/auth/totp/setup` | POST | Begin TOTP setup (returns otpauth_uri) |
| `/api/auth/totp/enable` | POST | Activate TOTP after verifying a code |
| `/api/auth/totp/disable` | POST | Deactivate TOTP (requires a code) |
| `/api/v1/auth/me/features` | PUT | **v1-only** — toggle per-user feature opt-outs |
| `/api/v1/auth/me/preferences` | PUT | **v1-only** — update dashboard tiles |
| `/api/v1/auth/tokens` | GET/POST | **v1-only** — list/create scoped Bearer API tokens |
| `/api/v1/auth/tokens/{id}` | DELETE | **v1-only** — revoke a Bearer token |
| `/.well-known/oauth-authorization-server` | GET | OAuth 2.1 server metadata (RFC 8414); root path, no auth |
| `/.well-known/oauth-protected-resource` | GET | OAuth protected resource metadata (RFC 9728) |
| `/oauth/register` | POST | Dynamic OAuth client registration (RFC 7591); root path, no auth |
| `/oauth/clients/lookup` | GET | Public client lookup by `client_id` (used by consent UI) |
| `/oauth/token` | POST | OAuth token endpoint (authorization_code + refresh_token grants) |
| `/oauth/revoke` | POST | Token revocation (RFC 7009) |
| `/api/v1/oauth/authorize` | POST | Consent submit; mints authorization code with PKCE binding |
| `/api/v1/oauth/connected-apps` | GET | **v1-only** — list connected OAuth clients for current user |
| `/api/v1/oauth/connected-apps/{client_id}` | DELETE | **v1-only** — revoke all tokens for a client |
| `/api/files` | GET | List files (query: `parent_id`) |
| `/api/files/{id}` | GET/PUT/DELETE | Get/update/delete file |
| `/api/files/{id}/download` | GET | Download file (range support) |
| `/api/files/{id}/copy` | POST | Copy file |
| `/api/files/{id}/duplicate` | DELETE | Trash one copy of a duplicate; 409 if it or the copy to keep changed since the scan |
| `/api/files/{id}/thumb` | GET | Get thumbnail |
| `/api/files/{id}/content` | POST | Replace file content (`?expected_checksum=` refuses with 409 if it changed) |
| `/api/files/{id}/versions` | GET | List versions |
| `/api/files/{fid}/versions/{vid}` | GET | Download version |
| `/api/files/{fid}/versions/{vid}/restore` | POST | Restore version |
| `/api/uploads/init` | POST | Init chunked upload |
| `/api/uploads/simple` | POST | Simple single-request upload |
| `/api/uploads/{id}/chunk?index=N` | POST | Upload chunk; in ascending order, each exactly `chunk_size` bytes except the last |
| `/api/uploads/{id}/complete` | POST | Complete chunked upload |
| `/api/uploads/{id}` | DELETE | Cancel upload |
| `/api/folders` | GET/POST | List/create folders |
| `/api/folders/{id}` | GET/PUT/DELETE | Get/update/delete folder |
| `/api/folders/{id}/copy` | POST | Copy folder (recursive) |
| `/api/folders/{id}/breadcrumb` | GET | Folder breadcrumb chain |
| `/api/folders/{id}/effective-strategy` | GET | Resolved sync strategy |
| `/api/folders/{id}/effective-storage` | GET | Resolved storage backend (id + name) |
| `/api/storages` | GET | List storage names (non-admin; used by folder-level storage picker) |
| `/api/sync/tree` | GET | Full sync tree |
| `/api/folder-shares` | POST | Share folder with another user |
| `/api/folder-shares/by-me` | GET | List folders I've shared |
| `/api/folder-shares/with-me` | GET | List folders shared with me |
| `/api/folder-shares/folder/{id}` | GET | List shares for a specific folder |
| `/api/folder-shares/{id}` | PUT/DELETE | Update permission / revoke share |
| `/api/gallery` | GET | Gallery timeline or album. Optional `file_id` selects one image within the same scope |
| `/api/gallery/albums` | GET | Gallery album tree |
| `/api/music/tracks` | GET | All audio tracks |
| `/api/music/folders` | GET | Folders with audio; accepts `root=true`, `parent_id`, or comma-separated `folder_ids` for lazy/filtered folder browsing |
| `/api/music/artists` | GET | Artist list |
| `/api/music/artists/{name}/albums` | GET | Albums by artist |
| `/api/music/albums/{artist}/{album}/tracks` | GET | Tracks in album |
| `/api/music/categories` | GET/POST | List/create music categories |
| `/api/music/categories/{id}` | PUT/DELETE | Update / delete category |
| `/api/music/search` | GET | Cross-entity search (artists + albums + tracks); accepts `?folder_id=` / `?category_id=` to scope |
| `/api/playlists` | GET/POST | List/create playlists |
| `/api/playlists/{id}` | GET/PUT/DELETE | CRUD playlist |
| `/api/playlists/{id}/tracks` | POST/DELETE | Add/remove tracks |
| `/api/playlists/{id}/tracks/reorder` | PUT | Reorder tracks |
| `/api/users/names` | GET | List usernames (used by share-with-user pickers) |
| `/api/shares` | GET/POST | List/create public share links |
| `/api/shares/{id}` | DELETE | Delete share |
| `/api/trash` | GET/DELETE | List trash / empty all |
| `/api/trash/{id}/restore` | POST | Restore from trash |
| `/api/trash/{id}` | DELETE | Permanently delete |
| `/api/search` | GET | Search files (`?q=`) |
| `/api/search/status` | GET | Search index status |
| `/api/search/reindex` | POST | Admin: rebuild search index |
| `/api/events` | GET | SSE event stream |
| `/api/sync-events` | GET | Sync audit log (paged) |
| `/api/duplicates` | GET | Duplicate-file report (mirror clusters + subsets + stray hash sets) |
| `/api/vault-recents` | GET/POST | List/add recent password vault |
| `/api/vault-recents/{file_id}` | DELETE | Remove from recents |
| `/api/shopping/categories` | GET/POST | List/create shopping categories |
| `/api/shopping/categories/{id}` | PUT/DELETE | Update/delete category |
| `/api/shopping/categories/{id}/position` | PUT | Reorder category |
| `/api/shopping/shops` | GET/POST | List/create shops |
| `/api/shopping/shops/{id}` | PUT/DELETE | Update/delete shop |
| `/api/shopping/items` | GET/POST | List/create catalogue items |
| `/api/shopping/items/{id}` | PUT/DELETE | Update/delete catalogue item |
| `/api/shopping/lists` | GET/POST | List/create shopping lists |
| `/api/shopping/lists/{id}` | PUT/DELETE | Rename/delete list |
| `/api/shopping/lists/{id}/items` | GET/POST | Get/add items on a list |
| `/api/shopping/lists/{id}/items/{item_id}` | PATCH/DELETE | Toggle checked/quantity/recurring, or remove from list |
| `/api/shopping/lists/{id}/items/{item_id}/position` | PUT | Reorder list item |
| `/api/shopping/lists/{id}/remove-purchased` | POST | Delete all checked non-recurring items |
| `/api/shopping/lists/{id}/share` | POST | Share list with a user |
| `/api/shopping/lists/{id}/share/{user_id}` | DELETE | Revoke share, or leave a list shared with you |
| `/api/tasks/projects` | GET/POST | List/create projects |
| `/api/tasks/projects/{id}` | GET/PUT/DELETE | CRUD project |
| `/api/tasks/projects/{id}/members` | POST | Add project member |
| `/api/tasks/projects/{id}/members/{user_id}` | PUT/DELETE | Change permission / remove member |
| `/api/tasks/projects/{id}/sections` | GET/POST | List/create sections |
| `/api/tasks/projects/{id}/sections/reorder` | PUT | Reorder sections |
| `/api/tasks/projects/{id}/labels` | GET/POST | List/create labels |
| `/api/tasks/projects/{id}/tasks` | GET/POST | List/create tasks |
| `/api/tasks/projects/{id}/tasks/reorder` | PUT | Reorder tasks |
| `/api/tasks/sections/{id}` | PUT/DELETE | Update/delete section |
| `/api/tasks/labels/{id}` | PUT/DELETE | Update/delete label |
| `/api/tasks/{id}` | GET/PUT/DELETE | CRUD task |
| `/api/tasks/{id}/status` | PUT | Update task status |
| `/api/tasks/{id}/completion-history` | DELETE | Clear recurring-task completion history |
| `/api/tasks/{id}/subtasks` | POST | Create subtask |
| `/api/tasks/{id}/promote` | POST | Promote subtask to top-level |
| `/api/tasks/{id}/attachments` | POST | Attach files |
| `/api/tasks/{id}/attachments/{file_id}` | DELETE | Detach file |
| `/api/tasks/{id}/comments` | GET/POST | List/create comments |
| `/api/tasks/comments/{id}` | PUT/DELETE | Update/delete comment |
| `/api/tasks/schedule` | GET | Date-grouped upcoming tasks |
| `/api/tasks/assigned-to-me` | GET | Cross-project task feed |
| `/api/v1/apps` | GET | **v1-only** — list apps enabled for current user |
| `/api/v1/s3/credentials` | GET/POST | **v1-only** — list/create S3 access keys |
| `/api/v1/s3/credentials/{id}` | DELETE | **v1-only** — revoke S3 access key |

### Admin (requires admin role)
| Route | Method | Purpose |
|---|---|---|
| `/api/admin/storages` | GET/POST | List/create storage backends |
| `/api/admin/storages/{id}` | PUT/DELETE | Update/delete storage backend |
| `/api/admin/storages/{id}/rescan` | POST | Start rescan job |
| `/api/admin/rescan-jobs/active` | GET | Currently-running rescan job |
| `/api/admin/rescan-jobs/{id}` | GET | Rescan job status |
| `/api/admin/rescan-jobs/{id}/cancel` | POST | Cancel rescan job |
| `/api/admin/users` | GET/POST | List/create users |
| `/api/admin/users/{id}` | PUT/DELETE | Update user or disable indefinitely and retain files |
| `/api/admin/users/{id}/purge` | DELETE | Permanently remove a previously deleted account and data (admin only) |
| `/api/admin/users/{id}/approve` | POST | Approve pending user |
| `/api/admin/users/{id}/disable` | POST | Disable user account |
| `/api/admin/users/{id}/enable` | POST | Re-enable user account |
| `/api/admin/users/{id}/reset-totp` | POST | Clear TOTP secret (lockout recovery) |
| `/api/admin/users/{id}/reset-password` | POST | Set new password |
| `/api/admin/users/{id}/role` | POST | Change user role |
| `/api/admin/invites` | GET/POST | List/create invites |
| `/api/admin/invites/{id}` | DELETE | Delete invite |
| `/api/admin/processing/rerun` | POST | Re-enqueue all applicable processing tasks |
| `/api/v1/admin/apps/{name}` | DELETE | **v1-only** — delete a registered app |
| `/api/v1/admin/apps/webhooks/{id}` | DELETE | **v1-only** — delete a webhook |

### S3-Compatible (SigV4 auth)
| Route | Method | Purpose |
|---|---|---|
| `/s3` | GET | ListBuckets |
| `/s3/{*rest}` | ANY | All other S3 operations (see Features → S3-Compatible API) |

### App Reverse Proxy (cookie/Bearer auth)
| Route | Method | Purpose |
|---|---|---|
| `/apps/{name}` | ANY | Proxy to registered app |
| `/apps/{name}/{*path}` | ANY | Proxy to registered app sub-paths |

---

## `config.yaml` Reference

```yaml
server:
  host: "0.0.0.0"
  port: 8080

database:
  uri: "mongodb://localhost:27017"
  name: "uncloud"

storage:
  default: main                    # name of the default storage
  storages:
    - name: main
      type: local
      path: /data/uncloud
    # - name: cold
    #   type: s3
    #   endpoint: https://s3.us-west-002.backblazeb2.com
    #   bucket: my-uncloud-cold
    #   access_key: ${B2_KEY_ID}    # ${VAR} expanded from env
    #   secret_key: ${B2_APP_KEY}
    #   region: us-west-002
  # Legacy fallback: when `storages` is empty, a single "local" entry is
  # synthesised from this path. Old configs keep working unchanged.
  # default_path: "/data/uncloud"
  # Retry policy applied to S3 and SFTP backends for transient errors
  # (connection resets, throttling, mid-flight timeouts). Local ignores
  # it — kernel VFS handles transient I/O.
  #
  # SFTP coverage:
  #   * read / read_range / exists / scan — open-side retry
  #   * mid-stream reads — auto-reopen at the current byte offset on
  #     transient SSH_FX_FAILURE etc.
  #   * write / delete — idempotent, retried directly
  #   * rename / archive_version / move_to_trash / restore_from_trash —
  #     retried with a stat(to) idempotency check (handles the case
  #     where the first attempt landed but the response was lost)
  #
  # Intentionally NOT retried (asymmetry documented in sftp.rs):
  #   * write_stream — consumes the input reader; can't replay
  #   * create_temp / append_temp / finalize_temp / abort_temp —
  #     resumable-upload pattern; caller orchestrates retries itself
  retry:
    max_attempts: 3                # 1 disables retry; 0 treated as 1
    base_delay_ms: 200             # doubles per attempt, ±25 % jitter
    max_delay_ms: 5000             # cap on the exponential backoff

backup:
  options:
    # Backup-only outer retry applied after a source backend's own read
    # retry layer fails. Defaults mirror storage.retry; set max_attempts: 1
    # to disable this outer fallback while keeping SFTP's inner stream
    # recovery active for migration, sync downloads, and normal downloads.
    source_read_retry:
      max_attempts: 3
      base_delay_ms: 200
      max_delay_ms: 5000

auth:
  session_duration_hours: 168      # 7-day rolling inactivity timeout
  device_refresh_duration_days: 180 # native-device inactivity timeout
  # registration mode: open | approval | invite_only | disabled | demo
  registration: open
  # demo_quota_bytes: 52428800     # 50MB quota for demo accounts
  # demo_ttl_hours: 24             # disable demo accounts after N hours

uploads:
  max_chunk_size: 10485760         # 10MB
  max_file_size: 0                 # 0 = unlimited
  temp_cleanup_hours: 24

processing:
  max_concurrency: 4               # semaphore limit across all processors
  thumbnail_size: 320              # max px on longest edge
  max_attempts: 3                  # give up after N failures per task

search:
  enabled: false                   # set true + run Meilisearch to enable
  url: "http://localhost:7700"
  api_key: null                    # optional Meilisearch API key

versioning:
  max_versions: 50                 # per file; oldest pruned beyond this
  trash_retention_days: 30         # auto-purge trash after N days (0 = never)

apps:
  # registration_secret: "change-me"   # required to enable sidecar app registration
  managed: []                          # list of locally-supervised sidecar processes
    # Example managed app:
    # - name: shopping
    #   command: cargo run -p uncloud-shopping
    #   working_dir: /path/to/uncloud   # optional
    #   env:
    #     SHOPPING_REGISTRATION_SECRET: change-me
    #     SHOPPING_PORT: "8082"
    #     SHOPPING_UNCLOUD_URL: http://localhost:8080
    #   restart: on-failure             # always | on-failure | never
    #   restart_max_attempts: 5         # 0 = unlimited
    #   restart_backoff_secs: 2         # initial backoff, doubles each attempt (max 60s)

sync_audit:
  enabled: true                    # master switch for the audit log
  retention_days: 7                # MongoDB TTL for sync_event rows
  max_records_per_user: 10000      # hard cap; older rows pruned past this

features:                          # server-wide built-in app availability
  shopping: true                   # users can also opt out via User.disabled_features
  finance: true
  mail: true                       # experimental IMAP/SMTP mail client foundation
  tasks: true
  music: true                      # music library + playlists

mail_sync:
  enabled: true                    # background sync for mail accounts with credentials and automatic sync enabled
  interval_secs: 300               # default per-account interval, overridable in Mail settings
  startup_delay_secs: 60           # delay after server startup before the first tick
  limit_per_folder: 50             # bounded UID window per folder per tick

logging:
  # tracing_subscriber EnvFilter directive. RUST_LOG env var, when set, always overrides.
  # Default: `uncloud_server=info,tower_http=info` in release, debug in debug builds.
  level: "uncloud_server=info,tower_http=info"
```

All config sections have sensible `Default` implementations, so existing `config.yaml` files remain valid when new fields are added. The legacy `auth.registration_enabled: bool` field is still accepted and mapped to `open` / `disabled`.
