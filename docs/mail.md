# Mail Client Foundation

Experimental design for adding a first-party email client to Uncloud. The goal
is a mail client that connects to external providers over IMAP/SMTP, not a mail
server.

Status: experimental branch `experimental-mail-foundation`. The foundation has
been manually verified against real IMAP/SMTP accounts: account creation,
credential storage, folder discovery, latest-first sync, message reading,
mutations, local drafts, rich compose, SMTP send, sent-copy handling, incoming
attachments, saving attachments to Files, and outgoing draft attachments all
work well enough for prototype validation.

## Scope

The foundation supports:

- Multiple mail accounts per Uncloud user. The active account is driven by the
  route (`/mail/:account_id`); switching accounts in the sidebar updates the
  view reactively (the `MailPage` account-load effect keys off the route param,
  not a one-shot mount).
- Manual account ordering via a `sort_order` integer on each account (lower
  sorts first; ties fall back to email address, so legacy accounts at 0 keep
  alphabetical order). Editable under Account settings → List order. New
  accounts append to the end.
- Multiple send identities per account.
- IMAP folders and subfolders, stored by remote path plus hierarchy delimiter.
- Message and attachment metadata models for a cached mailbox.
- A provider boundary backed initially by `async-imap`.
- SMTP/MIME/sanitization dependencies: `lettre`, `mail-parser`, and `ammonia`.

The first implementation supports encrypted-at-rest IMAP/app-password storage
behind a deployment master key. Provider access uses the stored account
credential when the request body omits `password`; a few manual test endpoints
still accept a transient password for debugging.

## Backend Layout

- Shared API types: `crates/uncloud-common/src/api/mail.rs`
- Mongo models: `crates/uncloud-server/src/models/mail.rs`
- HTTP routes: `crates/uncloud-server/src/routes/mail.rs`
- Provider/service layer: `crates/uncloud-server/src/services/mail.rs`

Collections:

- `mail_accounts`
- `mail_identities`
- `mail_folders`
- `mail_messages`
- `mail_attachments`
- `mail_drafts`
- `mail_draft_attachments`

## API Surface

Authenticated routes are mounted under both `/api` and `/api/v1`:

- `GET /mail/accounts`
- `POST /mail/accounts`
- `PUT /mail/accounts/{id}`
- `DELETE /mail/accounts/{id}`
- `GET /mail/accounts/{id}/credential`
- `PUT /mail/accounts/{id}/credential`
- `DELETE /mail/accounts/{id}/credential`
- `POST /mail/accounts/{id}/test-imap`
- `POST /mail/accounts/{id}/test-smtp`
- `POST /mail/accounts/{id}/diagnostics`
- `POST /mail/accounts/{id}/send` (omit `attachment_ids` to send all draft
  attachments, pass `[]` to send none, or list the IDs to send)
- `POST /mail/accounts/{id}/sync`
- `GET /mail/accounts/{id}/drafts`
- `POST /mail/accounts/{id}/drafts`
- `PUT /mail/drafts/{id}`
- `DELETE /mail/drafts/{id}`
- `POST /mail/drafts/{id}/attachments`
- `POST /mail/drafts/{id}/source-attachments` (copies the attachments of the
  message the draft forwards)
- `DELETE /mail/drafts/{draft_id}/attachments/{attachment_id}`
- `GET /mail/accounts/{account_id}/folders`
- `POST /mail/accounts/{account_id}/folders/refresh`
- `PUT /mail/accounts/{account_id}/folders/{folder_id}`
- `POST /mail/accounts/{account_id}/folders/{folder_id}/sync`
- `GET /mail/accounts/{account_id}/folders/{folder_id}/messages`
- `GET /mail/messages/{message_id}`
- `POST /mail/messages/{message_id}/mutate`
- `GET /mail/attachments/{attachment_id}/open`
- `GET /mail/attachments/{attachment_id}/download`
- `POST /mail/attachments/{attachment_id}/save`
- `GET /mail/identities`
- `POST /mail/identities`
- `PUT /mail/identities/{id}`
- `DELETE /mail/identities/{id}`

`test-imap` and `folders/refresh` support implicit TLS, STARTTLS, and explicit
plaintext IMAP. Plaintext is intended only for trusted local/testing setups.
`test-smtp` supports implicit TLS, STARTTLS, and explicit plaintext SMTP using
the account's SMTP settings.

## What Works

- Creating, listing, updating, and deleting mail account metadata.
- Creating, listing, updating, and deleting sender identities. Compose can send
  through a selected identity, drafts remember the selected identity, and
  Account settings can manage account-scoped identities.
- Multiple accounts per user and multiple identities per account. The backend
  creates a default identity for new accounts, makes the first manually created
  identity default for old accounts, and promotes another identity when the
  default is deleted.
- Encrypted-at-rest IMAP password storage using `secrets.master_key`.
- Credential status is exposed only as `credential_configured: true/false`.
- IMAP implicit TLS, STARTTLS, or plaintext login with a transient password.
- IMAP implicit TLS, STARTTLS, or plaintext login with a stored account
  credential.
- IMAP capability retrieval through `POST /mail/accounts/{id}/test-imap`.
- IMAP folder discovery through `POST /mail/accounts/{account_id}/folders/refresh`.
- SMTP connection/authentication testing through
  `POST /mail/accounts/{id}/test-smtp`.
- Account/provider diagnostics through
  `POST /mail/accounts/{id}/diagnostics`, including live IMAP/SMTP check
  results when credentials are available, IMAP capabilities, cached folder role
  mapping, sent-copy readiness, and recent folder/provider errors.
- Folder/subfolder persistence using remote path, hierarchy delimiter, parent
  path, attributes, selectable state, role mapping, and account-sync inclusion.
- Folder refresh upserts by `(owner_id, account_id, path)`, preserving stable
  folder ids across refreshes.
- Folder names are decoded from IMAP modified UTF-7 (RFC 3501 §5.1.3) for
  display, so non-Latin mailboxes show as e.g. `Спам` rather than
  `&BCEEPwQwBDw-`. The stored `path` stays in the raw wire form (it is the IMAP
  identifier for `SELECT`/`EXAMINE`); the response carries a decoded
  `display_path` alongside it for UI labels. Existing folders pick up decoded
  names on the next folder refresh.
- Folder role inference marks common Inbox, Sent, Drafts, Archive, Trash, Spam,
  and All Mail folders from IMAP attributes and common folder names. Manual role
  overrides are preserved across folder refreshes.
- Manual read-only message summary sync for one folder or all cached selectable
  folders included in account sync. Each sync fetches a bounded UID window of
  envelope, flags, internal date, and RFC822 size metadata.
- Background read-only account sync for accounts with stored credentials and
  automatic sync enabled. The scheduler is controlled by
  `mail_sync.enabled`, `mail_sync.interval_secs`,
  `mail_sync.startup_delay_secs`, and `mail_sync.limit_per_folder`.
  Individual accounts can override the default interval from Account settings.
- Message summary sync refreshes cached rows in fetched UID windows, so
  read/unread, starred, size, envelope, and attachment-presence metadata changed
  by another client are reflected locally. Cached messages missing from a
  fetched UID window are removed from the local message list.
- Per-folder sync state: UIDVALIDITY, UIDNEXT, exists/unseen counts, highest
  scanned UID, sync timestamps, and last error.
- UIDVALIDITY changes invalidate cached message summaries for that folder before
  resync.
- Basic message summary listing by folder from the MongoDB cache.
- On-demand message detail/body fetch for the reader pane. This currently uses
  the stored credential, fetches `BODY.PEEK[]`, parses MIME with `mail-parser`,
  and returns plain text plus server-sanitized HTML.
- On-demand attachment extraction for fetched message bodies. Attachment blobs
  are cached in the hidden mail storage namespace, metadata is stored in
  `mail_attachments`, message detail returns attachment metadata, and a download
  route streams cached attachment blobs. An inline open route is also available
  for attachment types the browser can render.
- Inline CID images in sanitized HTML are rewritten to local authenticated
  attachment open URLs when the matching cached attachment has a `Content-ID`.
- Remote image URLs in sanitized HTML are retained as inert metadata and blocked
  by default in the reader. The UI can load them explicitly for the current
  message.
- Cached attachments can be saved into user-visible Files storage through the
  mail UI or `POST /mail/attachments/{attachment_id}/save`, with a destination
  folder choice and normal Files quota/audit/event handling.
- Manual message mutations for the first write-path spike: mark read/unread,
  star/unstar, move to a selected folder, archive, and move to trash.
- SMTP send through a selected identity or account fallback. The compose path
  sends plain text, or `multipart/alternative` with sanitized HTML plus a
  plain-text alternative when rich body HTML is present. It uses the stored
  account credential and can attach `In-Reply-To` / `References` headers for
  replies. When draft attachments are present, SMTP output is wrapped in
  `multipart/mixed` and includes the attachment parts.
- Local draft storage in MongoDB through `mail_drafts`, with list/create/update
  and delete endpoints. Drafts are local-only for now and are removed after a
  successful send when the send request references the draft id.
- Local draft attachments are stored in `mail_draft_attachments`, with blobs in
  the hidden mail storage namespace. The compose UI can upload and remove them,
  and discard/send cleanup removes the local draft attachment blobs.
- Sent-copy handling for basic sends: after SMTP accepts the message, Uncloud
  checks the configured Sent folder by `Message-ID`; if the provider did not
  save it, Uncloud appends the exact RFC822 payload to Sent.
- First experimental web UI iteration at `/mail`: account/folder navigation,
  account setup/settings, sender identity management, folder settings, provider
  diagnostics, manual account/folder sync, cached message list, reader pane,
  and message mutation/compose controls.
- Compose v2 UI basics: reply, reply-all, forward, local draft autosave, manual
  save/discard, and a local drafts list per account.
- Rich compose prototype: a locally bundled Tiptap editor is embedded in the
  reader pane, not a modal, and draft/send payloads carry both `body_text` and
  optional sanitized `body_html`.
- Mail notices and errors use a consistent bottom-right toast overlay. Errors
  stay visible until dismissed; non-error notices auto-dismiss after a short
  timeout and always remain manually dismissible.
- Replies go to the message's Reply-To, and replies to own sent mail go to its
  recipients. The identity's signature is inserted above the quote. A forward
  takes the attachments along.
- A compose window saves its draft one request at a time and also after it was
  closed or the page was left (`components/mail_compose.rs`). The logic without
  UI is in `mail_text.rs`.
- Mongo indexes for account, identity, folder, message, and attachment metadata.
- Server-wide `features.mail` toggle plus per-user opt-out through
  `PUT /api/v1/auth/me/features` and `disabled_features`.

## Known Limits

- Stored credentials currently cover IMAP app passwords only. OAuth refresh
  tokens and SMTP credential handling still need a credential type model.
- SMTP is wired for connection/authentication testing and plain-text,
  HTML-plus-plain-text, and attachment-bearing send.
- Message sync stores summaries first. Message bodies are fetched on demand and
  cached after the first successful reader open.
- Raw RFC822 bodies plus parsed text/html sidecars are stored through the
  Uncloud storage backend under a reserved `{username}/.uncloud/mail/v1/...`
  namespace. They are not inserted into the user-visible `files` / `folders`
  catalog, and storage rescan skips `.uncloud`.
- Body rendering prefers cached sanitized HTML when available and falls back to
  plain text. Remote images are loaded directly only after an explicit reader
  action; a proxy/cache policy is not implemented yet.
- Move/archive/trash currently require provider support for `UID MOVE`. There is
  deliberately no copy-plus-expunge fallback yet, because expunge semantics can
  be risky across clients.
- After a successful move/archive/trash, the source cached message is removed.
  The destination copy is discovered by the next sync because IMAP move changes
  the destination UID and the foundation does not yet consume UIDPLUS response
  codes.
- Search, threading, permanent delete, list previews, and provider-side Drafts
  upload are not fully implemented. Compose currently supports rich body
  editing, plain-text/HTML alternative send, reply/reply-all/forward prefilling,
  local drafts, reply-chain headers, and outgoing attachments, but still needs
  UI polish, IMAP Drafts upload, and provider-specific
  sent-copy policy.
- Sent-copy detection is intentionally conservative. If checking the Sent folder
  fails, Uncloud reports the failure and does not append, to avoid creating a
  duplicate when the provider may have saved the message already.
- Account-level manual sync refreshes folders first, then syncs selectable
  folders one-by-one. The background scheduler uses the same path and skips an
  account when another manual or scheduled sync is already running for it.
- Without CONDSTORE/QRESYNC, complete old-folder reconciliation still requires
  bounded rescans. The current implementation refreshes fetched windows and the
  latest cached window, but does not yet rotate through every previously cached
  older UID window automatically.

## End-to-End Test Path

1. Start `uncloud-server` with MongoDB available.
2. Log in and save the session cookie.
3. `POST /api/mail/accounts` with IMAP/SMTP settings.
4. Optionally `PUT /api/mail/accounts/{id}/credential` with an app password.
5. `POST /api/mail/accounts/{id}/test-imap` with either a transient app
   password or `{}` to use the stored credential.
6. `POST /api/mail/accounts/{id}/test-smtp` the same way.
7. Optionally `POST /api/mail/accounts/{id}/send` with a small plain-text test
   message.
8. `POST /api/mail/accounts/{id}/folders/refresh` the same way.
9. `GET /api/mail/accounts/{id}/folders` and verify folders/subfolders are
   persisted with expected paths and delimiters.
10. `POST /api/mail/accounts/{id}/sync` with `{}` to use the stored credential,
   or include `password` and optional `limit_per_folder` for manual testing.
11. `GET /api/mail/accounts/{account_id}/folders/{folder_id}/messages` to
    inspect cached message summaries for a synced folder.
12. Open a message with an attachment and verify
    `GET /api/mail/messages/{message_id}` includes `attachments`, then download
    one with `GET /api/mail/attachments/{attachment_id}/download` or open it
    with `GET /api/mail/attachments/{attachment_id}/open`.
13. Save an attachment into Files with
    `POST /api/mail/attachments/{attachment_id}/save` and an optional
    `parent_id`, then verify it appears in the selected folder.
14. Create or open a local draft, attach a small file in the compose pane, send
    it, and verify the recipient receives the attachment.
15. Create a second sender identity for the account, select it in compose, send
    a test message, and verify the From/Reply-To headers.
16. Open `/mail` in the web UI and verify account/folder selection, sync
    controls, message list, and sanitized HTML/plain-text reader body.

This is enough to validate the current protocol foundation and first UI
prototype before provider-specific hardening.

## Next Work

### 1. Credential Storage

Initial encrypted server-side secret storage is in place:

- `secrets.master_key` is a base64-encoded 32-byte deployment secret.
- IMAP passwords are encrypted with AES-256-GCM before writing to MongoDB.
- Account responses return only `credential_configured: true/false`.
- Routes exist to inspect status, set/replace, and clear account credentials.
- `test-imap` and `folders/refresh` use a transient password when provided, or
  the stored credential when `password` is omitted.

Remaining credential work:

- Add credential types for OAuth refresh tokens and any SMTP-specific password
  split if providers need separate IMAP/SMTP secrets.
- Decide the rotation story for `secrets.master_key`.
- Consider a small admin/health check that reports whether mail credential
  storage is configured without exposing the key.

### 2. Provider Capability

- IMAP STARTTLS and explicit plaintext support are wired.
- SMTP connection/authentication testing with `lettre` is wired.
- IMAP/SMTP provider error mapping distinguishes user/provider rejections from
  operational provider failures: bad credentials and unsupported provider
  commands are client-facing errors, network/provider failures are 502, and
  provider timeouts are 504.
- Account/provider diagnostics surface live check results, detected IMAP
  capabilities, folder role inference, sent-copy readiness, and recent provider
  errors from Account settings.
- Continue adding provider-specific behavior only where the generic IMAP/SMTP
  path proves ambiguous against real providers.

### 3. Read-Only Message Sync

- Folder refresh upserts folders and keeps stable ids.
- Per-folder sync state is persisted: UIDVALIDITY, UIDNEXT, lowest/highest
  scanned UID, sync timestamps, and last error.
- On UIDVALIDITY change, cached message summaries for that folder are
  invalidated before resync.
- Manual sync fetches message envelopes, flags, internal dates, and sizes in a
  bounded UID window. The default limit is 250 messages per folder per call,
  capped at 1000.
- Sync is latest-first. A folder without the new low/high cursor fetches the
  newest UID window first, then future calls prioritize newly arrived mail and
  backfill older UID windows toward UID 1. While backfilling, sync also refreshes
  the newest cached UID window so visible flag changes and vanished messages do
  not wait for the full backfill to finish.
- Manual sync responses report new, refreshed, and removed message counts.
- A lightweight background scheduler runs the same account sync strategy
  periodically for accounts with stored credentials and automatic sync enabled.
  Each account can use the server default interval or a per-account override.
  The scheduler uses an in-memory per-account lock, so scheduled and manual
  sync do not overlap.
- Next: replace the lightweight loop with a queue if we need cross-process
  coordination or finer per-folder scheduling.
- Fetch raw RFC822 bodies only when needed, or in bounded batches.
- Store raw messages and parsed body sidecars in Uncloud storage, not MongoDB.
  `mail_messages.mail_storage_id` records the actual backend used so default
  storage changes do not break cached bodies.
- Storage migration, restore, cleanup, and storage-removal validation are
  mail-aware for cached body blobs.
- Keep MongoDB as searchable/listable metadata cache.

### 4. Message Read APIs

- Folder message listing uses cursor-based pagination over cached summaries.
- Basic message detail route exists and reads cached parsed bodies first, then
  fetches/parses/caches MIME bodies from IMAP on cache miss.
- Attachment metadata and download routes exist for cached message bodies.
- The UI progressively appends cached pages. When it reaches the cached edge
  for a folder whose UID window is not complete, it can trigger one bounded
  folder sync/backfill and then append any newly cached older messages.
- Manual account/folder sync is quiet on success in the UI. While sync is
  running, the Mail view shows a compact bottom overlay progress indicator;
  failed folder syncs and account syncs with per-folder errors still surface in
  the error alert.
- Add a stronger policy for which attachment content can be previewed in the
  reader.
- Decide whether remote images should stay explicit direct loads or move behind
  an Uncloud proxy/cache policy.

### 5. Mutations

- Mark read/unread, star/unstar, archive, move, and move-to-trash are wired as
  manual actions.
- Sync reflects remote flag/folder changes discovered outside Uncloud locally
  as refreshed or removed cached rows when the relevant UID ranges are fetched.
- Flag mutations use provider-confirmed `UID STORE` results before updating the
  local cache.
- Move/archive/trash require provider support for `UID MOVE`; providers that do
  not advertise `MOVE` return a clear unsupported-provider error. There is
  deliberately no copy-plus-expunge fallback yet, because expunge semantics can
  be risky across clients.
- Repeated move/archive/trash requests targeting the current folder are treated
  as successful no-ops.
- Add permanent delete semantics for Trash after the folder role model has been
  tested against real providers.
- Make mutations idempotent where possible and record failures clearly.
- Defer complex threading until list/detail sync is solid.

### 6. Sending

- Basic compose/send route using an identity and SMTP settings is wired.
- Multiple sender identities are represented in `mail_identities`; send and
  draft payloads can reference one identity per message.
- Sent-copy handling checks for provider-saved messages and appends to Sent when
  needed.
- Reply/reply-all/forward prefilling is wired in the UI, and outgoing SMTP
  messages can include `In-Reply-To` and `References` headers.
- Local draft storage, autosave, manual save/discard, and draft removal after
  successful send are wired.
- Rich compose sends `multipart/alternative` when HTML is present, with
  server-side sanitization before draft persistence and SMTP send.
- Outgoing draft attachments are stored locally, rendered in compose, removed on
  discard/send cleanup, and sent as `multipart/mixed`.
- Identity signatures are inserted when composing starts, and swapped when the
  identity changes while nothing has been written yet.
- Decide whether to upload drafts to the provider Drafts folder or keep local
  drafts as the first-version behavior.
- Add a user/provider setting for sent-copy policy once we know how common
  providers behave.
- Polish rich compose behavior: active toolbar states, keyboard shortcuts,
  paste cleanup, and mobile editing ergonomics.

### 7. UI

The first mailbox UI shell exists and now includes experimental write actions:

- Account setup, settings, deletion, and connection testing.
- Sender identity selection in compose and account-scoped identity management in
  Account settings.
- Folder list, sync status, role labels, and per-folder settings.
- Read-only message list.
- Message reader with sanitized HTML and plain-text fallback.
- Reader-pane compose surface with Tiptap rich editing, reply/reply-all/forward
  prefilling, local draft autosave, and outgoing attachment upload/removal.
- Consistent bottom-right toast notifications for Mail errors and notices, with
  sticky errors and auto-dismissing non-error notices.
- After the first prototype lands, extract the Files copy/move destination
  picker into a shared component and reuse it for attachment saves so mail gets
  folder creation without duplicating picker logic.

Next UI work should focus on mailbox ergonomics, responsive navigation,
reader layout, and clearer sync/backfill state. Compose and mutations are
present as experimental workflows, but still need provider-specific hardening
and richer failure reporting.

## Open Questions

- Should mail credentials use a server-wide master key, per-user key material,
  or both?
- Should OAuth be a first-class credential type in v1, or should v1 focus on app
  passwords/standard IMAP first?
- Should users be able to choose a dedicated per-account mail cache storage in
  the UI, or is using the deployment default enough for the first version?
- Should message full-text search use Meilisearch immediately, or wait until the
  cache/mutation model stabilizes?
- How much provider-specific behavior do we want for Gmail/Outlook/Fastmail
  versus a generic IMAP implementation?
