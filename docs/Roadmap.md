# Roadmap

Outstanding work and planned features.

The original roadmap items — App Platform, S3-Compatible API, and unified Backup — have all shipped; see [Features.md](Features.md). Remaining gaps:

## More storage backends

- `LocalStorage` (filesystem), `S3Storage` (any S3-compatible service), and `SftpStorage` (any SSH-accessible host) ship today. Admins configure multiple storages in `config.yaml` and route different folders/files to different backends.
- WebDAV and SMB are not planned: WebDAV is glitchy in practice and SMB is better mounted at the OS level than implemented as a backend.
- A `MirrorBackend` wrapping a primary plus N read-only secondaries (for off-site backup) is a possible future addition, but currently each file lives on exactly one backend.

## Offline storage migration

- Per-folder storage pinning routes new uploads, but existing files stay on whatever backend they were uploaded to. There is no way today to move a folder's history to a different backend.
- Planned as an offline `uncloud-server migrate --from <id> --to <id>` subcommand: server stopped, per-file copy + atomic pointer flip, idempotent and resumable. Design: [storage-migration.md](storage-migration.md).

## At-rest encryption

- Storage is currently plaintext on disk.
- Options: per-user master key with envelope encryption, or server-wide key with per-file IVs; transparent encrypt/decrypt at the `StorageBackend` layer.

## Passkeys / WebAuthn

- TOTP is implemented; WebAuthn would be a stronger second factor (or first factor, replacing passwords) and avoid TOTP secret-leak / phishing concerns.

## App Platform polish

- `App.enabled_for: Vec<ObjectId>` is in the model but there's no admin UI to gate apps per-user (currently apps are visible to everyone).
- No dev story yet for how a sidecar app authenticates user actions (presumably it'd use `/api/v1/auth/tokens` minted per-user, but the round-trip is undocumented).

## Known problems

Found in the review of files, shares, gallery and music (PR #72) and left for a separate change:

- **Unsaved text in the file editor is lost on some exits.** Closing the editor asks first, but browser Back, Android Back, "Log in" after an expired session, and closing the tab do not. Keep the draft (file id, text, checksum it is based on) outside the component and offer it when the file is opened again.
- **A save can be lost during a rename or move of the same file.** `update_file`, the folder deletion in `folders.rs` and the S3 deletes move stored content without `lock_content`, which saving holds. If one lands between the steps of a save, the new content ends up at the old path. They need to take the lock and read the row again.
- **Read-only access blocks the grantee's own settings.** `PUT /api/folders/{id}` refuses a read-only grantee before it gets to the mount name, mount place and Gallery/Music inclusion, which are stored with the share and concern nobody else.

## Finance Tracker

- Personal expense tracker (with a pending-settlements module for informal debts owed to or from people) scoped at "monthly CSV import + categorize + per-currency balances", deliberately simpler than Lunch Money / YNAB. No budgets, no FX conversion, no double-entry, no bank API integrations.
- Designed around making CSV re-imports safe: stable `source_ref` hash per row, imported fields separated from user-applied fields with provenance, transaction-with-legs schema from day one to leave splits as a future addition without a migration.
- Design: [finance-tracker-design.md](finance-tracker-design.md).
- Foundation (manual entry: accounts/categories/transactions) shipped. CSV import (Sparkasse CAMT V8 profile) shipped, with the `ImportProfile` trait set up so additional bank formats can be plugged in.
- Remaining: transaction splits in the UI, currencies without two decimals.
