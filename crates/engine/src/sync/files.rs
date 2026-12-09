//! Book files moving between a reader's devices, beside sync. A file's record syncs as any row
//! does; its bytes go up after the rows of each sync, and come down only when the reader asks
//! for them on a device. Only a library whose files live in Bookmole's own store, on this device,
//! moves any. Every transfer runs on a connection of its own, outside any transaction, and never
//! holds the sync lock: what it does in the database is the kernel's own short transactions.

use fongo_sync_client::protocol::FileRef;
use fongo_sync_client::protocol::api::ErrorCode;
use fongo_sync_client::{Error as ClientError, FileStatus, Transport};
use sqlx::sqlite::SqliteConnection;
use sqlx::{ConnectOptions, Connection};

use super::cover_store::CoverFiles;
use super::file_store::{BookFiles, LibraryFiles};
use super::http::{HttpTransport, Origin};
use super::identity::{Identity, Stored};
use super::queue_hold::{Hold, Queue};
use super::replica;
use super::session::{SyncError, engine_error, now};
use crate::Engine;
use crate::book_store::{self, Presence, StoreLocation, StoreState, StoredFile};
use crate::error::{EngineError, Result};
use crate::storage::{FileHome, StoreFile};

/// Files one run of uploads or downloads takes up at most.
const RUN_FILES: usize = 16;
/// Runs one sync makes of each at most, so that files which keep failing cannot keep it going.
const RUNS: usize = 32;

/// Why a book's file waits to move between devices, as the last attempt found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileRefusal {
    /// The sync server does not take files.
    NotOffered,
    /// The library may not store files on the server now: sending stops, fetching goes on.
    NotEntitled,
    /// The library is over its allowance of stored files: new files are not sent, rows still
    /// sync.
    OverAllowance,
    /// The server has no room for another file record in this library.
    LibraryFull,
    /// The file is larger than the server takes.
    TooLarge,
    /// The server does not hold the file: the device that has it has not sent it yet.
    NotOnServer,
    /// What the server sent failed its check and was thrown away; it is tried again later.
    Damaged,
    /// This device does not hold the bytes its record names.
    NotHeld,
    /// A refusal this version does not know; tried again later.
    TryLater,
}

/// Where a book's file stands between this device and the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileTransfer {
    /// Nothing waits: the file is here, or is elsewhere and was not asked for here.
    Idle,
    /// Waiting to be sent from here, with what refused it last, if anything.
    ToSend { refused: Option<FileRefusal> },
    /// Asked for here and not arrived: `chunks_done` of `chunks` are written.
    ToFetch {
        chunks_done: u64,
        chunks: u64,
        refused: Option<FileRefusal>,
    },
    /// Another run on this device is fetching it now.
    Fetching { chunks_done: u64, chunks: u64 },
}

/// Why no file moves between this device and the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilesPaused {
    SyncOff,
    /// On this device the library's files live in calibre, which Bookmole never writes to.
    CalibreHome,
}

/// What this device knows, without asking the sync server, about letting go of its copy of a
/// book's file: why it may not, or that only the server can say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LetGo {
    /// Sync does not carry the file, so this copy may be the only one.
    NotCarried,
    /// The file belongs to no book, so nothing could fetch it back.
    NoBook,
    /// The bytes on disk are not the record's: found damaged, or not its size.
    BytesDiffer,
    /// The server does not have it: this device has not sent it yet.
    NotSent,
    /// No file moves between this device and the others ([`FileSync::paused`] says why).
    FilesDoNotMove,
    /// Only the server can say; [`Engine::drop_stored_file_copy`] asks it.
    Ask,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedFile {
    pub file: StoredFile,
    pub transfer: FileTransfer,
    /// `None` when this device holds no copy to let go.
    pub let_go: Option<LetGo>,
}

/// [`LetGo`] for `file`, from what this device knows: whether sync carries it, whether it waits
/// to be sent, and why files do not move here, if they do not.
fn let_go(
    file: &StoredFile,
    carried: bool,
    transfer: FileTransfer,
    paused: Option<FilesPaused>,
) -> Option<LetGo> {
    match file.presence {
        Presence::Present => {}
        Presence::Damaged | Presence::Differs => return Some(LetGo::BytesDiffer),
        _ => return None,
    }
    Some(if !carried {
        LetGo::NotCarried
    } else if file.book_id.is_none() {
        LetGo::NoBook
    } else if paused.is_some() {
        LetGo::FilesDoNotMove
    } else if matches!(transfer, FileTransfer::ToSend { .. }) {
        LetGo::NotSent
    } else {
        LetGo::Ask
    })
}

/// The files sync carries, with where each stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSync {
    pub paused: Option<FilesPaused>,
    pub files: Vec<SyncedFile>,
}

/// Why the work on files stopped short. The rows synced all the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilesFailure {
    /// The server asked this device to wait, or refused with a code this version does not know.
    /// Trying later carries on where this stopped.
    TryLater,
    /// The book store's folder cannot be used now.
    StoreUnavailable(StoreState),
    Sync(SyncError),
    Other(String),
}

impl std::fmt::Display for FilesFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FilesFailure::TryLater => f.write_str(
                "the sync server asked this device to wait; a later sync carries on with files",
            ),
            FilesFailure::StoreUnavailable(state) => {
                write!(f, "the book store's folder is {state}")
            }
            FilesFailure::Sync(e) => e.fmt(f),
            FilesFailure::Other(e) => f.write_str(e),
        }
    }
}

/// What one sync did with files. It says whether things happened, never how many.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each says whether one independent thing happened"
)]
pub struct FilesOutcome {
    /// Files of this device's are on the server now.
    pub sent: bool,
    /// Files asked for here arrived.
    pub fetched: bool,
    /// Sending stopped for the whole library.
    pub stopped: Option<FileRefusal>,
    /// Some file still waits to be sent or fetched; later syncs carry on.
    pub waiting: bool,
    pub failed: Option<FilesFailure>,
    /// A cover another device named was refused here and is never shown: larger than a cover
    /// may be, or not an image within the limits. Said once for each such cover, by the first
    /// sync that finds it. Never true of book files.
    pub declined: bool,
}

/// What the kernel's runs said for the whole library.
#[derive(Debug, Default)]
struct Report {
    stopped: Option<FileRefusal>,
    /// A run of downloads ended some file's download, which for all it says may have arrived.
    downloaded: bool,
}

/// Where each file of one kind stood, by its reference.
type Standing = Vec<(FileRef, FileTransfer)>;

struct Statuses {
    books: Standing,
    covers: Standing,
    /// A book names a cover refused here, which is left out of `covers`.
    declined: bool,
    /// Such a cover was not yet said to be refused.
    declined_unsaid: bool,
    /// The SHA-256 of every cover a book names.
    named: Vec<Vec<u8>>,
}

/// What moving files did, book files and covers apart.
#[derive(Debug, Default)]
pub(crate) struct Moved {
    pub books: Option<FilesOutcome>,
    pub covers: Option<FilesOutcome>,
}

impl FilesOutcome {
    /// What happened to one kind of file between `before` and `after` the runs. A refusal for
    /// the whole library is this kind's when `every_stop`, else only while one of them waits to
    /// be sent.
    fn settle(&mut self, before: &Standing, after: &Standing, report: &Report, every_stop: bool) {
        let was: std::collections::HashMap<Vec<u8>, FileTransfer> =
            before.iter().map(|(f, t)| (f.encode(), *t)).collect();
        for (file, now) in after {
            match (was.get(&file.encode()), now) {
                (Some(FileTransfer::ToSend { .. }), FileTransfer::Idle) => self.sent = true,
                (
                    Some(FileTransfer::ToFetch { .. } | FileTransfer::Fetching { .. }),
                    FileTransfer::Idle,
                ) => self.fetched = true,
                _ => {}
            }
        }
        self.waiting = after.iter().any(|(_, t)| *t != FileTransfer::Idle);
        let sending = after
            .iter()
            .any(|(_, t)| matches!(t, FileTransfer::ToSend { .. }));
        self.stopped = report.stopped.filter(|_| sending || every_stop);
    }
}

/// What asking for a book's file did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchOutcome {
    /// The file is on this device.
    Here(StoredFile),
    /// Not here yet. The request is kept: later syncs carry it on.
    Waiting {
        transfer: FileTransfer,
        failed: Option<FilesFailure>,
    },
}

/// What letting go of this device's copy of a book's file did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropOutcome {
    Dropped,
    /// Kept: sync cannot yet promise the file can be had again. It is not on the server yet, or
    /// something written here is not sent yet.
    Kept,
}

/// The one place that decides a refusal means only "not now". It is never taken for a problem
/// of the library's allowance.
fn try_later(status: u16, code: ErrorCode) -> bool {
    status == 429 || status == 503 || matches!(code, ErrorCode::RateLimited | ErrorCode::Unknown)
}

fn refusal(r: fongo_sync_client::FileRefusal) -> FileRefusal {
    use fongo_sync_client::FileRefusal as Kernel;
    match r {
        Kernel::NotOffered => FileRefusal::NotOffered,
        Kernel::NotEntitled => FileRefusal::NotEntitled,
        Kernel::OverAllowance => FileRefusal::OverAllowance,
        Kernel::LibraryFull => FileRefusal::LibraryFull,
        Kernel::TooLarge => FileRefusal::TooLarge,
        Kernel::NotOnServer => FileRefusal::NotOnServer,
        Kernel::Damaged => FileRefusal::Damaged,
        Kernel::NotHeld => FileRefusal::NotHeld,
        _ => FileRefusal::TryLater,
    }
}

fn transfer(status: FileStatus) -> FileTransfer {
    match status {
        FileStatus::ToUpload { refused } => FileTransfer::ToSend {
            refused: refused.map(refusal),
        },
        FileStatus::ToDownload {
            chunks_done,
            chunks,
            refused,
            ..
        } => FileTransfer::ToFetch {
            chunks_done,
            chunks,
            refused: refused.map(refusal),
        },
        FileStatus::Downloading {
            chunks_done,
            chunks,
        } => FileTransfer::Fetching {
            chunks_done,
            chunks,
        },
        _ => FileTransfer::Idle,
    }
}

fn failure(e: ClientError) -> FilesFailure {
    if let ClientError::Server { status, code } = &e
        && try_later(*status, *code)
    {
        return FilesFailure::TryLater;
    }
    failure_of(engine_error(e))
}

fn failure_of(e: EngineError) -> FilesFailure {
    match e {
        EngineError::Sync(e) => FilesFailure::Sync(e),
        EngineError::StoreUnavailable { state, .. } => FilesFailure::StoreUnavailable(state),
        e => FilesFailure::Other(e.to_string()),
    }
}

/// The reference a record names its file by, when sync carries it.
fn reference(file: &StoreFile) -> Option<FileRef> {
    file.content
        .as_deref()
        .and_then(|c| FileRef::decode(c).ok())
}

/// Whether files can be read from the store's folder as it is.
fn readable(state: StoreState) -> bool {
    matches!(state, StoreState::Ready | StoreState::ReadOnly)
}

/// Whether a download can be placed in the store's folder as it is.
fn writable(location: &StoreLocation) -> bool {
    location.state == StoreState::Ready
        || (location.state == StoreState::NotCreated && location.is_default)
}

impl Engine {
    /// This device's identity, when the library syncs.
    async fn file_identity(&self) -> Result<Box<Identity>> {
        if !self.sync_installed().await? {
            return Err(SyncError::Off.into());
        }
        match self.identities().read().await? {
            Stored::Found(identity) => Ok(identity),
            Stored::Newer => Err(SyncError::SchemaMismatch.into()),
            Stored::Missing | Stored::Unreadable => Err(SyncError::NeedsCredentials.into()),
        }
    }

    /// A connection of the transfers' own, never one of the pool's.
    async fn file_connection(&self) -> Result<SqliteConnection> {
        Ok((*self.storage.pool().connect_options())
            .clone()
            .connect()
            .await?)
    }

    /// Sends this device's files the server lacks, then fetches those asked for here and the
    /// covers named elsewhere, after a sync's rows. Book files move only where this device keeps
    /// them in the book store and its folder can be used now; otherwise their rows are left
    /// exactly as they are, and covers move whatever the file home. Never fails: a failure is
    /// part of what it returns.
    pub(crate) async fn move_files<T: Transport>(
        &self,
        transport: &T,
        identity: &Identity,
    ) -> Moved {
        let books_here = match self.storage.file_home().await {
            Ok(home) => Ok(home.home == FileHome::Bookmole),
            Err(e) => Err(failure_of(e)),
        };
        let _turn = self.sync.files.lock().await;
        let mut moved = Moved::default();
        // A leave may have run between the rows and this turn.
        if !matches!(self.sync_installed().await, Ok(true)) {
            return moved;
        }
        let named = self.name_held_covers().await;
        let images_dir = self.config.images_dir.clone();
        tokio::task::spawn_blocking(move || super::cover_store::sweep_partials(&images_dir))
            .await
            .ok();
        let before = match self.statuses(identity).await {
            Ok(before) => before,
            Err(e) => {
                let failed = Some(failure_of(e));
                return Moved {
                    books: matches!(books_here, Ok(true) | Err(_)).then(|| FilesOutcome {
                        failed: failed.clone(),
                        waiting: true,
                        ..FilesOutcome::default()
                    }),
                    covers: Some(FilesOutcome {
                        failed,
                        waiting: true,
                        ..FilesOutcome::default()
                    }),
                };
            }
        };
        let mut books = FilesOutcome::default();
        let mut covers = FilesOutcome::default();
        let location = self.book_store_here(&books_here, &mut books).await;
        let store_usable = location.as_ref().is_some_and(|l| readable(l.state));
        let covers_store = CoverFiles::new(self.storage.clone(), self.config.images_dir.clone());
        let lost = match self
            .fetch_lost_covers(&covers_store, identity, &before)
            .await
        {
            Ok(lost) => lost,
            Err(e) => {
                covers.failed = Some(failure_of(e));
                Vec::new()
            }
        };
        let cover_work = !lost.is_empty()
            || before.covers.iter().any(|(_, t)| *t != FileTransfer::Idle)
            || covers_store.lacks_any(&before.covers.iter().map(|(f, _)| *f).collect::<Vec<_>>());
        let mut report = Report::default();
        if store_usable || cover_work {
            let book_files: Vec<FileRef> = before.books.iter().map(|(f, _)| *f).collect();
            if let Err(e) = self
                .transfer(
                    transport,
                    identity,
                    location.as_ref(),
                    &book_files,
                    &mut report,
                )
                .await
            {
                books.failed.get_or_insert(e.clone());
                covers.failed = Some(e);
            }
        }
        if let Err(e) = named.and(self.show_covers().await) {
            covers.failed.get_or_insert(failure_of(e));
        }
        let arrived;
        match self.statuses_after(identity).await {
            Ok(after) => {
                books.settle(&before.books, &after.books, &report, true);
                covers.settle(&before.covers, &after.covers, &report, false);
                covers.fetched |= after
                    .covers
                    .iter()
                    .any(|(f, t)| *t == FileTransfer::Idle && lost.contains(f));
                covers.declined = after.declined_unsaid;
                if let Err(e) = self.storage.settle_declined_covers(&after.named).await {
                    covers.failed.get_or_insert(failure_of(e));
                }
                arrived = books.fetched || covers.fetched;
            }
            Err(e) => {
                // Which files arrived cannot be said, so neither kind is said to have fetched;
                // the mark moves all the same, since a page may show one.
                arrived = report.downloaded;
                let failed = failure_of(e);
                for outcome in [&mut books, &mut covers] {
                    outcome.waiting = true;
                    outcome.failed.get_or_insert(failed.clone());
                }
            }
        }
        if let Some(location) = &location
            && books.failed.is_none()
            && !writable(location)
        {
            books.failed = Some(FilesFailure::StoreUnavailable(location.state));
        }
        // Under the turn a leave in this process takes too, so its removal of the mark comes
        // after this or finds the pass not begun.
        if arrived {
            super::report::arrived(self.data_dir(), &identity.credentials.device_id().to_hex());
        }
        moved.books = matches!(books_here, Ok(true) | Err(_)).then_some(books);
        moved.covers =
            (!before.covers.is_empty() || before.declined || covers != FilesOutcome::default())
                .then_some(covers);
        moved
    }

    /// The book store, where this device keeps book files there, and why it cannot be used if
    /// it cannot.
    async fn book_store_here(
        &self,
        books_here: &std::result::Result<bool, FilesFailure>,
        books: &mut FilesOutcome,
    ) -> Option<StoreLocation> {
        let location = match books_here {
            Ok(true) => match self.store_location().await {
                Ok(location) => Some(location),
                Err(e) => {
                    books.failed = Some(failure_of(e));
                    None
                }
            },
            Ok(false) => None,
            Err(e) => {
                books.failed = Some(e.clone());
                None
            }
        };
        if let Some(location) = &location
            && !readable(location.state)
        {
            books.failed = Some(FilesFailure::StoreUnavailable(location.state));
        }
        location
    }

    /// The kernel's runs of uploads, then downloads, over the store of every kind of file this
    /// device can hold now: book files only where `location` is the book store and can be read
    /// from (and, for downloads, written to). Where it cannot, the rows of `book_files` are held
    /// for the run as another run holds a file it works on, which the kernel leaves alone: they
    /// are neither tried nor set aside, and the first run once the store is back takes them up.
    async fn transfer<T: Transport>(
        &self,
        transport: &T,
        identity: &Identity,
        location: Option<&StoreLocation>,
        book_files: &[FileRef],
        report: &mut Report,
    ) -> std::result::Result<(), FilesFailure> {
        let replica = replica().map_err(failure_of)?;
        let store = |usable: fn(&StoreLocation) -> bool| LibraryFiles {
            books: location
                .filter(|l| usable(l))
                .map(|l| BookFiles::new(self.storage.clone(), l.clone(), None)),
            covers: CoverFiles::new(self.storage.clone(), self.config.images_dir.clone()),
        };
        let library = identity.credentials.library_id();
        let hold = Hold::new().map_err(failure_of)?;
        let mut conn = self.file_connection().await.map_err(failure_of)?;
        let moved = async {
            let sending = store(|l| readable(l.state));
            let held = if sending.books.is_none() {
                hold.take(&mut conn, library, Queue::Uploads, book_files, now())
                    .await
                    .map_err(failure_of)?
            } else {
                0
            };
            for _ in 0..RUNS {
                let run = fongo_sync_client::upload(
                    &mut conn,
                    &replica,
                    transport,
                    &identity.credentials,
                    &sending,
                    now,
                    RUN_FILES + held,
                )
                .await
                .map_err(failure)?;
                if !run.offered {
                    report.stopped = Some(FileRefusal::NotOffered);
                    return Ok(());
                }
                if let Some(stopped) = run.stopped {
                    report.stopped = Some(refusal(stopped));
                    break;
                }
                if run.waiting <= held || run.done + run.parked == 0 {
                    break;
                }
            }
            let fetching = store(writable);
            let held = if fetching.books.is_none() {
                hold.take(&mut conn, library, Queue::Downloads, book_files, now())
                    .await
                    .map_err(failure_of)?
            } else {
                0
            };
            for _ in 0..RUNS {
                let run = fongo_sync_client::download(
                    &mut conn,
                    &replica,
                    transport,
                    &identity.credentials,
                    &fetching,
                    now,
                    RUN_FILES + held,
                )
                .await
                .map_err(failure)?;
                report.downloaded |= run.done > 0;
                if run.waiting <= held || run.done + run.parked == 0 {
                    break;
                }
            }
            if location.is_some() {
                self.fill_asks().await.map_err(failure_of)?;
            }
            Ok(())
        }
        .await;
        hold.release(&mut conn, library).await.ok();
        conn.close().await.ok();
        moved
    }

    /// [`Engine::statuses`] once a pass has moved its files.
    async fn statuses_after(&self, identity: &Identity) -> Result<Statuses> {
        #[cfg(test)]
        if self
            .sync
            .fail_statuses_after_transfer
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(EngineError::Other("injected failure".into()));
        }
        self.statuses(identity).await
    }

    /// Where each file sync carries stands in the kernel's queues, book files and covers apart.
    async fn statuses(&self, identity: &Identity) -> Result<Statuses> {
        let books: Vec<FileRef> = self
            .storage
            .synced_store_files(None)
            .await?
            .iter()
            .filter_map(reference)
            .collect();
        let refused = self.storage.declined_covers().await?;
        let named: Vec<FileRef> = self
            .storage
            .named_covers()
            .await?
            .iter()
            .filter_map(|r| FileRef::decode(r).ok())
            .collect();
        let (covers, declined): (Vec<FileRef>, Vec<FileRef>) = named.iter().partition(|f| {
            f.size <= crate::images::COVER_LIMIT as u64 && !refused.contains_key(&f.hash.0[..])
        });
        for file in &declined {
            if !refused.contains_key(&file.hash.0[..]) {
                self.storage.decline_cover(&file.hash.0).await?;
            }
        }
        let declined_unsaid = declined
            .iter()
            .any(|f| refused.get(&f.hash.0[..]) != Some(&true));
        let mut conn = self.storage.pool().acquire().await?;
        let library = identity.credentials.library_id();
        let mut status = async |refs: &[FileRef]| -> Result<Vec<(FileRef, FileTransfer)>> {
            let found = fongo_sync_client::file_status(&mut conn, library, refs)
                .await
                .map_err(engine_error)?;
            Ok(refs
                .iter()
                .copied()
                .zip(found.into_iter().map(transfer))
                .collect())
        };
        let books = status(&books).await?;
        let covers = status(&covers).await?;
        Ok(Statuses {
            books,
            covers,
            declined: !declined.is_empty(),
            declined_unsaid,
            named: named.iter().map(|f| f.hash.0.to_vec()).collect(),
        })
    }

    /// Names as the cover sync carries each cover this device held from a file before covers
    /// synced, where no other device named one first. Run only after a sync read what the others
    /// sent: an older cover held here must not replace one named elsewhere meanwhile. A cover
    /// whose file cannot be read, or that another device would refuse, is left as it is, never
    /// named.
    pub(crate) async fn name_held_covers(&self) -> Result<()> {
        for (book, path, reader) in self.storage.covers_to_name().await? {
            let Some(path) = path.filter(|p| !crate::images::downloaded(p)) else {
                self.storage.name_held_cover(book, reader, None).await?;
                continue;
            };
            let images_dir = self.config.images_dir.clone();
            let at = path.clone();
            let named = tokio::task::spawn_blocking(move || {
                use std::io::Read;
                let mut bytes = Vec::new();
                std::fs::File::open(&at)
                    .ok()?
                    .take(crate::images::COVER_LIMIT as u64 + 1)
                    .read_to_end(&mut bytes)
                    .ok()?;
                if !crate::images::travels(&bytes) {
                    return None;
                }
                let file = FileRef::of(&bytes);
                let named = crate::images::named_hash(std::path::Path::new(&at))
                    == Some(crate::storage::sha256_hex(&file.hash).as_str());
                let stored = if named {
                    None
                } else {
                    Some(crate::images::store_cover(&bytes, &images_dir).ok()?)
                };
                Some((stored, file.encode()))
            })
            .await
            .map_err(|e| EngineError::Other(format!("naming a cover: {e}")))?;
            let named = named
                .as_ref()
                .map(|(cover, reference)| (path.as_str(), cover.as_ref(), reference.as_slice()));
            self.storage.name_held_cover(book, reader, named).await?;
        }
        Ok(())
    }

    /// Queues for download each cover a book shows whose bytes are not here and that no queue
    /// holds: one this device named itself and no longer holds, for whatever reason, is fetched
    /// as any cover named elsewhere is. Those it queued.
    async fn fetch_lost_covers(
        &self,
        covers: &CoverFiles,
        identity: &Identity,
        before: &Statuses,
    ) -> Result<Vec<FileRef>> {
        let idle: std::collections::HashSet<Vec<u8>> = before
            .covers
            .iter()
            .filter(|(_, t)| *t == FileTransfer::Idle)
            .map(|(f, _)| f.encode())
            .collect();
        let mut lost = Vec::new();
        for cover in self.storage.synced_covers(None).await? {
            if super::cover_store::shown(&cover) || !idle.contains(&cover.reference) {
                continue;
            }
            let Ok(file) = FileRef::decode(&cover.reference) else {
                continue;
            };
            if !lost.contains(&file) && covers.held(&file).await?.is_none() {
                lost.push(file);
            }
        }
        if lost.is_empty() {
            return Ok(lost);
        }
        let mut changes = fongo_sync_client::sqlite::FileChanges::default();
        changes.automatic.clone_from(&lost);
        let mut conn = self.storage.pool().acquire().await?;
        fongo_sync_client::note_files(
            &mut conn,
            identity.credentials.library_id(),
            &changes,
            now(),
        )
        .await
        .map_err(engine_error)?;
        Ok(lost)
    }

    /// Shows each cover sync carries whose bytes are here, where its book shows another.
    pub(crate) async fn show_covers(&self) -> Result<bool> {
        CoverFiles::new(self.storage.clone(), self.config.images_dir.clone())
            .show_all()
            .await
    }

    /// The files sync carries, one book's or every book's but those in Recently deleted (which
    /// still move as any file does), with whether this device holds each
    /// and what waits to move, and what is known here about letting each copy go: problems first ([`book_store::problems_first`]), then by book and
    /// the order they were added. An unknown book is `NotFound`.
    pub async fn stored_file_sync(&self, book_id: Option<i64>) -> Result<FileSync> {
        if let Some(id) = book_id
            && self.storage.get_book(id).await?.is_none()
        {
            return Err(EngineError::NotFound(format!("book id {id}")));
        }
        let mut records = self.storage.synced_store_files(book_id).await?;
        if book_id.is_none() {
            let removed = self.storage.removed_book_ids().await?;
            records.retain(|r| r.book_id.is_none_or(|b| !removed.contains(&b)));
        }
        let refs: Vec<Option<FileRef>> = records.iter().map(reference).collect();
        let files = self.describe_all(records).await?;
        let identity = match self.file_identity().await {
            Ok(identity) => Some(identity),
            Err(EngineError::Sync(
                SyncError::Off | SyncError::NeedsCredentials | SyncError::SchemaMismatch,
            )) => None,
            Err(e) => return Err(e),
        };
        let paused = if identity.is_none() {
            Some(FilesPaused::SyncOff)
        } else if self.storage.file_home().await?.home != FileHome::Bookmole {
            Some(FilesPaused::CalibreHome)
        } else {
            None
        };
        let mut transfers = vec![FileTransfer::Idle; files.len()];
        if let Some(identity) = identity {
            let known: Vec<FileRef> = refs.iter().flatten().copied().collect();
            let mut conn = self.storage.pool().acquire().await?;
            let mut statuses = fongo_sync_client::file_status(
                &mut conn,
                identity.credentials.library_id(),
                &known,
            )
            .await
            .map_err(engine_error)?
            .into_iter();
            for (slot, r) in transfers.iter_mut().zip(&refs) {
                if r.is_some()
                    && let Some(status) = statuses.next()
                {
                    *slot = transfer(status);
                }
            }
        }
        let mut files: Vec<SyncedFile> = files
            .into_iter()
            .zip(transfers)
            .zip(&refs)
            .map(|((file, transfer), r)| SyncedFile {
                let_go: let_go(&file, r.is_some(), transfer, paused),
                file,
                transfer,
            })
            .collect();
        book_store::problems_first(&mut files, |f| f.file.presence);
        Ok(FileSync { paused, files })
    }

    /// Fetches a book's file that another device holds, now. Bytes this device already holds
    /// under another book are copied from there once their hash is checked. The request is
    /// recorded here and outlives a failure and a restart: later syncs carry it on until the file
    /// is here, and a download is placed only as a record asked for. Never makes a record.
    pub async fn fetch_stored_file(&self, file_id: i64) -> Result<FetchOutcome> {
        self.fetch_stored_file_via(file_id, HttpTransport::new)
            .await
    }

    pub(crate) async fn fetch_stored_file_via<T: Transport>(
        &self,
        file_id: i64,
        transport: impl FnOnce(Origin) -> Result<T>,
    ) -> Result<FetchOutcome> {
        let file = self.carried_file(file_id).await?;
        let location = self.store_location().await?;
        if book_store::presence(&location.root, location.state, &file) == Presence::Present {
            return Ok(FetchOutcome::Here(self.describe_stored(file_id).await?));
        }
        let (Some(content), Some(_)) = (reference(&file), file.book_id) else {
            return Err(EngineError::InvalidInput(format!(
                "stored file id {file_id} belongs to no book, so no device fetches it"
            )));
        };
        self.files_move_here("to fetch them from other devices")
            .await?;
        if !writable(&location) {
            return Err(EngineError::StoreUnavailable {
                root: location.root,
                state: location.state,
            });
        }
        let identity = self.file_identity().await?;
        self.storage.ask_store_file(file_id).await?;
        if self.fill_from_here(&location, &file, &content).await? {
            self.storage.clear_store_file_ask(file_id).await?;
            return Ok(FetchOutcome::Here(self.describe_stored(file_id).await?));
        }
        let transport = transport(identity.origin.clone())?;
        let replica = replica()?;
        let _turn = self.sync.files.lock().await;
        let store = BookFiles::new(self.storage.clone(), location.clone(), Some(file_id));
        let mut conn = self.file_connection().await?;
        let fetched = fongo_sync_client::fetch(
            &mut conn,
            &replica,
            &transport,
            &identity.credentials,
            &store,
            now,
            content,
        )
        .await;
        conn.close().await.ok();
        self.fill_asks().await?;
        let described = self.describe_stored(file_id).await?;
        if described.presence == Presence::Present {
            // Other pages, and other processes, show whether the file is here.
            super::report::arrived(self.data_dir(), &identity.credentials.device_id().to_hex());
            return Ok(FetchOutcome::Here(described));
        }
        Ok(match fetched {
            Ok(status) => FetchOutcome::Waiting {
                transfer: transfer(status),
                failed: None,
            },
            Err(e) => {
                let failed = failure(e);
                let mut conn = self.storage.pool().acquire().await?;
                let status = fongo_sync_client::file_status(
                    &mut conn,
                    identity.credentials.library_id(),
                    &[content],
                )
                .await
                .map_err(engine_error)?;
                FetchOutcome::Waiting {
                    transfer: status
                        .into_iter()
                        .next()
                        .map_or(FileTransfer::Idle, transfer),
                    failed: Some(failed),
                }
            }
        })
    }

    /// Lets go of this device's copy of a book's file, to make room, only where sync can promise
    /// the file can be had again: the server holds it whole and nothing written here that names
    /// it is unsent. Otherwise the copy is kept. The record stays, and fetching brings it back;
    /// a file whose book was removed is refused, since nothing could fetch it back, and so is
    /// every file while the library's files live in calibre here, since nothing is fetched then.
    pub async fn drop_stored_file_copy(&self, file_id: i64) -> Result<DropOutcome> {
        self.drop_stored_file_copy_via(file_id, HttpTransport::new)
            .await
    }

    pub(crate) async fn drop_stored_file_copy_via<T: Transport>(
        &self,
        file_id: i64,
        transport: impl FnOnce(Origin) -> Result<T>,
    ) -> Result<DropOutcome> {
        let file = self.carried_file(file_id).await?;
        let location = self.store_location().await?;
        if book_store::presence(&location.root, location.state, &file) != Presence::Present {
            return Err(EngineError::InvalidInput(format!(
                "this device does not hold stored file id {file_id}"
            )));
        }
        let Some(content) = reference(&file) else {
            return Err(EngineError::InvalidInput(format!(
                "stored file id {file_id} is not carried by sync, so this copy may be the only one"
            )));
        };
        if file.book_id.is_none() {
            return Err(EngineError::InvalidInput(format!(
                "stored file id {file_id} belongs to no book, so nothing could fetch it back"
            )));
        }
        self.files_move_here("before letting a copy go, so that it can be fetched back")
            .await?;
        let identity = self.file_identity().await?;
        let transport = transport(identity.origin.clone())?;
        let replica = replica()?;
        let _turn = self.sync.files.lock().await;
        let mut conn = self.file_connection().await?;
        let may = fongo_sync_client::may_drop(
            &mut conn,
            &replica,
            &transport,
            &identity.credentials,
            now,
            &[content.hash],
        )
        .await;
        conn.close().await.ok();
        if may.map_err(engine_error)?.first() != Some(&true) {
            return Ok(DropOutcome::Kept);
        }
        book_store::drop_copy(&self.storage, &location, &file)
            .await
            .map_err(|e| match e {
                EngineError::FileKept { message, .. } => EngineError::InvalidInput(message),
                e => e,
            })?;
        Ok(DropOutcome::Dropped)
    }

    /// Gives `file` a copy of its bytes from another record this device holds, checked by hash
    /// as it is copied; a held copy found not to be those bytes is marked damaged, so that it no
    /// longer counts as held. Whether `file` holds its bytes now.
    async fn fill_from_here(
        &self,
        location: &StoreLocation,
        file: &StoreFile,
        content: &FileRef,
    ) -> Result<bool> {
        for other in self.storage.store_files_of(content).await? {
            if other.id == file.id
                || book_store::presence(&location.root, location.state, &other) != Presence::Present
            {
                continue;
            }
            if book_store::copy_held(&self.storage, location, &other, file).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Settles what was asked for on this device: an ask whose record has its file, or whose
    /// record no longer has a book, is forgotten; one whose bytes another record holds here is
    /// filled by a checked copy, then forgotten.
    async fn fill_asks(&self) -> Result<()> {
        let location = &self.store_location().await?;
        for asked in self.storage.asked_store_files().await? {
            let held =
                book_store::presence(&location.root, location.state, &asked) == Presence::Present;
            let settled = match (asked.book_id, reference(&asked)) {
                (Some(_), Some(content)) if !held => {
                    self.fill_from_here(location, &asked, &content).await?
                }
                _ => true,
            };
            if settled {
                self.storage.clear_store_file_ask(asked.id).await?;
            }
        }
        Ok(())
    }

    /// Refuses, saying what the reader should do `for_what`, while this library's files live in
    /// calibre on this device: no book file moves between it and the others then.
    async fn files_move_here(&self, for_what: &str) -> Result<()> {
        if self.storage.file_home().await?.home == FileHome::Bookmole {
            return Ok(());
        }
        Err(EngineError::InvalidInput(format!(
            "this library's files live in calibre on this device; make Bookmole their home \
             {for_what}"
        )))
    }

    async fn carried_file(&self, file_id: i64) -> Result<StoreFile> {
        self.storage
            .store_file(file_id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("stored file id {file_id}")))
    }
}
