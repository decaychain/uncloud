# Implemented Features

Detailed feature inventory. For the route table see [Architecture.md](Architecture.md#api-route-summary); for what's still planned see [Roadmap.md](Roadmap.md).

## File Management

- **Upload**: drop files anywhere on the file browser, or use the toolbar Upload button. Uploads run in an app-level queue (`use_uploads.rs`), so they go on while other pages are open; the panel in the corner shows progress and lists files that failed, each with Retry. Supports simple upload and chunked upload for large files; `POST /api/uploads/init`, `POST /api/uploads/{id}/chunk`, `POST /api/uploads/{id}/complete`; also `POST /api/uploads/simple` for single-request uploads, which the server streams to storage rather than buffering (see [Architecture → Streaming uploads](Architecture.md#streaming-uploads))
- **Download**: `GET /api/files/{id}/download` with range request support; desktop-native downloads show a toast while saving, then a shortened Downloads location with Open and Copy path actions
- **Update content**: `POST /api/files/{id}/content` replaces file content (creates a new version; the new content may be empty) and returns the new `checksum_sha256`. With `?expected_checksum=<sha256>` it answers 409 when the stored file is not the one the change was based on
- **Rename**: file and folder, via context menu -> modal
- **Move**: file and folder (single and bulk), via context menu or selection toolbar -> folder-picker dialog; recursive storage-path sync on folder move
- **Copy**: file (single and bulk) and folder (single and bulk, recursive); `POST /api/files/{id}/copy`, `POST /api/folders/{id}/copy`
- **Delete**: soft delete to trash; file and folder (single and bulk); one confirmation dialog for both, which stays open with the reason and "Try again" when something could not be deleted; folder delete is recursive. For a folder shared by somebody else the menu offers "Leave share" instead
- **Conflict resolution**: 409 responses during move/copy trigger an inline rename prompt inside the move/copy dialog; `uncloud_common::validation::next_free_name()` generates "foo (1).txt" style alternatives
- **Multi-select**: checkbox on each item; bulk Move, Copy, Delete from selection toolbar
- **Context menu**: right-click (desktop) or three-dot button (always visible on mobile, hover-revealed on desktop); measured after it is rendered and placed so that all of it is on screen; Escape or a click elsewhere closes it
- **View modes**: grid and list, persisted to localStorage
- **Breadcrumb navigation**: clickable chain built from folder ancestry; `GET /api/folders/{id}/breadcrumb`
- **File properties**: side panel (`file_properties.rs`) shows metadata, hash, processing status, version count

## Version History

Every re-upload of an existing file archives the previous blob and creates a version record. Folder readers can also read past versions, including versions from before sharing. Restoring a version requires write access.

- **DB**: `file_versions` collection stores `{ file_id, version, storage_path, size_bytes, checksum, created_at }`; `files` doc has a `version: i32` field that increments
- **API**: `GET /api/files/{id}/versions` (list), `GET /api/files/{file_id}/versions/{version_id}` (download), `POST /api/files/{file_id}/versions/{version_id}/restore` (promote to current)
- **Frontend**: `version_history.rs` component shows a timeline of versions with timestamp, size, and Restore button

## Trash

Deletes are soft. Files and folders go to trash and can be recovered. Auto-purge runs as a background task.

- **DB**: `deleted_at: Option<DateTime<Utc>>` and `trash_path: Option<String>` on `File` and `Folder` docs; all normal queries filter `deleted_at: null`
- **API**: `GET /api/trash` (list), `POST /api/trash/{id}/restore`, `DELETE /api/trash/{id}` (permanent), `DELETE /api/trash` (empty all)
- **Frontend**: `trash.rs` component accessible from the sidebar; shows deleted files with original path and deletion date; Restore / Permanently Delete actions; follows deletions and restores made elsewhere
- **Auto-purge**: background `tokio::spawn` task in `main.rs` checks hourly and purges trashed files older than `versioning.trash_retention_days`; also cleans up associated versions and updates user byte quotas
- **Restore**: files return to the current location of their folder, even if it was renamed or moved since. Restoring a folder brings back what was deleted together with it; items trashed earlier on their own stay in the trash
- **Purging**: `services/purge.rs` is the one place that removes files for good (blob, versions, thumbnail, rows, quota). Deleting an account or expiring a demo revokes access and shares. The account stays disabled, reserving its username and retaining files, trash and versions indefinitely. Use Disable for temporary suspensions. Only a separate administrator action permanently removes a deleted account, files, mail and finance data. Shared tasks and shopping lists remain. The purge first checks for files the database does not know and refuses, without deleting anything, until they are rescanned or removed; leftovers inside the user's `.uncloud` directory (such as messages of a removed mail account) are deleted with the account. A storage error can still leave a purge half done; retry it once the storage works. When emptying or auto-purging the trash, a file whose storage fails stays in the trash with its folders and does not hold up the others
- **Config**: `versioning.trash_retention_days` (default 30, 0 = never auto-purge), `versioning.max_versions` (default 50)

## Post-Upload Processing Pipeline

Extensible background processing triggered after each upload. All processors implement the `FileProcessor` trait and are registered with `ProcessingService` at startup.

- **`FileProcessor` trait**: `task_type() -> TaskType`, `applies_to(&File) -> bool`, `process(&File, Arc<AppState>) -> Result<(), String>`
- **`ProcessingService`**: `register()` adds processors, `enqueue()` spawns applicable tasks (bounded by semaphore), `recover()` retries pending/failed tasks on startup (also backfills files that predate the pipeline)
- **DB**: `processing_tasks: Vec<ProcessingTask>` embedded array on each `File` document; each task has `task_type`, `status` (Pending/Done/Error), `attempts`, `error`, `queued_at`, `completed_at`
- **SSE**: `ServerEvent::ProcessingCompleted { file_id, task_type, success }` emitted on task completion; frontend re-renders thumbnails, etc.
- **Admin "rerun all"**: `POST /api/admin/processing/rerun` re-enqueues every applicable file across all processors (useful after bug fixes)
- **Config**: `processing.max_concurrency` (default 4), `processing.thumbnail_size` (default 320px), `processing.max_attempts` (default 3)

### Processors

| Processor | Applies to | Output |
|---|---|---|
| `ThumbnailProcessor` | `image/*` | `.thumbs/{file_id}.jpg` via `image` crate |
| `AudioMetadataProcessor` | `audio/*` | Extracts ID3/Vorbis tags (artist, album, track, year) + embedded cover art as thumbnail |
| `TextExtractProcessor` | `text/*`, `application/pdf` | `content_text` field on file doc |
| `SearchIndexProcessor` | all files (when search enabled) | Meilisearch document upsert |

- **Thumbnail API**: `GET /api/files/{id}/thumb` -> `200` + JPEG if ready, `202` if pending, `404` if not applicable

## Full-Text Search (Meilisearch)

Full-text search powered by Meilisearch. Runs as a separate process alongside the server.

- **`SearchService`** in `services/search.rs`: wraps `meilisearch-sdk` client; `index_file()`, `delete_file()`, `search()` filtered by `owner_id`
- **API**: `GET /api/search?q=<query>` (returns matching files for current user), `GET /api/search/status` (index health), `POST /api/search/reindex` (admin: rebuild full index)
- **Frontend**: search bar in the Navbar; `search.rs` component displays results; `use_search.rs` hook
- **Text extraction**: `TextExtractProcessor` extracts content from text files and PDFs; `SearchIndexProcessor` upserts into Meilisearch
- **Config**: `search.enabled` (default false), `search.url` (default `http://localhost:7700`), `search.api_key` (optional)
- **Meilisearch index** is a derivative of MongoDB data and can be fully rebuilt via the admin reindex endpoint

## Gallery

Photo gallery with timeline view and album organization.

- **API**: `GET /api/gallery` (images in included folders, newest first; pages follow an opaque `cursor` of date and id, so images with the same date are neither skipped nor repeated), `GET /api/gallery/albums` (folder tree of image-containing folders). A folder id is only answered for the owner and people the folder is shared with
- **Frontend** uses `gallery.rs` for the timeline and album tree. Opening an album navigates to `GalleryAlbum { id }`. The image viewer lives in `lightbox.rs`.
- **Live updates** preserve the open image and catch up with scrolling while a reload runs. If processing changes the open photo’s capture date, the viewer checks its membership with `file_id` and follows it into older pages. Additional changes queue one follow-up reload. A stalled page offers Retry after 30 seconds.
- **Routes**: `/gallery`, `/gallery/album/:id`

## Music + Playlists

Music library with artist/album aggregation, folder browsing, playlist management, and in-browser playback.

- **Feature gate**: server-wide `features.music`; users can also opt out in Settings. The gate covers both `/api/music/*` and `/api/playlists/*`.
- **Audio metadata**: `AudioMetadataProcessor` extracts ID3/Vorbis tags on upload and stores artist, album, track name, year, genre, duration, track number on the file document; also extracts embedded cover art as thumbnail
- **Server API**:
  - `GET /api/music/tracks` — all audio files for user
  - `GET /api/music/folders` — folders containing audio files
  - `GET /api/music/artists` — aggregated artist list
  - `GET /api/music/artists/{name}/albums` — albums for an artist
  - `GET /api/music/albums/{artist}/{album}/tracks` — tracks in an album
  - `?folder_id=<id>` and `?category_id=<id>` query params on `artists`, `artists/.../albums`, `albums/.../tracks` scope the listing to a folder subtree or a user-defined category
  - `GET /api/music/categories` / `POST /api/music/categories` — list/create user music categories
  - `PUT /api/music/categories/{id}` / `DELETE /api/music/categories/{id}` — rename / change membership / delete
  - `GET /api/playlists` / `POST /api/playlists` — list/create playlists
  - `GET /api/playlists/{id}` / `PUT /api/playlists/{id}` / `DELETE /api/playlists/{id}` — CRUD
  - `POST /api/playlists/{id}/tracks` — add tracks
  - `DELETE /api/playlists/{id}/tracks` — remove tracks
  - `PUT /api/playlists/{id}/tracks/reorder` — reorder tracks
- **Playback**: shuffle plays every track once before it stops or repeats; a track the browser cannot decode is marked "Cannot be played"
- **DB**: `Playlist` model with `tracks: Vec<PlaylistTrack>` (each has `file_id` and `position`); `MusicCategory` model `{ owner_id, name, folder_ids }` for user-defined library scopes
- **Music Categories**: user labels attached to one or more music folders. The Library view shows a category dropdown + live filter; categorized folders are the only folders shown in the Music sidebar and open the library scoped to that folder's subtree. Categories are managed from a folder's "⋮ → Manage categories…" menu.
- **Frontend**:
  - Music page with Library and Folders view modes. Library handles search + category filtering; Folders renders a lazy, expand-on-demand folder tree in the main content area and opens track lists inline. `/music/folder/:id` uses the same browser rooted at that folder.
  - Sub-pages: `/music/artist/:name`, `/music/album/:artist/:album`, `/music/folder/:id`, `/music/scope/folder/:id`, `/music/scope/category/:id`, `/music/playlist/:id`
  - Components in `components/music/`: `artist_list`, `artist_view`, `album_grid`, `album_view`, `folder_tree`, `playlist_list`, `playlist_view`, `playlist_panel` (persistent right-side), `track_list`, `manage_categories`
  - `player.rs`: persistent audio player bar with play/pause, skip, queue display, progress
  - `PlayerState` context with queue, current index, playing state
  - **Lock-screen / OS controls**: `hooks/media_session.rs` integrates with the browser MediaSession API; `hooks/native_audio.rs` is the Tauri/Android bridge for background playback
  - Hooks: `use_music.rs` (with `LibraryScope` enum), `use_player.rs`, `use_playlists.rs`, `use_playlist.rs` (one open playlist; a refused change puts the stored order back), `use_music_categories.rs`

## File Viewer

In-browser file viewing for multiple content types.

- **`file_viewer.rs`**: image lightbox (via `lightbox.rs`), plain text viewer, native external opener for PDFs/unsupported types, audio playback, password-vault opener (KeePass `.kdbx`)
- **Text editor**: saves only onto the version it loaded. If somebody else changed the file, it asks whether to discard your text or replace theirs; closing the editor with unsaved text asks first. Text left behind by the Back button, a new sign-in or a reload is kept (`use_text_drafts.rs`), and a notice on every page offers to continue. Browsers keep drafts for the life of the tab. The desktop and Android apps also keep them over a restart. If local storage fails, the editor warns you to save or copy the text and retries automatically. Files above 1 MB or with invalid UTF-8 are read-only. If a file becomes read-only or cannot be loaded, you can still copy the draft or retry loading. The editor preserves Windows line endings
- **Markdown**: HTML inside a document is shown as text and unsafe links are dropped, so an uploaded file cannot run scripts in the viewer's session
- Accessed from file item click or context menu

## Public Share Links

Share files and folders via public links with optional access controls.

- **DB**: `Share` model with `token`, `resource_type` (File/Folder), `resource_id`, `owner_id`, `password_hash`, `expires_at`, `download_count`, `max_downloads`
- **Public routes**: `GET /api/public/{token}` (share info), `GET /api/public/{token}/contents?folder_id=` (list a folder inside a folder share), `GET /api/public/{token}/download?file_id=` (download; `file_id` only for folder shares), `POST /api/public/{token}/verify` (password check)
- **Password protection**: a correct password sets an HttpOnly cookie holding a one-hour grant, an HMAC keyed by the share's password hash. Until then the info route withholds name and size, and listing and download return 401.
- **Scope**: only live items owned by the sharer and located below the shared folder are reachable. Trashing the resource, deleting the share, expiry and an exhausted download limit all return the same 404. In a folder share every downloaded file counts towards the limit.
- **Authenticated routes**: `GET /api/shares`, `POST /api/shares`, `DELETE /api/shares/{id}`
- **Frontend**: `share_dialog.rs` modal (password, expiry, download limit); `public_share.rs` landing page on the `/share/:token` route (outside the main layout, no account needed); `use_shares.rs` hook; `shares_page.rs` aggregates outgoing public links + folder shares.

## Folder Shares (with Uncloud users)

Share a folder directly with another Uncloud user (in addition to anonymous public links).

- **DB**: `folder_shares` collection; `FolderShare` model with `folder_id`, `owner_id`, `shared_with_user_id`, `permission` (`SharePermissionModel::Read | Write`), `created_at`
- **Authorisation**: `services/sharing.rs` walks up the folder ancestry to resolve the effective permission for a path — a parent share grants access to all descendants. Moving something out of a shared folder needs the owner; what a grantee creates inside belongs to the owner. Grantees, read-only ones included, keep their own mount name and gallery and music settings; the sync default is the owner's
- **API**:
  - `POST /api/folder-shares` — create
  - `GET /api/folder-shares/by-me` — folders I've shared with others
  - `GET /api/folder-shares/with-me` — folders shared with me ("inbox")
  - `GET /api/folder-shares/folder/{id}` — shares for a specific folder I own
  - `PUT /api/folder-shares/{id}` — change permission
  - `DELETE /api/folder-shares/{id}` — revoke
- **SSE**: `FolderShared` / `FolderShareRevoked` events fire to both sides so UIs update live; file and folder changes inside a shared folder reach everybody it is shared with
- **Frontend**: `folder_share_dialog.rs` (per-folder share dialog), `shares_page.rs` (share links, shared by me, shared with me)

## Two-Factor Auth (TOTP)

Time-based one-time-password 2FA, opt-in per user.

- **DB**: `User.totp_enabled: bool` + `User.totp_secret: Option<String>` (Base32, **not** encrypted at rest); `totp_challenges` collection holds short-lived two-step-login tokens; `User.totp_attempts` records recent attempts
- **Setup flow**: `POST /api/auth/totp/setup` returns `{ secret, otpauth_uri, qr_svg, recovery_codes }`, where `qr_svg` is a PNG data URI despite its name; the UI shows the QR code and the secret for manual entry. `POST /api/auth/totp/enable` with a verifying code activates it; `POST /api/auth/totp/disable` removes it (requires a TOTP or recovery code)
- **Login flow**: `POST /api/auth/login` returns `LoginResponse { totp_required: true, totp_token: <challenge> }` if TOTP is enabled; client then `POST /api/auth/totp/verify` with `{ totp_token, code }` (TOTP or one-time recovery code) and gets a session. After 10 attempts within 15 minutes, counted per user across all challenges, further codes get 429.
- **Desktop and Android apps**: the web view asks for the password and the code, on first setup as well as later. It then requests a second session for the sync engine through `POST /api/auth/device` with `new_session: true` and passes that session and its rotating refresh credential to the native side (`hooks/native_session.rs` → `adopt_session`). The native side renews the session by itself after a restart, an expiry or a 401, without the password or a code (`uncloud-client/src/session.rs`). The credential is kept in the OS keyring or its encrypted-file fallback; the password is no longer stored, except for servers that do not support `new_session`.
  - Installs that still hold a password trade it for a credential at the next sign-in and then delete it. If the account already uses TOTP, they ask for one sign-in.
  - On desktop the web view shares the engine's session, listed as "`<host>` (desktop app)". Logging out of the web view leaves sync running; Disconnect ends both. On Android they are two entries, the phone's name and "Android file sync"; while the app itself is signed in, it signs a revoked sync engine in again at the next start, so revoke both for a lost phone.
  - A password change signs the engine out. On Android the app signs it in again when the change was made there; otherwise the app asks for a sign-in.
- **Android device sessions**: Android requests a rotating refresh credential after password/TOTP login. The server stores only its SHA-256 hash in `device_refresh_tokens`; Android encrypts the raw credential with a non-exportable Keystore key. App startup, foregrounding, and the first authenticated `401` can renew and retry without prompting for the password. Existing installations upgrade their still-valid session through `POST /api/auth/device`.
- **Admin override**: `POST /api/admin/users/{id}/reset-totp` clears `totp_secret` (lockout recovery)
- **Frontend**: TOTP setup/disable in `settings.rs` Profile tab; two-step login form in `auth/login.rs`

## User Invites & Registration Modes

Configurable registration policy + invite-only sign-up.

- **Modes** (`auth.registration` in config.yaml):
  - `open` — anyone can register
  - `approval` — anyone can register; account is `pending` until an admin approves it
  - `invite_only` — only users with an invite token can register
  - `disabled` — no public registration (admin can still create users)
  - `demo` — adds a "Try Demo" button that mints ephemeral accounts (disabled after `auth.demo_ttl_hours`)
- **DB**: `invites` collection with `{ token, comment, role, expires_at, used, used_by }`
- **API**:
  - `GET /api/auth/server-info` — public; returns registration mode (used by login UI)
  - `GET /api/auth/invite/{token}` — public; validates an invite token before sign-up
  - `POST /api/auth/demo` — public; creates an ephemeral demo account (when mode == `demo`)
  - `GET/POST /api/admin/invites`, `DELETE /api/admin/invites/{id}` — admin invite CRUD
  - `POST /api/admin/users/{id}/approve` — admin approval (when mode == `approval`)
- **Frontend**: `/invite/:token` route validates and prefills register form; admin invite UI in `settings.rs` admin tab; user lifecycle controls (approve / disable / enable / change role / reset password / reset TOTP) in admin Users tab

## Versioned API + Scoped Bearer Tokens

Stable surface for sidecar apps and scripts.

- Every authenticated route is mounted under both `/api/...` and `/api/v1/...`. Use `/api/v1/` for any external consumer; the unversioned form is the legacy/internal surface.
- **Scoped Bearer tokens**: users mint personal API tokens for scripts, CLI tools, or sidecar apps.
  - **DB**: `api_tokens` collection; `ApiToken` model stores SHA-256 hash only (raw token shown once on creation)
  - **API**: `POST /api/v1/auth/tokens` (create — returns raw token), `GET /api/v1/auth/tokens` (list metadata), `DELETE /api/v1/auth/tokens/{id}` (revoke)
  - **Auth**: `auth_middleware` accepts `Authorization: Bearer <token>` in addition to session cookies
- **OAuth 2.1 authorization server**: Uncloud is its own OAuth provider. Public clients (Claude.ai's MCP connector, `claude mcp add`, third-party apps, future federation) register dynamically (RFC 7591), walk the standard authorize → token flow with PKCE, and receive scoped access tokens (`files:read`, `files:write`, `files:delete`). Discovery via `/.well-known/oauth-authorization-server` (RFC 8414) and `/.well-known/oauth-protected-resource` (RFC 9728). Refresh tokens rotate on use. Connected apps are listed and revocable in **Settings → Account → Connected apps**. Legacy personal access tokens continue to work unchanged. See [docs/oauth.md](oauth.md) for the full design.

## App Platform (sidecar HTTP services)

Sidecar processes register themselves with Uncloud and get auth, file storage, real-time events, and a sidebar slot for free.

- **Architecture**: each app is an independent HTTP server bound to localhost. Uncloud reverse-proxies `/apps/{name}/*` to its `base_url` so the browser sees a single origin (cookies and Bearer tokens flow without CORS).
- **Registration**: `POST /api/v1/apps/register` (public, secret-protected via `apps.registration_secret` in config) is called by an app on startup; payload `{ name, nav_label, icon, base_url, secret }`. Server upserts an `App` doc and returns `{ id, name, db, db_uri }` so apps can also share a Mongo database namespace.
- **Webhook delivery**: `POST /api/v1/apps/webhooks` registers a URL + event subscription + signing secret. `apps::deliver_webhooks` fans out events with HMAC signatures and exponential-backoff retries.
- **Sidebar nav**: `GET /api/v1/apps` returns apps enabled for the current user; `sidebar.rs` consumes this via `use_apps::list_apps()` and renders dynamic entries below the static sections.
- **Managed apps**: `apps.managed[]` in config lists local sidecar processes the server should supervise. `main.rs` spawns each one with the configured env (port, registration secret, Uncloud URL) and a restart policy (`always` / `on-failure` / `never`) with backoff. Useful for shipping the server + apps as a single unit (e.g. systemd or Docker Compose).
- **Models**: `App { name, nav_label, icon, base_url, enabled_for: Vec<ObjectId> }`, `Webhook { app_id, url, events, secret_hash }`
- **Routes**:
  - Public v1: `POST /api/v1/apps/register`, `POST /api/v1/apps/webhooks`
  - Auth v1: `GET /api/v1/apps`
  - Admin v1: `DELETE /api/v1/admin/apps/{name}`, `DELETE /api/v1/admin/apps/webhooks/{id}`
  - Auth (outside `/api`): `ANY /apps/{name}/*` (reverse proxy)

## S3-Compatible API

Standard S3 tools (`s5cmd`, `rclone`, `aws-cli`, Cyberduck) work against Uncloud without any custom client.

- **Mounted at**: `/s3` (path-style URLs only). One bucket per user, named after the user's username.
- **Auth**: `middleware/sigv4.rs` implements AWS Signature V4 verification — parses `Authorization: AWS4-HMAC-SHA256`, reconstructs the canonical request and string-to-sign, derives the signing key via four HMAC-SHA256 rounds, and constant-time-compares signatures. Looks up the secret in the `s3_credentials` collection by `access_key_id`.
- **Credentials API** (cookie/Bearer auth, v1-only):
  - `POST /api/v1/s3/credentials` — generate keypair (returns secret once)
  - `GET /api/v1/s3/credentials` — list access keys for current user
  - `DELETE /api/v1/s3/credentials/{id}` — revoke
- **Operations supported** (`routes/s3.rs`):

| Operation | HTTP |
|---|---|
| `ListBuckets` | `GET /` |
| `ListObjectsV2` | `GET /{bucket}?list-type=2[&prefix=][&delimiter=][&max-keys=][&start-after=][&continuation-token=]` |
| `ListObjects` | `GET /{bucket}[?prefix=][&delimiter=][&max-keys=][&marker=]` |
| `HeadObject` | `HEAD /{bucket}/{key}` |
| `GetObject` | `GET /{bucket}/{key}` (+ range requests) |
| `PutObject` | `PUT /{bucket}/{key}` |
| `CopyObject` | `PUT /{bucket}/{key}` with `x-amz-copy-source` |
| `DeleteObject` | `DELETE /{bucket}/{key}` |
| `DeleteObjects` | `POST /{bucket}?delete` (batch, XML body) |
| `CreateMultipartUpload` | `POST /{bucket}/{key}?uploads` |
| `UploadPart` | `PUT /{bucket}/{key}?partNumber=N&uploadId=X` |
| `UploadPartCopy` | same, with `x-amz-copy-source[-range]` |
| `CompleteMultipartUpload` | `POST /{bucket}/{key}?uploadId=X` |
| `AbortMultipartUpload` | `DELETE /{bucket}/{key}?uploadId=X` |

- **Uploads** may use `aws-chunked` framing (`routes/s3_body.rs`); parts of a multipart upload may arrive in parallel, in any order, and repeatedly. Overwriting an object archives its previous content as a version. A key ending in `/` creates a folder.
- **Deletes** go to the trash, like deletes in the web UI, and count against the quota until the trash is emptied.
- **Limits**: ETags are SHA-256, not MD5. Every key segment must be a valid file name (no empty segment, `.` or `..`). Tagging, ACLs and other object subresources answer `501 NotImplemented`.
- **XML responses** via `quick-xml` + `serde`; mirrors the official S3 wire format.
- **Settings UI**: "S3 Access Keys" panel in `settings.rs` (lines ~348–487) — list keys, generate new (one-time secret display + clipboard copy), revoke. Sample `s5cmd` invocation:
  ```bash
  s5cmd --endpoint-url http://localhost:8080/s3 \
        --credentials-file ~/.aws/uncloud \
        ls s3://alice/
  ```
- **Storage layer is reused as-is**: the S3 API is purely a new HTTP surface over the same `StorageBackend`/file model.

## Tasks / Projects

Todoist-style task manager with projects, sections, subtasks, comments, attachments, and shared projects.

- **Models** (`models/task.rs`):
  - `TaskProject { name, color, view: ProjectView (List/Board/Schedule), members: Vec<ProjectMember> }`
  - `ProjectMember { user_id, permission: ProjectPermission (Owner/Editor/Viewer) }`
  - `TaskSection { project_id, name, position }` — Kanban columns
  - `Task { project_id, section_id, parent_task_id, title, description, status (Open/InProgress/Done/Archived), priority (Low/Medium/High/Urgent), due_at, recurrence, assignee_id, labels: Vec<String>, attachments: Vec<ObjectId>, position }`
  - `TaskComment { task_id, author_id, body, created_at }`
  - `TaskLabel { project_id, name, color }`
- **Server API** (full): projects CRUD + members, sections CRUD + reorder, labels CRUD, tasks CRUD + reorder, subtasks (`POST /tasks/{id}/subtasks`), promote subtask to top-level, status update, comments CRUD, file attachments (link/unlink existing files), schedule (`GET /tasks/schedule` — date-grouped upcoming tasks), assigned-to-me feed.
- **Feature flag**: all `/tasks/...` handlers are behind the Tasks feature gate: `features.tasks` must be enabled server-wide and the user must not have `tasks` in `disabled_features`.
- **Frontend** (`components/tasks/`):
  - `mod.rs` — page shell + project list
  - `board_view.rs` — Kanban: sections as columns, drag-drop tasks between columns
  - `list_view.rs` — flat list with grouping
  - `schedule_view.rs` — calendar / agenda view
  - `task_detail.rs` — drawer with description, comments, subtasks, attachments, labels chip-input + create-inline picker
  - `project_settings.rs` — members, sections, labels CRUD (8-colour palette, rename/recolour/delete with cascade)
- **Routes**: `/tasks`, `/tasks/project/:id`, `/tasks/assigned` (cross-project assigned-to-me feed)
- **Labels**: project-scoped (`TaskLabel { project_id, name, color }`); tasks store `labels: Vec<String>` of label *names*, with server-side cascade on rename/delete. UI renders coloured name chips on both board cards and list rows (max 2 + overflow on list rows); label colours are looked up from the project's catalogue with a stable grey fallback. Filter strip (`LabelFilterBar` in `tasks/mod.rs`) at the top of board/list views narrows visible tasks (OR semantics).
- **Live updates** send `ServerEvent::TaskChanged` to the project owner and members. The board, list and schedule refetch tasks. Project and membership changes omit `task_id` and refresh the sidebar, project page and open task details. Untouched fields display the latest task returned by the server, even when the event stream is disconnected.
- **Loading and retries**. If the initial project or task load fails, **Retry** stays available during background recovery. A stalled task read times out after 30 seconds and retries once automatically. Live changes during a read queue one follow-up so a busy project can still show results. Permissions and labels refresh independently. Editing stays off until the project confirms the user's permissions.
- **Task text edits** keep unsaved titles, descriptions and status notes in the open panel across refreshes. Retry with **Retry** or by reopening and leaving the field. If someone changed the same field, compare the saved version with the draft and choose **Discard draft** or **Use my version**. Text that did reach the server although the answer got lost counts as saved. A temporary refresh failure keeps the editor open and shows a warning.
- **Draft recovery** lets viewers copy or discard local drafts after losing edit permission. If the server confirms the task was deleted or is no longer accessible, the panel stops refreshing and shows only unsaved text, including comments, for copying or discarding. The project page of a project that is gone waits for the panel to be closed before it leaves. This includes unfinished subtask titles, new comments and comment edits, even while a save is pending. A confirmed project removal opens recovery even if loading the individual task fails. Switching to another project closes the panel unless it holds unsaved text; then it stays until the text is saved or the panel is closed. Closing the panel discards these drafts. If access returns, reopen the task to start a new editing session.
- **Concurrent updates** use optional `expected_title`, `expected_description` and `expected_status_note` values on `PUT /api/tasks/{id}`. The server compares them in the database write and returns HTTP 409 on a mismatch. Even an explicit overwrite checks the displayed version. Older clients that omit these fields continue to save unconditionally.
- **Clear completed** uses `DELETE /api/tasks/{id}?done_only=true` for each selected task. If someone reopened it, the server returns 409 and keeps its comments and subtasks.
- **Repeating tasks**: completing one moves the same task to its next date and reopens it and its subtasks; dates that have already gone by are skipped. The client sends its own date (`today` in the status request, `?today=` for the schedule), because the server only knows UTC. `clear_recurrence: true` removes the rule; an empty `section_id` takes a task out of its section.
- **Permissions in the UI**: viewers see the project as "View only" and can comment; project settings are shown to admins only. Removing a member unassigns their tasks.

## Passwords (KeePass Vaults)

Open KeePass-format password databases (`.kdbx`) directly in the browser.

- The vault file lives in normal Uncloud storage like any other file; opening it decrypts in the browser only — the server never sees the master key.
- **Formats**: reads KDBX 3 and KDBX 4 and always writes KDBX 4.1 (new vaults use Argon2id). The page says so before an older vault is converted. Files are read and written with the `keepass` crate.
- **Entries**: search, groups, custom and protected fields, a password generator, history on every edit, TOTP codes (all common KeePass ways of storing the secret), and the vault's own recycle bin with restore.
- **Saving**: changes stay in the browser until "Save". The save sends the checksum of the version that was opened, so a vault changed elsewhere in the meantime is not overwritten: the page offers "Save as a copy" or "Overwrite" (the replaced file stays in the version history).
- **Locking**: the vault stays open while moving between pages. After five minutes without use or on sign-out, the vault locks immediately, even during a save. Sign-out waits up to five seconds for saving, including an upload already in progress. Ordinary saves time out after 15 seconds plus the time a 0.5 Mbit/s connection needs for the file. If a timed-out upload did reach the server, the next save recognises it instead of reporting a conflict. If saving fails, changes stay in memory for recovery with the master password in the same tab. Opening another vault prompts you to save or discard changes first.
- **Recent vaults**: per-user list of last-opened vaults, persisted server-side so it follows you across devices. Backed by `vault_recents` (a key on `user_preferences` documents).
  - `GET /api/vault-recents`, `POST /api/vault-recents` (capped at 10, dedupes by file_id, MRU-ordered), `DELETE /api/vault-recents/{file_id}`
- **Frontend**: `components/passwords.rs` (route `/passwords`) has the vault picker and the vault browser; `vault.rs` holds the vault logic without any UI, `hooks/use_vault.rs` opens, saves and locks, and the app-wide `VaultSession` in `state.rs` keeps the open vault.

## Dashboard

Configurable home page with selectable tiles.

- **DB**: `UserPreferences.dashboard_tiles: Vec<String>` (ordered list of tile IDs)
- **API**: `PUT /api/v1/auth/me/preferences` `{ dashboard_tiles: [...] }`
- **Frontend**: `components/dashboard.rs` (route `/dashboard`) renders tiles like recent files, gallery, tasks summary, etc. `all_tile_ids()` enumerates available tiles; users pick which to show and in what order.

## Sync Audit Log

Per-user record of change-inducing operations (uploads, renames, moves, deletes, restores) for cross-device coherence and forensics.

- **DB**: `sync_events` collection with TTL index (`config.sync_audit.retention_days`) + per-user cap (`max_records_per_user`, pruned by background task)
- **Recording**: change-inducing handlers call `routes/audit.rs` helpers (`file_event`, `folder_event`, `summary_event`) which write to `services/sync_log::SyncLogService`
- **Source classification**: `SyncEventSource` distinguishes `UserWeb` / `UserDesktop` / `UserMobile` / `Sync` / `Admin` / `Public` / `System`; `SyncClientOs` carried alongside (`Linux`/`Windows`/`Macos`/`Android`/`Ios`/`Unknown`)
- **API**: `GET /api/sync-events?limit=&before=` returns `SyncEventListResponse { events, has_more }`
- **SSE**: `ServerEvent::SyncEventAppended { event }` broadcasts new rows to other tabs/devices live
- **Frontend**: `use_sync_events.rs` hook; consumed by Settings → Activity (and used by `uncloud-sync` to short-circuit redundant work)
- **Config**: `sync_audit.enabled` (default true), `sync_audit.retention_days` (default 7), `sync_audit.max_records_per_user` (default 10000)

## Admin

Admin panel for storage and user management. Guarded by `admin_middleware`.

- **Storage management**: `GET/POST /api/admin/storages`, `PUT/DELETE /api/admin/storages/{id}`
- **Storage rescan**: `POST /api/admin/storages/{id}/rescan` kicks off a background job that imports any orphan filesystem content into MongoDB; progress streams via `ServerEvent::RescanProgress` / `RescanFinished`. `GET /api/admin/rescan-jobs/active`, `GET /api/admin/rescan-jobs/{id}`, `POST /api/admin/rescan-jobs/{id}/cancel`. Service in `services/rescan.rs`.
- **User management**: `GET/POST /api/admin/users`, `PUT/DELETE /api/admin/users/{id}` plus lifecycle ops: `POST .../approve`, `POST .../disable`, `POST .../enable`, `POST .../reset-totp`, `POST .../reset-password`, `POST .../role`
- **Invite management**: `GET/POST /api/admin/invites`, `DELETE /api/admin/invites/{id}`
- **Processing rerun**: `POST /api/admin/processing/rerun` re-enqueues every applicable file across all processors
- **Frontend**: admin sections in `settings.rs` (only visible when `AuthState.is_admin()`)
- **User model**: `UserRole` enum (Admin/User), `quota_bytes: Option<i64>`, `used_bytes: i64`, `status` (Active/Pending/Disabled), `disabled_features: Vec<String>`

## Duplicate Detection

Find and clean up duplicate files in your library. Detection is exact-match
on `checksum_sha256`; the UI collapses the noisy cases server-side so a
mirrored backup folder shows as one card, not thousands.

- **Algorithm**: aggregation pipeline `$group` by checksum (live, non-empty
  files only), then folder-pair classification — Equal pairs cluster into
  mirror groups via union-find; strict subsets become subset cards;
  everything else is rendered as per-hash stray sets.
- **API**: `GET /api/duplicates` returns the full report
  (`mirror_clusters`, `subsets`, `stray_sets` plus a `total_wasted_bytes`
  summary).
- **Bulk delete** uses `DELETE /api/files/{id}/duplicate` for up to eight files
  at a time. Mirror and subset cards pair each candidate with a retained copy
  and send the scanned checksum and both folder IDs. The server checks both
  files before moving the candidate to trash. A changed pair returns 409.
  Stray cards also check the checksum and require a retained copy unless
  the user explicitly selects all copies.
- **Smart picker**: mirror clusters default to the shallowest path that
  doesn't match a backup-suggestive segment (`Backup`, `Archive`, `Old`,
  `Trash`, `.uncloud`); user can override via the dropdown.
- **DB index**: partial index on `(owner_id, checksum_sha256)` filtered by
  `deleted_at: null, size_bytes: { $gt: 0 }`.
- **Frontend**: `/duplicates` route, sidebar entry next to Trash;
  `components/duplicates.rs` (page + `MirrorCard` + `SubsetCard` +
  `StrayCard`); `hooks/use_duplicates.rs`.
- Design: [duplicate-detection.md](duplicate-detection.md).

## Backup

`uncloud-server backup` writes a single deduplicated, encrypted snapshot of the entire instance — database state plus all file blobs — to a [Restic](https://restic.net/)-format repository. Built on [`rustic_core`](https://docs.rs/rustic_core/) so repos are byte-compatible with the official `restic` CLI.

- **Subcommands**: `backup init`, `backup create`, `backup list`, `backup check`, `backup prune`, `backup unlock`, `backup restore` (all under `uncloud-server backup`)
- **Snapshot contents**: NDJSON dump per MongoDB collection (engine-neutral, not BSON wire format) plus all file blobs organised under `/files/{owner}/{logical path}`. Versions are included by default; trash is opt-in.
- **Repo backends**: SFTP, S3 / B2 / R2, Azure, GCS, REST server (with append-only mode), rclone, or local. Configured per `target` in `config.yaml` under `backup.targets`.
- **Restore is in-place**: writes DB documents back into MongoDB and blobs back into matching storage backends (matched by name; falls back to default storage). No "extract to a path" mode, since that doesn't model multi-backend installations.
- **`uncloud:complete` tag**: applied post-flight only after verifying zero source-read failures. Untagged snapshots indicate "not verifiably complete" (errors, crash, interrupted run).
- **Locking**: `backup_lock` collection enforces single-writer exclusion across runs; `backup unlock` clears a stale lock from a crashed run.
- **Modules**: `crates/uncloud-server/src/backup/` — `config`, `create`, `dump`, `lock`, `manage`, `repo`, `restore`, `source`, `uri`.
- Design: [backup.md](backup.md).

## File Sync (Folder-Level Strategy)

Per-folder sync strategy configuration for the desktop sync engine.

- **`SyncStrategy` enum** in `uncloud-common`: Inherit, TwoWay, ClientToServer, ServerToClient, UploadOnly, DoNotSync
- **API**: `GET /api/folders/{id}/effective-strategy` (resolves inheritance up the parent chain), `GET /api/sync/tree` (full folder tree with strategies)
- **Frontend**: right-click folder -> "Sync settings..." opens a strategy dropdown modal
- **Activity broadcast**: `SyncEngine::activity()` returns a `tokio::sync::watch::Receiver<SyncActivity>` (Idle/Polling/Transferring) consumed by the desktop tray icon to show transfer indication without blinking on quiet polls.

## Desktop App (Tauri v2)

Tray-only desktop application that bundles the Dioxus web frontend and provides local file sync.

- **Architecture**: Tauri v2 with `frontendDist: src-frontend` serving the bundled Dioxus build
- **Tray menu**: Open Uncloud / Sync Now / Quit
- **First-run**: `/setup` route for server URL configuration; seeds `api_base` via Tauri invoke
- **Sync**: uses `uncloud-client` for HTTP and `uncloud-sync` for two-way sync with SQLite journal. Fires one immediate sync after engine init at every entry point (ensure_engine / login / auto-login) so users see server state without waiting for the 60s poll tick.
- **Tray indicator**: subscribes to `SyncEngine::activity()`; swaps `tray-idle.png` ↔ `tray-syncing.png` only on `Transferring` (download/upload), not on quiet `Polling` ticks.
- **Streamed transfers**: the engine uploads and downloads in 256 KiB chunks (`LocalFs::read_stream` / `write_stream`, `Client::upload_stream` / `download_file_stream`), so a transfer costs one chunk of memory on the client whatever the file size. A download is written to a temporary file (`.uncloud-download-<uuid>.uncloud-part` beside the destination on desktop, the app cache directory on Android) and replaces the destination only when complete, keeping the replaced file's permission bits. Walkers skip those files, and what a killed download left behind is removed at the start of the next run. On desktop an upload declares its length (`Content-Length`) and sends exactly that much. The server's simple-upload and content-update endpoints still buffer the request body.
- **Local deletes and renames**: a tracked file or folder removed locally is deleted on the server (to Trash) once the absence has been confirmed on a later scan at least 30 seconds on; a folder renamed or moved locally is renamed or moved on the server in place, and a folder renamed or moved on the server is renamed or moved locally (copied where the platform cannot move it in one step). A server-side change to an item wins over its local deletion. See [sync-local-deletion-tracking.md](sync-local-deletion-tracking.md).
- **Filesystem watcher**: `desktop/src/file_watcher.rs` uses the `notify` crate (recursive, 2s debounce) to react to local edits between poll ticks. Only changes count: opening and reading files is filtered out, because every sync opens the folders it scans and would otherwise trigger the next one. Self-induced events from sync writes are tolerated — the engine has its own no-op detection.
- **Autostart**: `tauri-plugin-autostart` registers the app at OS login; default-on the first time (gated by an `autostart_decided` sentinel in the app config dir). Toggle in Settings → Sync.
- **Auto-login at start**: signs in with the saved config and the device credential from the OS keyring (or its encrypted-file fallback), then syncs. At session start the app can run before the keyring service or the network is up, so an attempt that fails for a reason that may pass (keyring unreachable, server unreachable, 408/425/429/5xx) is repeated after 1 s, doubling to once a minute, until it succeeds. It stops for good when the server refuses the credentials, when the keyring still holds nothing after a few attempts, or when a manual login, lazy init or disconnect got there first. The webview is told the attempt is pending for as long as it is being retried.
- **CORS**: server allows `tauri://localhost` and `https://tauri.localhost` with credentials
- **Build**: `./build-desktop.sh` at workspace root (dx build -> copy to src-frontend -> cargo build)
- **Linux deps**: `webkit2gtk4.1-devel`, `libsoup3-devel`, `libappindicator-gtk3-devel`

## Real-Time Events (SSE)

`EventService` broadcasts `ServerEvent` variants to per-user channels. Frontend subscribes at `/api/events`.

Variants:
- `FileCreated` / `FileUpdated` / `FileDeleted` / `FileRestored`
- `FolderCreated` / `FolderUpdated` / `FolderDeleted`
- `FolderShared` / `FolderShareRevoked`
- `UploadProgress { upload_id, progress }`
- `ProcessingCompleted { file_id, task_type, success }`
- `RescanProgress { ... }` / `RescanFinished { ... }`
- `SyncEventAppended { event }`
- `TaskChanged { project_id, task_id }` — fans out to project owner + members on any task / section / label CRUD; `task_id` is `Some` for single-task changes, `None` for bulk (reorder, label/section CRUD) and for the project itself (name, colour, members, deletion)
- `ShoppingChanged { list_id }` — a list or its items changed; `None` for the user's own catalogue

Browsers allow six connections to a server for all tabs together, so `use_events` shares one `EventSource` per tab between all components.

`FileBrowser` and other views refresh on relevant events; thumbnail updates trigger image re-render via a per-file version counter (`thumb_vers: HashMap<String, u32>`). `BoardView` / `ListView` / `ScheduleView` / `TasksProjectPage` subscribe to `TaskChanged` and refetch their data (tasks, sections, label catalogue, schedule) live.

## Shopping Lists

A lightweight shopping-list companion app that shares the Uncloud session. Users maintain a per-user catalogue of items (with categories and shops) and group them into shareable lists; items on a list can be checked off as purchased, and a list can be shared with other Uncloud users.

- **Model** (MongoDB collections):
  - `shopping_categories` — `ShoppingCategory { owner_id, name, position }` (ordered labels used to tag items and shops)
  - `shops` — `Shop { owner_id, name, categories: Vec<String> }` (user's stores; each shop claims a set of categories so items auto-associate)
  - `shopping_items` — `ShoppingItem { owner_id, name, categories, shop_ids, notes }` (the catalogue; re-used across lists)
  - `shopping_lists` — `ShoppingList { owner_id, name, shared_with: Vec<ObjectId> }`
  - `shopping_list_items` — `ShoppingListItem { list_id, item_id, checked, recurring, quantity, position }` (join row; `recurring` items stay on the list when "remove purchased" is invoked)
- **Access control**: `list_access_filter` lets either the owner or any user in `shared_with` read/mutate a list's rows; catalogue (categories/shops/items) is always owner-scoped. Items on a shared list that come from another member's catalogue carry `added_by`: everybody can check them off or change the quantity, only that member can change name, categories and shops. Only the owner renames, shares or deletes a list; members see `shared_by` and can leave it (`DELETE /api/shopping/lists/{id}/share/{own username}`).
- **Duplicate names** are compared ignoring case. Adding an unchecked item again returns 400. Re-adding a bought item unchecks the same row, even if its contributor left. Re-adding with `recurring: true` turns recurrence on; `false` or no flag keeps the setting, because apps up to 0.3.2 always send `false`. A new row defaults to false. The editor saves only fields changed since it opened.
- **Live updates**: every change emits `ServerEvent::ShoppingChanged` to the owner and the members of the list, or to the owner alone for catalogue changes; the page then reloads its data.
- **Feature flag**: `require_shopping` checks `features.shopping` (server-wide) and `user.disabled_features` (per-user opt-out via `PUT /api/auth/me/features` `{ "shopping": false }`).
- **Frontend**: `components/shopping.rs` provides `ShoppingPage` (list index + shops/categories/items management) and `ShoppingListView` (per-list view with check/uncheck, inline item inlet, drag-to-reorder, "remove purchased" bulk action); routes `/shopping` and `/shopping/list/:id`.
- **Marking as purchased**: `PATCH /api/shopping/lists/{id}/items/{item_id}` with `{ "checked": true }`; bulk cleanup via `POST /api/shopping/lists/{id}/remove-purchased` which deletes all checked non-recurring rows.

## Finance Tracker

A self-hosted personal expense tracker — multi-account, multi-currency (per-currency totals, no FX conversion), with idempotent CSV import, user-editable import schemas, undoable import runs, IBAN-driven account auto-creation, reconciliation snapshots, a categorization-rules engine, and informal-IOU settlements.

- **Model** (MongoDB collections; all nine backed up):
  - `finance_accounts` — `FinanceAccount { owner_id, name, account_type, currency, opening_balance_minor, iban, archived_at }`. `iban` is normalized (whitespace stripped, uppercased) with a partial unique index per `(owner_id, iban)`.
  - `finance_categories` — `FinanceCategory { owner_id, parent_id, name, colour }`.
  - `finance_transactions` — `FinanceTransaction { owner_id, account_id, currency, amount_minor, description, date, source_ref, raw_bank_category, notes, tags, legs, import_run_id, source_snapshot_id, merged_imports, statement_rows }`. The import run identifies the active source. The snapshot links a reconciliation adjustment to its balance check.
  - `finance_import_schemas` — `ImportSchema { … delimiter, encoding, decimal_separator, date/amount/iban/raw_category columns, currency_source, is_builtin, builtin_id }`. The Sparkasse CAMT V8 template is seeded as a builtin on first list; users clone it to get an editable copy.
  - `finance_import_runs` — `ImportRun { schema_id, source { kind: upload | uncloud_file, filename, size_bytes, sha256, uncloud_file_id? }, status: pending | applied | reverted, summary { created, skipped_duplicate, errored }, errors }`. Reverting an import deletes transactions that belong only to that import. Entries survive if they were also entered manually, or if another active import lists them or was merged into them; they then belong to that import. Only applied imports for the same owner and account can inherit transactions. An interrupted import remains pending and can be reverted from Imports. The run stays in the audit trail.
  - `finance_balance_snapshots` — `BalanceSnapshot { account_id, on_date, actual_balance_minor, note, adjustment_transaction_id }`. Backs the Reconcile flow; drift against later imports is detected on read.
  - `finance_rules` — `FinanceRule { name, pattern, pattern_kind: substring | starts_with | wildcard | regex, case_insensitive, category_id, priority, enabled }`. Applied during import (first match wins, ordered by priority) and on demand via `POST /finance/rules/apply`. Never overwrites legs whose `category_source = user`.
  - `finance_settlements` — `FinanceSettlement { owner_id, counterparty, direction: owed_to_me | owed_by_me, amount_minor, currency, category_id, description, notes, opened_at, next_payment_at, source_transaction_id, status: open | settled | forgiven, closed_at }`.
  - `finance_settlement_entries` — `SettlementEntry { owner_id, settlement_id, kind: payment | forgiveness | charge, counterparty (per-entry override for group settlements), amount_minor, date, linked_transaction_id, note }`. Entries are the source of truth: totals are aggregated from this collection at read time (outstanding = amount + charges − payments − forgiveness) and status is recomputed on every entry write. A `charge` may land on a settled settlement and reopens it; deleting a settlement cascades to its entries.
- **Money**: stored as `i64` minor units; v0 assumes two-decimal currencies (EUR, USD, GBP, …). JPY-style zero-decimal currencies are unsupported.
- **Splits**: each transaction embeds a `legs: Vec<TransactionLeg>` array. v0 writes a single leg per transaction (the importer, rules engine, and reconciliation all touch `legs[0]`), but the aggregation routes already `$unwind` legs so a future split UI gets correct per-leg category attribution for free.
- **Provenance**: each leg carries `category_source: Unset | User | Rule` plus `rule_id` so re-runs and re-imports leave manual categorisations alone.
- **Feature flag**: `require_finance` checks `features.finance` server-wide and `user.disabled_features` per-user.
- **CSV import**: `POST /api/finance/import` accepts a multipart upload (`account_id?`, `schema_id`, `csv`) and runs the bytes through the generic schema-driven parser in `crates/uncloud-server/src/finance_import/`. `account_id` is optional when the schema declares an `iban_column` — the importer either matches an existing account by IBAN or creates one (`Account •••<last-4>`) and returns it via `auto_created_account`. Each row runs through the user's rules before insertion (first-match wins, ordered by `(priority, _id)`).
- **Idempotent re-imports**: each parsed row produces a deterministic `source_ref` (SHA-256 prefix over the row's fields, or the bank-ref column when the schema declares one). The importer compares matching references against the original bank date and signed amount, including references retained after a merge. For older entries without these values, it uses the earliest available ledger date and amount, preserved across edits, merges and ownership transfers. Even identical CSV rows can produce different dates or signs under another schema. A match updates statement history and preserves user edits. Re-uploading the same file imports zero new rows. Equal rows within one file are separate payments: from the second on, the hash gets a counter. Rows in another currency than the account's are reported as errors, and archived accounts take no new entries. The created ImportRun is still recorded with `skipped_duplicate` counts.
- **Conflicting references** — When the same reference has a different date or signed amount, the importer reports a row error and gives the new import no claim on the existing payment. Other valid rows still import. Check the date and sign settings, and choose a unique bank reference or leave the reference column unset. Older edits made before these values were saved may require manual review. If the original import was wrong, review its entries before reverting it and retrying with the corrected schema.
- **Finding duplicates** — “Find duplicates” on the Transactions page compares entries of one account with the same amount on the same day, or optionally up to three days apart. Only groups with equal text and date are ticked in advance. Review groups in pages of 100 using Previous and Next. Changing pages or the date window resets selections. If several entries will remain, choose which one receives the category, notes, tags and settlement links. Removal is permanent.
- **Statement history** — Each CSV import records its run, the file digest and the row number for new, skipped and previously merged entries. If several rows share a bank reference, only the first matching row counts. Different rows of the same file remain separate payments, even when two schemas read different subsets. Corrected interpretations of the same row can still match. Reverting an import ends its ownership while preserving the original run ID for duplicate checks, including on older entries. Overlaps between imports made before this history existed are unknown, so reverting one of those deletes all of its unmerged entries. Groups containing multiple imported entries require manual selection if any lack statement history.
- **Duplicate API** — `GET /finance/transactions/duplicates?account_id&days&offset` returns the total group count and a map of revisions per group. Send the reviewed window and revisions with `POST /finance/transactions/merge` as `{ merges: [{ keep_id, remove_ids, days, revisions }] }`. The server serializes conflicting writes per owner within one server process and rechecks eligibility before writing. Refresh the preview on HTTP 409.
- **Reconciliation**: `POST /finance/accounts/{id}/reconcile/preview` computes the balance through `on_date` from history; `apply` creates a BalanceSnapshot + an auto-generated "Reconciliation" adjustment transaction tagged with `source_snapshot_id`. `GET /finance/accounts/{id}/snapshots` reports `drift_minor` (re-derived at read time against the current history minus the linked adjustment); `POST /finance/snapshots/{id}/recompute` re-balances the adjustment to match the snapshot after late imports. The date and amount of an adjustment cannot be edited, and deleting it deletes its snapshot. The "Reconciliation" category is seeded per user on first apply. The list-transactions route hides `source_snapshot_id`-tagged rows unless `include_reconciliations=true`.
- **Rules engine**: `crates/uncloud-server/src/finance_rules.rs` compiles `FinanceRule`s into a `RuleEngine` (substring, prefix, wildcard, and regex via the `regex` crate — linear-time). Disabled rules are skipped; bad patterns are rejected at write time. `POST /finance/rules/test` returns matches from the last 200 transactions without writing — used by the editor's live-preview "Run test" button. Deleting a category deletes its rules and clears it from transactions and settlements.
- **API surface** (all under `/api/finance/`):
  - `accounts` (CRUD + balance), `categories` (CRUD), `transactions` (CRUD + `category-summary` aggregation),
  - `import-schemas` (CRUD + `/{id}/clone`), `import` (commit), `imports` (list runs + `/{id}/revert`),
  - `accounts/{id}/reconcile/{preview,apply}`, `accounts/{id}/snapshots`, `snapshots/{id}` (delete + `/recompute`),
  - `rules` (CRUD), `rules/apply`, `rules/test`,
  - `settlements` (CRUD + GET `/{id}` detail with entries; list filterable by `status`, `category_id` incl. descendants, `uncategorized`), `settlements/{id}/entries` (create), `settlements/{id}/entries/{entry_id}` (delete) — entry mutations return the full detail response. Optional fields clear via empty string (JSON `null` cannot round-trip the two-level `Option`).
- **Category summary**: one item per category and currency; amounts in different currencies are never added up.
- **Frontend**: `components/finance.rs`, with amounts in `money.rs` (reads `1,234.56` and `1.234,56`, refuses what could mean either) and category sums in `finance_summary.rs`. Every deletion asks first. The sidebar shows seven sub-routes under Finance — **Transactions**, **Accounts**, **Categories**, **Settlements**, **Import** (with nested **Schemas**), and **Rules**. The Transactions view spans full width, supports a date range with presets (this/last month, last 30 days, this/last year, all time), a "Show reconciliations" toggle, optional desktop-only income/expenses split, IntersectionObserver-driven auto-load-more, and a collapsible summary strip above the table (per-account balance cards + Income/Expenses/Net totals for the range + per-category horizontal bars). The Rules editor has a live "Run test" preview and a "Save & apply rules" button that runs the engine over existing transactions and reports the count before closing. Each transaction row exposes a `⋮` menu with Edit / Create rule / Delete; "Create rule" pre-fills the editor with the transaction's description and category. The Settlements view is a full-width two-pane master/detail layout on desktop (1/3 list, 2/3 detail; separate screens on mobile via `/finance/settlements` and `/finance/settlements/:id`): list cards carry status badge, category badge, overdue-highlighted next-payment chip, and a slim fulfillment bar; the detail pane shows totals (original/charges/paid/forgiven/outstanding), notes, the entry timeline, and Add payment / Forgive / Add charge actions. The settlement form supports inline category creation and clearing the next-payment date.

## Mail Client Foundation

Experimental IMAP/SMTP mail client. Details are in [mail.md](mail.md).

- **Model**: `mail_accounts`, `mail_identities`, `mail_folders`, `mail_messages`, and `mail_attachments`.
- **Accounts and identities**: supports multiple external accounts per user and multiple sender identities per account from the start.
- **Folders**: stores IMAP folder paths, hierarchy delimiters, parent paths, selectable state, role mapping, attributes, and per-folder sync state so subfolders can be represented without flattening. Folder refresh upserts by remote path to preserve stable ids and preserves manual role overrides.
- **Provider layer**: `MailService` currently uses `async-imap` for IMAP connection tests, folder refresh, bounded read-only summary sync, and on-demand body fetch. Sync initializes from the newest UID window, then prioritizes newly arrived mail before backfilling older UID windows. `lettre` handles SMTP connection/auth tests. `mail-parser` parses fetched MIME bodies and `ammonia` sanitizes HTML before it reaches the UI.
- **Credentials**: IMAP app passwords can be stored encrypted-at-rest with `secrets.master_key`. IMAP/SMTP connection checks, folder refresh, and manual sync accept either a transient password body or the stored account credential. OAuth refresh tokens and SMTP-specific credential splits are still future work.
- **Message cache and sync**: manual or scheduled sync stores envelope, flags, internal date, RFC822 size, and address metadata in `mail_messages`. Scheduled sync runs only for accounts with stored credentials and automatic sync enabled, using the same bounded latest-first strategy, a configurable per-account interval, and a per-account in-memory lock. The reader can fetch a body on demand and display sanitized HTML with remote image URLs stripped, plus a plain-text fallback.
- **API surface**: `/api/mail/accounts`, `/api/mail/accounts/{id}/credential`, `/api/mail/accounts/{id}/test-imap`, `/api/mail/accounts/{id}/test-smtp`, `/api/mail/accounts/{id}/sync`, `/api/mail/accounts/{account_id}/folders`, `/api/mail/accounts/{account_id}/folders/refresh`, `/api/mail/accounts/{account_id}/folders/{folder_id}`, `/api/mail/accounts/{account_id}/folders/{folder_id}/sync`, `/api/mail/accounts/{account_id}/folders/{folder_id}/messages`, `/api/mail/messages/{message_id}`, and `/api/mail/identities`.
- **Frontend**: `/mail` has account and identity settings, folders, a message list with bulk actions, a sanitized reader (remote images only on request) and rich-text compose. Replies honour Reply-To, forwards take the attachments along, signatures are inserted, and drafts are saved automatically, also when the compose window or the page is left.
