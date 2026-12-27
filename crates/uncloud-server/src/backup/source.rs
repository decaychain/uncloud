//! Bridge from Uncloud's async storage backends to rustic's sync `ReadSource`.
//!
//! `UncloudSource` implements `rustic_core::ReadSource`, presenting a virtual
//! tree of:
//!
//! - **Static entries** — DB jsonl dumps and the snapshot manifest, already
//!   on local disk in a staging directory. Read via `std::fs::File`.
//! - **File entries** — one per `File` document, opened by streaming bytes
//!   from the file's `StorageBackend` through an async-to-sync adapter.
//!
//! No full-dataset local staging: each blob streams straight from its
//! backend (Local / S3 / SFTP) into rustic's chunker. Peak local-disk usage
//! is the DB dump plus whatever rustic itself buffers in `staging_dir`.
//!
//! The async-to-sync adapter (`AsyncReadBridge`) calls `Handle::block_on` per
//! `Read::read` invocation. Safe because the entire `repo.archive`
//! call runs inside `tokio::task::spawn_blocking` — the worker threads
//! rustic spawns are plain OS threads outside the runtime, where
//! `Handle::block_on` is permitted.

use std::io::Read;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use rustic_core::repofile::{Metadata, Node, NodeType};
use rustic_core::{
    ErrorKind, ReadSource, ReadSourceEntry, ReadSourceOpen, RusticError, RusticResult,
};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::runtime::Handle;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::storage::retry::RetryConfig;
use crate::storage::StorageBackend;

/// Static entry — DB jsonl, manifest, anything already on local disk.
#[derive(Clone, Debug)]
pub struct StaticEntry {
    /// On-disk path the bytes live at right now.
    pub local_path: PathBuf,
    /// Path the snapshot should record. Should be absolute (starts with `/`).
    pub snapshot_path: PathBuf,
    pub size: u64,
    /// See [`SourceEntry::modified`].
    pub modified: DateTime<Utc>,
}

/// Blob entry — content streamed from a `StorageBackend` at run time.
#[derive(Clone)]
pub struct FileEntry {
    pub backend: Arc<dyn StorageBackend>,
    pub storage_path: String,
    pub snapshot_path: PathBuf,
    pub size: u64,
    /// See [`SourceEntry::modified`].
    pub modified: DateTime<Utc>,
}

#[derive(Default)]
struct SourceProgressInner {
    total_blobs: AtomicUsize,
    completed_blobs: AtomicUsize,
    failed_blobs: AtomicUsize,
}

/// Snapshot of backup-source progress for periodic CLI reporting.
#[derive(Debug, Clone, Copy)]
pub struct SourceProgressSnapshot {
    pub total_blobs: usize,
    pub completed_blobs: usize,
    pub failed_blobs: usize,
}

/// Shared progress counters updated by rustic worker threads as blob
/// readers reach EOF or terminal failure.
#[derive(Clone, Default)]
pub struct SourceProgress {
    inner: Arc<SourceProgressInner>,
}

impl SourceProgress {
    fn new(total_blobs: usize) -> Self {
        Self {
            inner: Arc::new(SourceProgressInner {
                total_blobs: AtomicUsize::new(total_blobs),
                completed_blobs: AtomicUsize::new(0),
                failed_blobs: AtomicUsize::new(0),
            }),
        }
    }

    pub fn snapshot(&self) -> SourceProgressSnapshot {
        SourceProgressSnapshot {
            total_blobs: self.inner.total_blobs.load(Ordering::Relaxed),
            completed_blobs: self.inner.completed_blobs.load(Ordering::Relaxed),
            failed_blobs: self.inner.failed_blobs.load(Ordering::Relaxed),
        }
    }

    fn record_completed_blob(&self) {
        self.inner.completed_blobs.fetch_add(1, Ordering::Relaxed);
    }

    fn record_failed_blob(&self) {
        self.inner.failed_blobs.fetch_add(1, Ordering::Relaxed);
    }
}

impl std::fmt::Debug for FileEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileEntry")
            .field("storage_path", &self.storage_path)
            .field("snapshot_path", &self.snapshot_path)
            .field("size", &self.size)
            .finish()
    }
}

/// All entries to back up, plus the runtime handle the async-to-sync bridge
/// uses to drive backend reads from rustic's worker threads.
///
/// `failures` counts entries whose `open()` errored out — typically a
/// FileVersion whose archive blob is no longer on the storage backend
/// (left over from a partial migration, a deleted-source workflow, or a
/// decommissioned backend). Read after the rustic backup returns to
/// surface the snapshot as partial.
#[derive(Clone)]
pub struct UncloudSource {
    handle: Handle,
    entries: Arc<Vec<SourceEntry>>,
    total_bytes: u64,
    failures: Arc<AtomicUsize>,
    progress: SourceProgress,
    retry: RetryConfig,
    /// Caps simultaneous backend `read()` calls so SFTP servers with tight
    /// per-session handle limits (Hetzner Storage Box etc.) don't reject
    /// opens once rayon's archiver reaches full parallelism. Each
    /// `UncloudOpen::open()` for a backend entry acquires one permit and
    /// holds it until the resulting `Read` is dropped.
    concurrency: Arc<Semaphore>,
}

#[derive(Clone, Debug)]
enum SourceEntry {
    Static(StaticEntry),
    File(FileEntry),
}

impl SourceEntry {
    fn snapshot_path(&self) -> &std::path::Path {
        match self {
            SourceEntry::Static(s) => &s.snapshot_path,
            SourceEntry::File(f) => &f.snapshot_path,
        }
    }
    fn size(&self) -> u64 {
        match self {
            SourceEntry::Static(s) => s.size,
            SourceEntry::File(f) => f.size,
        }
    }
    /// Must change whenever the content does. Rustic takes an entry whose size
    /// and mtime both match the previous snapshot from there without reading
    /// it, so a missing or stale value would silently keep the old content
    /// after a change that leaves the size the same.
    fn modified(&self) -> DateTime<Utc> {
        match self {
            SourceEntry::Static(s) => s.modified,
            SourceEntry::File(f) => f.modified,
        }
    }
}

impl UncloudSource {
    /// Build a new source. Entries are sorted by snapshot path so the tree
    /// iterator inside rustic's archiver can synthesise intermediate
    /// directories deterministically.
    pub fn new(
        handle: Handle,
        statics: Vec<StaticEntry>,
        files: Vec<FileEntry>,
        max_concurrent_reads: usize,
        retry: RetryConfig,
    ) -> Self {
        let mut entries: Vec<SourceEntry> = Vec::with_capacity(statics.len() + files.len());
        let total_blobs = files.len();
        entries.extend(statics.into_iter().map(SourceEntry::Static));
        entries.extend(files.into_iter().map(SourceEntry::File));
        // Depth-first lexicographic order on paths.
        entries.sort_by(|a, b| a.snapshot_path().cmp(b.snapshot_path()));
        let total_bytes: u64 = entries.iter().map(SourceEntry::size).sum();
        Self {
            handle,
            entries: Arc::new(entries),
            total_bytes,
            failures: Arc::new(AtomicUsize::new(0)),
            progress: SourceProgress::new(total_blobs),
            retry,
            concurrency: Arc::new(Semaphore::new(max_concurrent_reads.max(1))),
        }
    }

    /// Cheap clone of the failure counter — caller reads it after the
    /// rustic backup returns to detect partial snapshots.
    pub fn failures(&self) -> Arc<AtomicUsize> {
        self.failures.clone()
    }

    pub fn progress(&self) -> SourceProgress {
        self.progress.clone()
    }
}

impl ReadSource for UncloudSource {
    type Open = UncloudOpen;
    type Iter = UncloudIter;

    fn size(&self) -> RusticResult<Option<u64>> {
        Ok(Some(self.total_bytes))
    }

    fn entries(&self) -> Self::Iter {
        UncloudIter {
            handle: self.handle.clone(),
            inner: self.entries.clone(),
            failures: self.failures.clone(),
            progress: self.progress.clone(),
            retry: self.retry.clone(),
            concurrency: self.concurrency.clone(),
            idx: 0,
        }
    }
}

pub struct UncloudIter {
    handle: Handle,
    inner: Arc<Vec<SourceEntry>>,
    failures: Arc<AtomicUsize>,
    progress: SourceProgress,
    retry: RetryConfig,
    concurrency: Arc<Semaphore>,
    idx: usize,
}

impl Iterator for UncloudIter {
    type Item = RusticResult<ReadSourceEntry<UncloudOpen>>;

    fn next(&mut self) -> Option<Self::Item> {
        let entry = self.inner.get(self.idx)?;
        self.idx += 1;
        Some(make_entry(
            &self.handle,
            &self.failures,
            &self.progress,
            &self.retry,
            &self.concurrency,
            entry.clone(),
        ))
    }
}

fn make_entry(
    handle: &Handle,
    failures: &Arc<AtomicUsize>,
    progress: &SourceProgress,
    retry: &RetryConfig,
    concurrency: &Arc<Semaphore>,
    entry: SourceEntry,
) -> RusticResult<ReadSourceEntry<UncloudOpen>> {
    let path = match &entry {
        SourceEntry::Static(s) => s.snapshot_path.clone(),
        SourceEntry::File(f) => f.snapshot_path.clone(),
    };
    let name = path.file_name().ok_or_else(|| {
        RusticError::new(
            ErrorKind::Internal,
            "backup source entry has no filename component: `{path}`",
        )
        .attach_context("path", path.display().to_string())
    })?;
    let meta = Metadata {
        size: entry.size(),
        mtime: Some(
            jiff::Timestamp::from_microsecond(entry.modified().timestamp_micros())
                .unwrap_or_else(|_| jiff::Timestamp::now()),
        ),
        ..Metadata::default()
    };
    let node = Node::new_node(name, NodeType::File, meta);
    let open = match entry {
        SourceEntry::Static(s) => UncloudOpen {
            handle: handle.clone(),
            failures: failures.clone(),
            progress: progress.clone(),
            retry: retry.clone(),
            concurrency: concurrency.clone(),
            kind: OpenKind::Local(s.local_path),
        },
        SourceEntry::File(f) => UncloudOpen {
            handle: handle.clone(),
            failures: failures.clone(),
            progress: progress.clone(),
            retry: retry.clone(),
            concurrency: concurrency.clone(),
            kind: OpenKind::Backend {
                backend: f.backend,
                storage_path: f.storage_path,
            },
        },
    };
    Ok(ReadSourceEntry {
        path,
        node,
        open: Some(open),
    })
}

pub struct UncloudOpen {
    handle: Handle,
    failures: Arc<AtomicUsize>,
    progress: SourceProgress,
    retry: RetryConfig,
    concurrency: Arc<Semaphore>,
    kind: OpenKind,
}

enum OpenKind {
    Local(PathBuf),
    Backend {
        backend: Arc<dyn StorageBackend>,
        storage_path: String,
    },
}

impl ReadSourceOpen for UncloudOpen {
    type Reader = Box<dyn Read + Send + 'static>;

    fn open(self) -> RusticResult<Self::Reader> {
        match self.kind {
            OpenKind::Local(p) => {
                let f = std::fs::File::open(&p).map_err(|e| {
                    self.failures.fetch_add(1, Ordering::Relaxed);
                    tracing::error!(
                        "backup staging file `{}` failed to open and will be missing from the snapshot: {e}",
                        p.display(),
                    );
                    RusticError::with_source(
                        ErrorKind::Backend,
                        "Failed to open backup staging file `{path}`",
                        e,
                    )
                    .attach_context("path", p.display().to_string())
                })?;
                Ok(Box::new(f))
            }
            OpenKind::Backend {
                backend,
                storage_path,
            } => {
                // Acquire a permit before the backend.read() so concurrent
                // open file handles against the source backend are capped.
                // Held for the lifetime of the resulting reader.
                let concurrency = self.concurrency.clone();
                let backend_for_open = backend.clone();
                let backend_for_reader = backend;
                let storage_path_for_open = storage_path.clone();
                let storage_path_for_err = storage_path.clone();
                let storage_path_for_reader = storage_path;
                let (permit, async_reader) = self
                    .handle
                    .block_on(async move {
                        let permit = concurrency
                            .acquire_owned()
                            .await
                            .map_err(|e| std::io::Error::other(format!("semaphore closed: {e}")))?;
                        let reader = backend_for_open
                            .read(&storage_path_for_open)
                            .await
                            .map_err(|e| std::io::Error::other(format!("{e}")))?;
                        Ok::<_, std::io::Error>((permit, reader))
                    })
                    .map_err(|e| {
                        self.failures.fetch_add(1, Ordering::Relaxed);
                        self.progress.record_failed_blob();
                        tracing::error!(
                            "backup blob `{storage_path_for_err}` failed to open after storage retry policy; \
                             it will be missing from this snapshot: {e}",
                        );
                        RusticError::with_source(
                            ErrorKind::Backend,
                            "Failed to open backup blob `{path}`",
                            e,
                        )
                        .attach_context("path", storage_path_for_err)
                    })?;
                Ok(Box::new(BackendSourceReader {
                    _permit: permit,
                    handle: self.handle,
                    reader: async_reader,
                    backend: backend_for_reader,
                    path: storage_path_for_reader,
                    offset: 0,
                    failures: self.failures,
                    progress: self.progress,
                    failure_recorded: false,
                    completion_recorded: false,
                    retry_config: self.retry,
                }))
            }
        }
    }
}

/// Sync `Read` adapter over an async `tokio::io::AsyncRead`.
///
/// Each `read()` call drives the underlying async reader on the captured
/// runtime handle. Only safe to use from threads that aren't themselves
/// executing the runtime — which is the case inside `spawn_blocking` and
/// the worker threads rustic spawns from there.
pub struct AsyncReadBridge {
    handle: Handle,
    reader: Pin<Box<dyn AsyncRead + Send + Unpin>>,
}

impl Read for AsyncReadBridge {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let reader = self.reader.as_mut();
        self.handle
            .block_on(async { reader.get_mut().read(buf).await })
    }
}

/// Sync `Read` over a backend-source read with two layers of robustness on
/// top of the plain `AsyncReadBridge`:
///
/// 1. **Concurrency permit** — released only when the reader is dropped,
///    so the source-handle cap is enforced for the entire read lifetime,
///    not just the `backend.read()` call that opened it.
/// 2. **Mid-stream retry** — on a transient `read()` failure (e.g. SFTP
///    `SSH_FX_FAILURE` because the server recycled its handle pool, or a
///    packet drop) the adapter calls `backend.read_range(path, offset, ..)`
///    to re-open at the current byte offset and resumes. Without this, every
///    transient blip turns a blob into a missing entry in the snapshot.
///
/// Backoff schedule comes from the same `RetryConfig` driving the
/// open-side retry inside the SFTP backend, so a single config block
/// governs both layers.
struct BackendSourceReader {
    _permit: OwnedSemaphorePermit,
    handle: Handle,
    reader: Pin<Box<dyn AsyncRead + Send + Unpin>>,
    backend: Arc<dyn StorageBackend>,
    path: String,
    offset: u64,
    /// Shared with `UncloudSource::failures` — ticked on terminal mid-stream
    /// failure so the post-backup summary and the `uncloud:complete` tag
    /// reflect mid-stream errors, not just open-time ones. Open-side
    /// failures tick the counter from `UncloudOpen::open()` directly.
    failures: Arc<AtomicUsize>,
    progress: SourceProgress,
    /// Guards against double-counting: rustic may call `read` again after
    /// a hard error before dropping the reader, and a single failed file
    /// should be one tick on the counter regardless.
    failure_recorded: bool,
    completion_recorded: bool,
    retry_config: RetryConfig,
}

impl BackendSourceReader {
    /// Tick the shared failure counter exactly once for this reader, so a
    /// file that fails to read (after retries) shows up in the post-backup
    /// summary and prevents the snapshot from being tagged
    /// `uncloud:complete`. Without this guard, several `read()` calls
    /// could each tick after a hard error, inflating the failure count.
    fn record_failure(&mut self) {
        if !self.failure_recorded {
            self.failures.fetch_add(1, Ordering::Relaxed);
            self.progress.record_failed_blob();
            self.failure_recorded = true;
        }
    }

    fn record_completed(&mut self) {
        if !self.completion_recorded && !self.failure_recorded {
            self.progress.record_completed_blob();
            self.completion_recorded = true;
        }
    }
}

impl Read for BackendSourceReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.try_read(buf) {
            Ok(n) => {
                self.offset += n as u64;
                if n == 0 {
                    self.record_completed();
                }
                return Ok(n);
            }
            Err(first_err) => {
                let max = self.retry_config.effective_max_attempts().max(1);
                if max == 1 {
                    tracing::error!(
                        "backup blob `{}` failed at offset {} after 1/1 source read attempt; \
                         it will be missing from this snapshot: {first_err}",
                        self.path,
                        self.offset,
                    );
                    self.record_failure();
                    return Err(first_err);
                }

                tracing::warn!(
                    "source read of `{}` at offset {} failed on attempt 1/{max}: {first_err}; reopening",
                    self.path,
                    self.offset,
                );

                let mut delay = self.retry_config.base_delay();
                let max_delay = self.retry_config.max_delay();
                for attempt in 2..=max {
                    if delay > Duration::ZERO {
                        std::thread::sleep(delay);
                    }
                    if let Err(reopen_err) = self.try_reopen() {
                        if attempt < max {
                            tracing::warn!(
                                "source reopen of `{}` at offset {} failed on attempt {attempt}/{max}: {reopen_err}; retrying",
                                self.path,
                                self.offset,
                            );
                            delay = (delay * 2).min(max_delay);
                            continue;
                        }
                        tracing::error!(
                            "backup blob `{}` failed to reopen at offset {} after {attempt}/{max} source read attempts; \
                             it will be missing from this snapshot: {reopen_err}",
                            self.path,
                            self.offset,
                        );
                        self.record_failure();
                        return Err(std::io::Error::other(format!(
                            "reopen failed: {reopen_err}",
                        )));
                    }

                    match self.try_read(buf) {
                        Ok(n) => {
                            self.offset += n as u64;
                            if n == 0 {
                                self.record_completed();
                            }
                            if attempt > 1 {
                                tracing::info!(
                                    "source read of `{}` recovered at offset {} on attempt {attempt}/{max}",
                                    self.path,
                                    self.offset,
                                );
                            }
                            return Ok(n);
                        }
                        Err(e) if attempt < max => {
                            tracing::warn!(
                                "source read of `{}` at offset {} failed on attempt {attempt}/{max}: {e}; reopening",
                                self.path,
                                self.offset,
                            );
                            delay = (delay * 2).min(max_delay);
                        }
                        Err(e) => {
                            tracing::error!(
                                "backup blob `{}` failed at offset {} after {attempt}/{max} source read attempts; \
                                 it will be missing from this snapshot: {e}",
                                self.path,
                                self.offset,
                            );
                            self.record_failure();
                            return Err(e);
                        }
                    }
                }
                unreachable!("source retry loop returns on every terminal state")
            }
        }
    }
}

impl BackendSourceReader {
    fn try_read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let reader = self.reader.as_mut();
        self.handle
            .block_on(async { reader.get_mut().read(buf).await })
    }

    fn try_reopen(&mut self) -> Result<(), crate::error::AppError> {
        let backend = self.backend.clone();
        let path = self.path.clone();
        let offset = self.offset;
        // Drop the failed reader before opening the replacement. SFTP
        // readers hold a pool/op-semaphore permit for their lifetime; if
        // all retrying rustic workers keep their old readers while awaiting
        // `read_range`, the pool can deadlock with every permit held by a
        // reader that is itself waiting for a new permit.
        self.reader = Box::pin(tokio::io::empty());
        let new_reader = self
            .handle
            .block_on(async move { backend.read_range(&path, offset, u64::MAX).await })?;
        self.reader = new_reader;
        Ok(())
    }
}
