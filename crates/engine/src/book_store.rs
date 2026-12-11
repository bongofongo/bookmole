//! The book store: a folder the reader picks where Bookmole holds a library's ebook files when it,
//! not calibre, is their home. Files sit at `Author/Title/Title.ext` (`store_path`); the database
//! records each file's format, hash and size, and where this device holds it.
//!
//! Every write goes through `.incoming/` and a rename, and every rename is recorded before it is
//! made and confirmed after, so an interrupted add or move leaves the file at a recorded path and
//! [`reconcile`] finishes it on the next open. A folder that is missing, read-only or on a drive
//! that is not mounted is reported as a [`StoreState`]; it never makes a file count as gone, and
//! nothing here deletes a reader's file.
//!
//! The store's folder carries a marker file holding this library's id. A folder without it (an
//! empty mount point, a folder of someone else's) is never written to; only the default folder is
//! ever made, and nothing creates a folder the reader chose. Every create, rename and delete goes
//! through `store_fs`, relative to folders held open. Listing, status and an ordinary open write
//! nothing into the folder.
//!
//! On a disk that ignores case, a change of only the case of a book's folder leaves the folder's
//! old case on disk; on a disk that heeds case its files then list as missing until `tidy`
//! (`relocate`) finds them by their caseless names and hash and moves them, except a book whose
//! old-case author folder now sits beside a new-case one another book made.
//!
//! The store id is per database, so two devices of one synced library cannot share one folder as
//! their store; sync moves files between devices instead (`sync::files`): `store_files` syncs, and
//! a download lands here by the same rules as an add.
//!
//! The same bytes under two books are two files, each in its own book's folder: no hard links and
//! no sharing. `store_files` points at books without a foreign key.
//!
//! A download is placed as the record the reader asked for. Where no record still asks for the
//! bytes when they arrive (its book was removed, or folded into another), they are kept rather
//! than thrown away: under a book's record of those bytes, in that book's folder, since the book
//! that now holds the record is where the reader would look; or, where no book has one, in
//! [`BOOKLESS`] at the store's top, listed among files that belong to no book.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::book::Book;
use crate::error::{EngineError, Result};
use crate::files;
use crate::removal::FileKept;
use crate::storage::{Arrival, FileHome, NewStoreFile, Storage, StoreFile, now_unix};
use crate::store_fs::{self, Dir, Kind};
use crate::store_path::{self, INCOMING, Refusal};

/// The marker file in the store's folder; it holds the library's store id.
pub const MARKER: &str = ".bookmole-store";

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// A temp file left in `.incoming/` by a run that stopped is removed once it has been still this
/// long and no process holds its lock; a copy in progress holds the lock and keeps writing.
const STRAY_AFTER: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// A download's partial file in `.incoming/` is kept across pauses so the download resumes; one
/// still this long, and held by no process, is removed, and a download that wanted it starts over.
pub(crate) const FETCH_STRAY_AFTER: std::time::Duration =
    std::time::Duration::from_secs(7 * 24 * 60 * 60);

/// The ending of a download's partial file, which a stopped add's sweep leaves alone.
pub(crate) const FETCH_SUFFIX: &str = ".fetch";

/// What the store's folder is like now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreState {
    Ready,
    /// The default folder, not made or not set up yet; the first file added does both. Once the
    /// library has a store, its default folder gone is [`StoreState::Missing`], made again only
    /// when the reader takes it back.
    NotCreated,
    /// Nothing is at the path: moved, deleted, or on a drive that is not mounted.
    Missing,
    NotAFolder,
    ReadOnly,
    /// The folder is there but cannot be listed.
    Unreadable,
    /// The folder is there but is not this library's store: it lacks the marker (an empty mount
    /// point of a drive that is not connected, say). Nothing is written into it.
    NotThisStore,
}

impl std::fmt::Display for StoreState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            StoreState::Ready => "ready",
            StoreState::NotCreated => "not created yet",
            StoreState::Missing => "missing",
            StoreState::NotAFolder => "not a folder",
            StoreState::ReadOnly => "read-only",
            StoreState::Unreadable => "unreadable",
            StoreState::NotThisStore => "not this library's book store",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreLocation {
    pub root: PathBuf,
    /// The folder beside the vault, not one the reader chose.
    pub is_default: bool,
    pub state: StoreState,
    /// Another program syncs this folder too. Allowed; a frontend says so.
    pub cloud: Option<crate::CloudFolder>,
    /// Set only by choosing a folder with `adopt`: what it held against the records.
    pub adoption: Option<Adoption>,
}

/// Whether this device holds a recorded file. Only a verify the reader asks for hashes; listing
/// compares sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    Present,
    /// The store's folder is there and the file is not.
    Missing,
    /// This device's last verify found other bytes in it. Adding the book's file again stores a good
    /// copy beside it; the damaged file stays, listed as unreferenced.
    Damaged,
    /// The file at the recorded path is not the recorded size, and no verify has looked at it: it
    /// may be another program's file. It is never replaced.
    Differs,
    /// The store's folder itself cannot be reached, so nothing is known about the file.
    Unavailable,
    /// A move was interrupted; the next open finishes it.
    Moving,
    /// This device does not hold the file.
    NotHere,
    /// The recorded path is not plain or passes through a symbolic link; it is never opened.
    Refused,
}

/// The order every listing of stored files keeps: files with problems first (missing, then
/// damaged, then differs), then the rest, each group in the order it was given.
pub fn problems_first<T>(items: &mut [T], presence: impl Fn(&T) -> Presence) {
    items.sort_by_key(|item| match presence(item) {
        Presence::Missing => 0,
        Presence::Damaged => 1,
        Presence::Differs => 2,
        _ => 3,
    });
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredFile {
    pub id: i64,
    pub book_id: Option<i64>,
    /// The title of the book it belongs to, when that book has one.
    pub book_title: Option<String>,
    pub format: String,
    pub sha256: String,
    pub size: i64,
    pub original_name: Option<String>,
    pub added_at: i64,
    pub unreferenced_since: Option<i64>,
    /// Relative to the store's folder, joined with `/`.
    pub rel_path: Option<String>,
    /// Absolute, under the store's folder as it is set now.
    pub path: Option<PathBuf>,
    pub presence: Presence,
    pub verified_at: Option<i64>,
    pub damaged_at: Option<i64>,
    /// Where the book's title and authors would put the file, when that is not where it is: a
    /// change the reader did not make (a provider's, calibre's) does not move a folder until
    /// the reader tidies.
    pub planned_path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddOutcome {
    Added,
    /// This book already has these bytes here; nothing was written.
    AlreadyHeld,
    /// This book had these bytes recorded and the file was gone; it is back.
    Restored,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedFile {
    pub outcome: AddOutcome,
    pub file: StoredFile,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CalibreCopyOutcome {
    WouldCopy,
    Copied,
    AlreadyHeld,
    /// calibre's last scan named a file that is not on disk now.
    SourceMissing,
    /// calibre holds this book but no scan recorded its files: a calibre import records them.
    NotRecorded,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalibreCopyEntry {
    pub book_id: i64,
    pub calibre_uuid: String,
    pub format: Option<String>,
    pub source: Option<PathBuf>,
    /// Bytes on disk now; `None` when the file is not there.
    pub size: Option<i64>,
    pub outcome: CalibreCopyOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalibreCopyReport {
    pub dry_run: bool,
    pub owed_since: Option<i64>,
    /// Set once every file is copied; after that calibre is not followed. A file not copied for
    /// any reason keeps the copy owed, and running it again carries on.
    pub done_at: Option<i64>,
    pub entries: Vec<CalibreCopyEntry>,
    /// The files this run copied, or in a dry run would copy. Zero once the copy is done.
    pub total_files: usize,
    /// Their bytes as they are on disk now; `None` when the size of any of them is unknown.
    pub total_bytes: Option<i64>,
}

/// [`CalibreCopyReport::total_files`] and [`CalibreCopyReport::total_bytes`] for `entries`.
fn copy_totals(entries: &[CalibreCopyEntry]) -> (usize, Option<i64>) {
    let counted = entries.iter().filter(|e| {
        matches!(
            e.outcome,
            CalibreCopyOutcome::WouldCopy | CalibreCopyOutcome::Copied
        )
    });
    let files = counted.clone().count();
    let bytes = counted.map(|e| e.size).sum();
    (files, bytes)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveOutcome {
    WouldMove,
    Moved,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreMove {
    pub file_id: i64,
    pub book_id: i64,
    pub from: String,
    pub to: String,
    pub outcome: MoveOutcome,
}

/// The shape of every store id the engine makes: 32 lowercase hex characters (16 random bytes).
/// Anything else, from a marker file or the database, is never taken as an id.
pub(crate) fn is_store_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Bytes of a marker file read at most: an id and a line ending, with room to spare.
const MARKER_MAX: usize = 256;

/// What the marker in `dir` holds: `None` when there is no marker, `Some(None)` when something is
/// there that is not a marker this engine wrote (not a regular file, too long, not an id).
fn marker_of(dir: &Dir) -> Option<Option<String>> {
    dir.stat(MARKER).ok()??;
    let bytes = dir.read_small(MARKER, MARKER_MAX).ok().flatten();
    Some(
        bytes
            .and_then(|b| String::from_utf8(b).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| is_store_id(s)),
    )
}

fn marker_in(root: &Path) -> Option<String> {
    marker_of(&Dir::open_root(root).ok()?).flatten()
}

/// Files operating systems and sync programs leave in any folder, which do not make it someone's:
/// a list, kept by hand.
const SYSTEM_FILES: &[&str] = &[
    ".DS_Store",
    "desktop.ini",
    "Thumbs.db",
    ".dropbox",
    ".dropbox.attr",
    "Icon\r",
    ".localized",
    ".directory",
    ".sync",
    ".stfolder",
];

fn is_empty_folder(names: &[String]) -> bool {
    names.iter().all(|n| SYSTEM_FILES.contains(&n.as_str()))
}

/// Why a folder needs the reader's word before it becomes the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdoptRefusal {
    /// It is the store's folder as recorded, but its marker file is gone: deleted, or renamed by a
    /// sync program as a conflicted copy.
    MarkerMissing,
    /// It holds other files and no marker.
    OtherFiles,
    /// Its marker names another library, or this one from before its records were restored.
    OtherLibrary,
    /// Its marker names a store these records have never had: they may be restored from an
    /// older database.
    RecordsRestored,
    /// Something named as the marker is there that this engine did not write: not a regular file,
    /// too long, or not an id.
    MarkerUnreadable,
}

impl std::fmt::Display for AdoptRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            AdoptRefusal::MarkerMissing => {
                "this is the book store's folder, but its marker file is missing (deleted, or \
                 renamed by a sync program)"
            }
            AdoptRefusal::OtherFiles => {
                "this folder holds other files and is not marked as a book store"
            }
            AdoptRefusal::OtherLibrary => {
                "this folder is marked as another library's book store, or as this library's from \
                 before its records were restored"
            }
            AdoptRefusal::MarkerUnreadable => {
                "this folder holds a store marker that is not one Bookmole writes"
            }
            AdoptRefusal::RecordsRestored => {
                "this folder is marked as a book store these records do not know; they may be \
                 restored from an older database"
            }
        })
    }
}

/// What adopting a folder found, against the records, before it was adopted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Adoption {
    /// Recorded files at their paths with the recorded size.
    pub present: usize,
    /// Recorded files not there, or not that size.
    pub missing: usize,
    /// Files in the folder that no record names.
    pub unknown: usize,
    /// The folder was marked by another library. If that library still uses it, it loses it;
    /// files at this library's paths that differ from its records are left as they are, and this
    /// library's copies go beside them.
    pub other_library: bool,
}

/// Entries looked at when counting a folder's files for [`Adoption`].
const ADOPT_WALK_MAX: usize = 200_000;

/// What the folder is like, by metadata only: nothing is written. Writability is what the
/// permissions say; a write proves it.
pub(crate) fn state_of(root: &Path, is_default: bool, store_id: Option<&str>) -> StoreState {
    let meta = match std::fs::metadata(root) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return if is_default && store_id.is_none() && root.parent().is_some_and(Path::is_dir) {
                StoreState::NotCreated
            } else {
                StoreState::Missing
            };
        }
        Err(_) => return StoreState::Unreadable,
    };
    if !meta.is_dir() {
        return StoreState::NotAFolder;
    }
    let names: Vec<String> = match std::fs::read_dir(root) {
        Ok(entries) => entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect(),
        Err(_) => return StoreState::Unreadable,
    };
    let marked = store_id.is_some() && marker_in(root).as_deref() == store_id;
    if !marked {
        return if is_default && is_empty_folder(&names) {
            StoreState::NotCreated
        } else {
            StoreState::NotThisStore
        };
    }
    if store_fs::writable(root) {
        StoreState::Ready
    } else {
        StoreState::ReadOnly
    }
}

/// Whether nothing is unreachable: listing and reading need no write.
fn readable_state(state: StoreState) -> bool {
    matches!(state, StoreState::Ready | StoreState::ReadOnly)
}

fn refused(rel_path: &str, why: Refusal) -> EngineError {
    let detail = match why {
        Refusal::NotPlain => "is not a plain path".to_string(),
        Refusal::Link(p) => format!("passes through the link {}", p.display()),
    };
    EngineError::InvalidInput(format!("the store path {rel_path:?} {detail}"))
}

fn unavailable(root: &Path, state: StoreState) -> EngineError {
    EngineError::StoreUnavailable {
        root: root.to_path_buf(),
        state,
    }
}

/// The store held open for writing, its marker checked through the handle.
pub(crate) struct OpenStore {
    root: PathBuf,
    dir: Dir,
    id: String,
}

/// What every temp file this library writes is named with first: its store id. The sweep removes
/// only names that start with it, so another library's temp files in a folder taken over from it
/// are never touched.
fn temp_prefix(store_id: &str) -> String {
    if is_store_id(store_id) {
        format!("{}-", &store_id[..16])
    } else {
        "unknown-store-".to_string()
    }
}

impl OpenStore {
    fn open(root: &Path, store_id: &str) -> Result<OpenStore> {
        let dir = Dir::open_root(root).map_err(|_| unavailable(root, StoreState::Missing))?;
        let marked =
            is_store_id(store_id) && marker_of(&dir).flatten().as_deref() == Some(store_id);
        if !marked {
            return Err(unavailable(root, StoreState::NotThisStore));
        }
        Ok(OpenStore {
            root: root.to_path_buf(),
            dir,
            id: store_id.to_string(),
        })
    }

    /// The folder held open is still the one at the store's path: it was not moved away or
    /// unmounted while work was under way.
    fn still_there(&self) -> bool {
        match (
            Dir::open_root(&self.root).and_then(|d| d.id()),
            self.dir.id(),
        ) {
            (Ok(now), Ok(held)) => now == held,
            _ => false,
        }
    }

    /// The name a download of `sha256` assembles in, under `.incoming/`, for the partial `token`.
    pub(crate) fn partial_name(&self, sha256: &str, token: &str) -> String {
        let short = &sha256[..sha256.len().min(16)];
        format!("{}{short}-{token}{FETCH_SUFFIX}", temp_prefix(&self.id))
    }

    /// `.incoming/`, made first when `create`.
    pub(crate) fn incoming(&self, create: bool) -> Result<Dir> {
        self.dir
            .sub(INCOMING, create)
            .map_err(|e| self.io(INCOMING, e))
    }

    pub(crate) fn check_still_there(&self) -> Result<()> {
        if self.still_there() {
            Ok(())
        } else {
            Err(unavailable(&self.root, StoreState::Missing))
        }
    }

    fn io(&self, what: &str, e: std::io::Error) -> EngineError {
        if matches!(e.kind(), std::io::ErrorKind::PermissionDenied) || e.raw_os_error() == Some(30)
        {
            return unavailable(&self.root, StoreState::ReadOnly);
        }
        if !self.still_there() {
            return unavailable(&self.root, StoreState::Missing);
        }
        EngineError::InvalidInput(format!(
            "the store path {what:?} cannot be used: {e} (a link, or not a folder)"
        ))
    }

    /// The folder of `rel` and its last name, the folder made when `create`.
    fn parent_of<'a>(&self, rel: &'a str, create: bool) -> Result<(Dir, &'a str)> {
        if !store_path::is_plain(rel) {
            return Err(refused(rel, Refusal::NotPlain));
        }
        let (folder, name) = rel.rsplit_once('/').unwrap_or(("", rel));
        let dir = self.dir.walk(folder, create).map_err(|e| self.io(rel, e))?;
        Ok((dir, name))
    }

    /// A regular file at `rel`, if one is there.
    fn file_at(&self, rel: &str) -> Option<(Dir, String, store_fs::Stat)> {
        let (dir, name) = self.parent_of(rel, false).ok()?;
        let stat = dir.stat(name).ok()??;
        (stat.kind == Kind::File).then(|| (dir, name.to_string(), stat))
    }
}

/// Opens the store to write: the default folder is made and marked on first use; any other must
/// already carry this library's marker.
pub(crate) async fn open_for_write(
    storage: &Storage,
    location: &StoreLocation,
) -> Result<OpenStore> {
    let home = storage.file_home().await?;
    let state = state_of(
        &location.root,
        location.is_default,
        home.store_id.as_deref(),
    );
    match state {
        StoreState::Ready => {}
        StoreState::NotCreated if location.is_default => {
            match std::fs::create_dir(&location.root) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
            adopt(storage, &location.root, false, None).await?;
        }
        state => return Err(unavailable(&location.root, state)),
    }
    let id = storage
        .file_home()
        .await?
        .store_id
        .ok_or_else(|| unavailable(&location.root, StoreState::NotThisStore))?;
    OpenStore::open(&location.root, &id)
}

/// Opens the store to read: it must carry this library's marker. Nothing is made or written.
pub(crate) async fn open_for_read(
    storage: &Storage,
    location: &StoreLocation,
) -> Result<OpenStore> {
    let id = storage
        .file_home()
        .await?
        .store_id
        .ok_or_else(|| unavailable(&location.root, location.state))?;
    OpenStore::open(&location.root, &id)
}

/// The bytes of a recorded file this device holds, opened through the store's folders: a regular
/// file at its recorded path, of the recorded size, not being moved and not found damaged.
pub(crate) fn open_recorded(store: &OpenStore, file: &StoreFile) -> Option<std::fs::File> {
    let place = file
        .place
        .as_ref()
        .filter(|p| p.pending_path.is_none() && p.damaged_at.is_none())?;
    let (dir, name, stat) = store.file_at(&place.rel_path)?;
    if stat.len as i64 != file.size {
        return None;
    }
    let opened = dir.open_read(&name).ok()?;
    let meta = opened.metadata().ok()?;
    (meta.is_file() && meta.len() as i64 == file.size).then_some(opened)
}

/// Puts a file that was checked whole, `partial` in `.incoming/`, in the store as `file`'s copy,
/// by the rules an add follows: at the path its book plans, or in [`BOOKLESS`] for a record of no
/// book, never over another file. The arrival
/// is recorded before the rename, so a stop between the two is finished by [`reconcile`]. A file
/// of other bytes at the record's earlier path is left there and recorded as left behind.
/// Returns false, placing nothing, when this device already holds the record's bytes at its
/// recorded path.
pub(crate) async fn place_download(
    storage: &Storage,
    store: &OpenStore,
    file: &StoreFile,
    partial: &str,
) -> Result<bool> {
    let book = match file.book_id {
        Some(id) => Some(
            storage
                .get_book(id)
                .await?
                .ok_or_else(|| EngineError::NotFound(format!("book id {id}")))?,
        ),
        None => None,
    };
    let incoming = store.incoming(false)?;
    store.check_still_there()?;
    let current = file
        .place
        .as_ref()
        .filter(|p| p.pending_path.is_none())
        .map(|p| p.rel_path.clone());
    let there = current
        .as_deref()
        .and_then(|c| store.file_at(c))
        .and_then(|(dir, name, _)| dir.hash(&name).ok());
    if there.as_ref().is_some_and(|(sha, _)| *sha == file.sha256) {
        return Ok(false);
    }
    let occupied = current
        .as_deref()
        .and_then(|c| store.parent_of(c, false).ok())
        .is_some_and(|(dir, name)| dir.stat(name).ok().flatten().is_some());
    let tmp_rel = format!("{INCOMING}/{partial}");
    let keep = current.as_deref().filter(|_| !occupied);
    for _ in 0..3 {
        let dest = match &book {
            Some(book) => {
                planned_path(
                    storage,
                    &store.root,
                    book,
                    Some(file.id),
                    keep,
                    &file.sha256,
                    &file.format,
                )
                .await?
            }
            None => bookless_path(storage, &store.root, file, keep).await?,
        };
        let recorded = storage
            .replace_store_place(
                file.id,
                &Arrival {
                    rel_path: &tmp_rel,
                    pending_path: &dest,
                    copied_from: None,
                },
            )
            .await;
        match recorded {
            Ok(()) => {}
            Err(EngineError::Db(sqlx::Error::Database(db))) if db.is_unique_violation() => {
                continue;
            }
            Err(e) => return Err(e),
        }
        if let (Some(left), Some((sha, size))) = (current.as_deref(), there.as_ref()) {
            storage
                .record_left_behind(&file.format, sha, *size, left)
                .await?;
        }
        let placed = store
            .check_still_there()
            .and_then(|()| place_into(store, &incoming, partial, &dest));
        if let Err(e) = placed {
            storage
                .delete_store_arrival(file.id, &tmp_rel, &dest)
                .await?;
            return Err(e);
        }
        storage.finish_store_move(file.id).await?;
        return Ok(true);
    }
    Err(EngineError::InvalidInput(format!(
        "no free name in the book store for stored file id {}",
        file.id
    )))
}

/// The folder a file of no book is put in when it arrives on this device.
pub const BOOKLESS: &str = "Files of no book";

/// Where a file of no book goes: [`BOOKLESS`], named by the first sixteen digits of its hash,
/// or by the whole hash where that is taken. A file already at one of these keeps its place.
async fn bookless_path(
    storage: &Storage,
    root: &Path,
    file: &StoreFile,
    current: Option<&str>,
) -> Result<String> {
    let name = |stem: &str| {
        if file.format.is_empty() {
            format!("{BOOKLESS}/{stem}")
        } else {
            format!("{BOOKLESS}/{stem}.{}", file.format)
        }
    };
    let short = &file.sha256[..file.sha256.len().min(16)];
    for rel in [name(short), name(&file.sha256)] {
        if current == Some(rel.as_str()) {
            return Ok(rel);
        }
        let taken = storage
            .store_path_taken(&store_path::key(&rel), Some(file.id))
            .await?
            || store_path::resolve(root, &rel)
                .map_or(true, |path| std::fs::symlink_metadata(path).is_ok());
        if !taken {
            return Ok(rel);
        }
    }
    Err(EngineError::InvalidInput(format!(
        "no free name in the book store for stored file id {}",
        file.id
    )))
}

/// Gives `to` a copy of the bytes `from` holds on this device, copied while hashing and placed
/// only if they are `to`'s bytes, which are `from`'s own: other bytes mark `from` damaged. Returns
/// whether `to` holds its file now.
pub(crate) async fn copy_held(
    storage: &Storage,
    location: &StoreLocation,
    from: &StoreFile,
    to: &StoreFile,
) -> Result<bool> {
    let store = open_for_write(storage, location).await?;
    let Some(source) = open_recorded(&store, from) else {
        return Ok(false);
    };
    let (incoming, name, held) = new_temp(&store)?;
    let temp_id = held_id(&incoming, &name);
    let copied = tokio::task::spawn_blocking(move || copy_from(source, held))
        .await
        .map_err(|e| EngineError::Other(format!("copy task: {e}")))?;
    let held_now = match copied {
        Ok((held, sha256, size)) if sha256 == to.sha256 && size == to.size => {
            let placed = place_download(storage, &store, to, &name).await;
            drop(held);
            placed.map(|_| true)
        }
        Ok((held, _, _)) => {
            drop(held);
            storage
                .set_store_verified(from.id, now_unix(), true)
                .await
                .map(|()| false)
        }
        Err(e) => Err(e),
    };
    if let Some(id) = temp_id {
        store_fs::remove_listed(&incoming, &name, id).ok();
    }
    store.dir.remove_dir(INCOMING).ok();
    held_now
}

/// Deletes this device's copy of a recorded file and forgets where it was. Only the regular file
/// at its recorded path whose bytes are the record's is deleted; anything else there is left, and
/// the call fails.
pub(crate) async fn drop_copy(
    storage: &Storage,
    location: &StoreLocation,
    file: &StoreFile,
) -> Result<()> {
    let rel = file
        .place
        .as_ref()
        .filter(|p| p.pending_path.is_none())
        .map(|p| p.rel_path.clone())
        .ok_or_else(|| EngineError::FileKept {
            reason: FileKept::NotHere,
            message: format!("this device does not hold stored file id {}", file.id),
        })?;
    let store = open_for_write(storage, location).await?;
    let (dir, name, stat) = store.file_at(&rel).ok_or_else(|| EngineError::FileKept {
        reason: FileKept::Gone,
        message: format!(
            "{} is not in the book store",
            store.root.join(&rel).display()
        ),
    })?;
    let (sha256, size) = (file.sha256.clone(), file.size);
    let (dir, name, ours) = tokio::task::spawn_blocking(move || {
        let ours = dir
            .hash(&name)
            .is_ok_and(|(sha, len)| sha == sha256 && len == size);
        (dir, name, ours)
    })
    .await
    .map_err(|e| EngineError::Other(format!("hash task: {e}")))?;
    let refuse = || EngineError::FileKept {
        reason: FileKept::NotTheRecordedBytes,
        message: format!(
            "{} is not the recorded file; it is left as it is",
            store.root.join(&rel).display()
        ),
    };
    if !ours {
        return Err(refuse());
    }
    store.check_still_there()?;
    if !store_fs::remove_listed(&dir, &name, stat.id).map_err(|e| store.io(&rel, e))? {
        return Err(refuse());
    }
    dir.sync().ok();
    storage.delete_store_place(file.id).await?;
    remove_empty_folders(&store, &rel);
    Ok(())
}

/// What a folder is to this library, by its marker and the names in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    /// Marked with this library's id.
    Ours,
    /// Nothing in it but system files.
    Empty,
    /// Anything else: taking it needs the reader's word.
    NeedsTaking(AdoptRefusal),
}

/// The folder `root`, held open, as [`adopt`] and [`check`] both find it, with the marker it
/// holds ([`marker_of`]) and this library's store id. Nothing is written.
async fn standing(
    storage: &Storage,
    dir: &Dir,
    root: &Path,
    recorded: Option<&Path>,
) -> Result<(Standing, Option<Option<String>>, Option<String>)> {
    let names = dir.names()?;
    let ours = storage.file_home().await?.store_id;
    let theirs = marker_of(dir);
    let standing = match (&theirs, &ours) {
        (Some(Some(t)), Some(o)) if t == o => Standing::Ours,
        (Some(Some(_)), Some(_)) => Standing::NeedsTaking(AdoptRefusal::OtherLibrary),
        (Some(Some(_)), None) => Standing::NeedsTaking(AdoptRefusal::RecordsRestored),
        (Some(None), _) => Standing::NeedsTaking(AdoptRefusal::MarkerUnreadable),
        (None, _) if is_empty_folder(&names) => Standing::Empty,
        (None, _) if recorded.is_some_and(|r| r == root) => {
            Standing::NeedsTaking(AdoptRefusal::MarkerMissing)
        }
        (None, _) => Standing::NeedsTaking(AdoptRefusal::OtherFiles),
    };
    Ok((standing, theirs, ours))
}

/// What taking `root` would report, for a folder that needs taking for `reason`.
async fn taking(storage: &Storage, root: &Path, reason: AdoptRefusal) -> Result<Adoption> {
    let mut found = survey(storage, root).await?;
    found.other_library = reason == AdoptRefusal::OtherLibrary;
    Ok(found)
}

/// What choosing a folder as the store would do, found without writing anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StoreCheck {
    /// Why the folder needs the reader's word to become the store; `None` when it is taken as it
    /// is (this library's store already, or empty, when it gets the marker).
    pub needs_taking: Option<AdoptRefusal>,
    /// What taking it would report; set exactly when `needs_taking` is.
    pub adoption: Option<Adoption>,
}

/// Whether the marker can be written into `dir`, as [`adopt`] writes it: a file made in the folder
/// and renamed over whatever is named as the marker. Fails as that write would, before anything
/// is written.
fn can_mark(dir: &Dir, root: &Path) -> Result<()> {
    if !store_fs::can_create_in(root) {
        return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied).into());
    }
    if dir.stat(MARKER)?.is_some_and(|s| s.kind == Kind::Dir) {
        return Err(std::io::Error::from(std::io::ErrorKind::IsADirectory).into());
    }
    Ok(())
}

/// What [`adopt`] would do with `root`, by the same checks, writing nothing. A folder it would
/// write the marker into but could not fails as that write would; `marks_empty` says whether an
/// empty folder gets the marker without the reader's word.
pub(crate) async fn check(
    storage: &Storage,
    root: &Path,
    recorded: Option<&Path>,
    marks_empty: bool,
) -> Result<StoreCheck> {
    let dir = Dir::open_root(root)?;
    match standing(storage, &dir, root, recorded).await?.0 {
        Standing::Ours => Ok(StoreCheck::default()),
        Standing::Empty => {
            if marks_empty {
                can_mark(&dir, root)?;
            }
            Ok(StoreCheck::default())
        }
        Standing::NeedsTaking(reason) => {
            can_mark(&dir, root)?;
            Ok(StoreCheck {
                needs_taking: Some(reason),
                adoption: Some(taking(storage, root, reason).await?),
            })
        }
    }
}

/// Makes `root` this library's store. An empty folder (system files aside) gets the marker, and a
/// folder already marked with this library's id is taken as it is. Anything else needs `take`, the
/// reader's word: without it the call is refused and writes nothing, to the folder or the
/// database. With it the folder is checked against the records, then marked as this library's.
/// `recorded` is the store's folder as the records have it, to tell a lost marker from a stranger.
pub(crate) async fn adopt(
    storage: &Storage,
    root: &Path,
    take: bool,
    recorded: Option<&Path>,
) -> Result<Option<Adoption>> {
    let dir = Dir::open_root(root)?;
    let (standing, theirs, ours) = standing(storage, &dir, root, recorded).await?;
    let refusal = match standing {
        Standing::Ours => return Ok(None),
        Standing::Empty => None,
        Standing::NeedsTaking(reason) => Some(reason),
    };
    if let Some(reason) = refusal
        && !take
    {
        return Err(EngineError::StoreNeedsAdopting {
            root: root.to_path_buf(),
            reason,
        });
    }
    can_mark(&dir, root)?;
    let found = match refusal {
        Some(reason) => Some(taking(storage, root, reason).await?),
        None => None,
    };
    let id = match (theirs.flatten(), ours) {
        (Some(t), None) => {
            storage.set_store_id(&t).await?;
            return Ok(found);
        }
        (_, Some(o)) => o,
        (_, None) => {
            let mut bytes = [0u8; 16];
            getrandom::fill(&mut bytes)
                .map_err(|e| EngineError::Other(format!("no randomness for a store id: {e}")))?;
            bytes.iter().map(|b| format!("{b:02x}")).collect()
        }
    };
    use std::io::Write;
    let part = format!("{MARKER}.{}.part", std::process::id());
    let mut marker = dir.create_new(&part)?;
    let written = marker
        .write_all(id.as_bytes())
        .and_then(|()| marker.sync_all())
        .and_then(|()| dir.rename(&part, &dir, MARKER));
    if let Err(e) = written {
        if let Ok(Some(stat)) = dir.stat(&part) {
            store_fs::remove_listed(&dir, &part, stat.id).ok();
        }
        return Err(e.into());
    }
    dir.sync()?;
    storage.set_store_id(&id).await?;
    Ok(found)
}

/// The records against what is in `root`, by name and size only.
async fn survey(storage: &Storage, root: &Path) -> Result<Adoption> {
    let mut found = Adoption::default();
    let mut known = std::collections::HashSet::new();
    for file in storage.placed_store_files().await? {
        let Some(place) = &file.place else { continue };
        known.insert(store_path::key(&place.rel_path));
        let here = store_path::resolve(root, &place.rel_path)
            .ok()
            .and_then(|p| std::fs::symlink_metadata(p).ok())
            .is_some_and(|m| m.is_file() && m.len() as i64 == file.size);
        if here {
            found.present += 1;
        } else {
            found.missing += 1;
        }
    }
    let mut stack = vec![(root.to_path_buf(), String::new())];
    let mut seen = 0usize;
    while let Some((dir, rel)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > ADOPT_WALK_MAX {
                return Ok(found);
            }
            let Ok(name) = entry.file_name().into_string() else {
                found.unknown += 1;
                continue;
            };
            if rel.is_empty() && (name == MARKER || name == INCOMING) {
                continue;
            }
            if SYSTEM_FILES.contains(&name.as_str()) {
                continue;
            }
            let child = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            match entry.file_type() {
                Ok(t) if t.is_dir() => stack.push((entry.path(), child)),
                Ok(t) if t.is_file() => {
                    if !known.contains(&store_path::key(&child)) {
                        found.unknown += 1;
                    }
                }
                _ => found.unknown += 1,
            }
        }
    }
    Ok(found)
}

/// A temp file in `.incoming/`, created exclusively and locked while it is written.
fn new_temp(store: &OpenStore) -> Result<(Dir, String, store_fs::Held)> {
    let mut last = None;
    for _ in 0..3 {
        let incoming = store
            .dir
            .sub(INCOMING, true)
            .map_err(|e| store.io(INCOMING, e))?;
        let mut nonce = [0u8; 4];
        getrandom::fill(&mut nonce).ok();
        let name = format!(
            "{}{}-{}-{:02x}{:02x}{:02x}{:02x}.part",
            temp_prefix(&store.id),
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed),
            nonce[0],
            nonce[1],
            nonce[2],
            nonce[3]
        );
        match incoming.create_new(&name) {
            Ok(file) => {
                incoming.sync().ok();
                return Ok((incoming, name, store_fs::hold(file)));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => last = Some(e),
            Err(e) => return Err(store.io(&name, e)),
        }
    }
    Err(store.io(
        INCOMING,
        last.unwrap_or_else(|| std::io::Error::other("no temp file")),
    ))
}

fn copy_into(src: &Path, held: store_fs::Held) -> Result<(store_fs::Held, String, i64)> {
    copy_from(std::fs::File::open(src)?, held)
}

fn copy_from(
    mut reader: std::fs::File,
    mut held: store_fs::Held,
) -> Result<(store_fs::Held, String, i64)> {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Write};
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut size: i64 = 0;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        held.file().write_all(&buf[..n])?;
        size += n as i64;
    }
    held.file().sync_all()?;
    let hex = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok((held, hex, size))
}

/// A book's file in the store: copied from `src` while hashing, then put at its readable path.
pub(crate) async fn add(
    storage: &Storage,
    location: &StoreLocation,
    book_id: i64,
    src: &Path,
    copied_from: Option<&str>,
) -> Result<(AddOutcome, i64)> {
    let book = storage
        .get_book(book_id)
        .await?
        .ok_or_else(|| EngineError::NotFound(format!("book id {book_id}")))?;
    if !src.is_file() {
        return Err(EngineError::InvalidInput(format!(
            "{} is not a file",
            src.display()
        )));
    }
    let store = open_for_write(storage, location).await?;
    let format = files::format_of(src);
    let (incoming, name, held) = new_temp(&store)?;
    let temp_id = held_id(&incoming, &name);
    let source = src.to_path_buf();
    let copied = tokio::task::spawn_blocking(move || copy_into(&source, held))
        .await
        .map_err(|e| EngineError::Other(format!("copy task: {e}")));
    let result = match copied {
        Ok(Ok((held, sha256, size))) => {
            let original_name = src.file_name().map(|n| n.to_string_lossy().into_owned());
            let arriving = Arriving {
                book: &book,
                incoming: &incoming,
                name: &name,
                format: &format,
                sha256: &sha256,
                size,
                original_name: original_name.as_deref(),
                copied_from,
            };
            let placed = place_new(storage, &store, &arriving).await;
            drop(held);
            placed
        }
        Ok(Err(e)) | Err(e) => Err(e),
    };
    if let Some(id) = temp_id {
        store_fs::remove_listed(&incoming, &name, id).ok();
    }
    store.dir.remove_dir(INCOMING).ok();
    result
}

fn held_id(dir: &Dir, name: &str) -> Option<store_fs::FileId> {
    dir.stat(name).ok().flatten().map(|s| s.id)
}

struct Arriving<'a> {
    book: &'a Book,
    incoming: &'a Dir,
    name: &'a str,
    format: &'a str,
    sha256: &'a str,
    size: i64,
    original_name: Option<&'a str>,
    copied_from: Option<&'a str>,
}

async fn place_new(
    storage: &Storage,
    store: &OpenStore,
    a: &Arriving<'_>,
) -> Result<(AddOutcome, i64)> {
    let book_id = a.book.id.unwrap_or_default();
    store.check_still_there()?;
    if let Some(existing) = storage.store_file_for(book_id, a.sha256).await? {
        let current = existing
            .place
            .as_ref()
            .filter(|p| p.pending_path.is_none())
            .map(|p| p.rel_path.clone());
        let at_current = current.as_deref().and_then(|c| store.file_at(c));
        let there = at_current
            .as_ref()
            .and_then(|(dir, name, _)| dir.hash(name).ok());
        if there.as_ref().is_some_and(|(sha, _)| sha == a.sha256) {
            if existing
                .place
                .as_ref()
                .is_some_and(|p| p.damaged_at.is_some())
            {
                storage
                    .set_store_verified(existing.id, now_unix(), false)
                    .await?;
            }
            return Ok((AddOutcome::AlreadyHeld, existing.id));
        }
        let occupied = current
            .as_deref()
            .and_then(|c| store.parent_of(c, false).ok())
            .is_some_and(|(dir, name)| dir.stat(name).ok().flatten().is_some());
        let dest = planned_path(
            storage,
            &store.root,
            a.book,
            Some(existing.id),
            current.as_deref().filter(|_| !occupied),
            a.sha256,
            a.format,
        )
        .await?;
        place_into(store, a.incoming, a.name, &dest)?;
        storage
            .set_store_place(existing.id, &dest, a.copied_from)
            .await?;
        if let (Some(left), Some((sha, size))) = (current, there) {
            storage
                .record_left_behind(&existing.format, &sha, size, &left)
                .await?;
        }
        return Ok((AddOutcome::Restored, existing.id));
    }
    let tmp_rel = format!("{INCOMING}/{}", a.name);
    for _ in 0..3 {
        let dest =
            planned_path(storage, &store.root, a.book, None, None, a.sha256, a.format).await?;
        let inserted = storage
            .insert_store_file(
                &NewStoreFile {
                    book_id,
                    format: a.format,
                    sha256: a.sha256,
                    size: a.size,
                    original_name: a.original_name,
                },
                &Arrival {
                    rel_path: &tmp_rel,
                    pending_path: &dest,
                    copied_from: a.copied_from,
                },
            )
            .await;
        let id = match inserted {
            Ok(id) => id,
            Err(EngineError::Db(sqlx::Error::Database(db))) if db.is_unique_violation() => {
                if let Some(existing) = storage.store_file_for(book_id, a.sha256).await? {
                    return Ok((AddOutcome::AlreadyHeld, existing.id));
                }
                continue;
            }
            Err(e) => return Err(e),
        };
        let placed = store
            .check_still_there()
            .and_then(|()| place_into(store, a.incoming, a.name, &dest));
        if let Err(e) = placed {
            storage.delete_store_file(id).await?;
            return Err(e);
        }
        storage.finish_store_move(id).await?;
        return Ok((AddOutcome::Added, id));
    }
    Err(EngineError::InvalidInput(format!(
        "no free name in the book store for book id {book_id}"
    )))
}

fn on_disk(root: &Path, file: &StoreFile) -> bool {
    file.place
        .as_ref()
        .and_then(|p| store_path::resolve(root, &p.rel_path).ok())
        .and_then(|p| std::fs::symlink_metadata(p).ok())
        .is_some_and(|m| m.is_file() && m.len() as i64 == file.size)
}

/// Renames `from_name` in `from` to `to` (relative to the store), making its folders. Refused when
/// anything is at `to`, unless it is the same file (a change of case on a disk that ignores case):
/// a book's file never replaces another.
fn place_into(store: &OpenStore, from: &Dir, from_name: &str, to: &str) -> Result<()> {
    let (dest, name) = store.parent_of(to, true)?;
    let source = from.stat(from_name).map_err(|e| store.io(to, e))?;
    match dest.stat(name).map_err(|e| store.io(to, e))? {
        None => {}
        Some(s) if source.is_some_and(|src| src.id == s.id && s.id != (0, 0)) => {}
        Some(_) => {
            return Err(EngineError::InvalidInput(format!(
                "{} is already taken in the book store",
                store.root.join(to).display()
            )));
        }
    }
    store.check_still_there()?;
    from.rename(from_name, &dest, name)
        .map_err(|e| store.io(to, e))?;
    dest.sync().ok();
    from.sync().ok();
    Ok(())
}

/// Moves a recorded file from `from` to `to`, both relative to the store.
fn move_within(store: &OpenStore, from: &str, to: &str) -> Result<()> {
    let (dir, name) = store.parent_of(from, false)?;
    place_into(store, &dir, name, to)?;
    remove_empty_folders(store, from);
    Ok(())
}

/// The folders `rel_path` sat in, from the deepest, while each is empty. Never the store itself
/// nor `.incoming`.
fn remove_empty_folders(store: &OpenStore, rel_path: &str) {
    let parts: Vec<&str> = rel_path.split('/').collect();
    for depth in (1..parts.len()).rev() {
        let folder = parts[..depth].join("/");
        if folder == INCOMING {
            break;
        }
        let parent = parts[..depth - 1].join("/");
        let Ok(dir) = store.dir.walk(&parent, false) else {
            break;
        };
        if dir.remove_dir(parts[depth - 1]).is_err() {
            break;
        }
    }
}

/// Moves a recorded file to `to`, recording the move before and confirming it after. A failed
/// move clears the pending path and leaves the file where it is recorded.
async fn recorded_move(
    storage: &Storage,
    store: &OpenStore,
    file_id: i64,
    from: &str,
    to: &str,
) -> Result<()> {
    storage.set_store_pending(file_id, Some(to)).await?;
    if let Err(e) = move_within(store, from, to) {
        storage.set_store_pending(file_id, None).await?;
        return Err(e);
    }
    storage.finish_store_move(file_id).await
}

/// Where a file of `book` belongs: the book's folder, then its file name, each the first of a plain
/// and a suffixed name that nothing else holds. The folder suffix is the book's id, the file's the
/// first eight of its hash, so a name never depends on which book or file came first. A file
/// already at one of the candidates that it may keep stays there.
pub(crate) async fn planned_path(
    storage: &Storage,
    root: &Path,
    book: &Book,
    file_id: Option<i64>,
    current: Option<&str>,
    sha256: &str,
    format: &str,
) -> Result<String> {
    let book_id = book
        .id
        .ok_or_else(|| EngineError::Other("a stored book has an id".into()))?;
    let title = book.title.as_deref();
    let folders = [
        store_path::book_folder(&book.authors, title, ""),
        store_path::book_folder(&book.authors, title, &format!(" ({book_id})")),
    ];
    let current_folder = current.and_then(|c| c.rsplit_once('/')).map(|(d, _)| d);
    let mut free_folders = Vec::new();
    for folder in &folders {
        if !storage
            .store_folder_taken(&store_path::key(folder), book_id)
            .await?
        {
            free_folders.push(folder.clone());
        }
    }
    let folder = current_folder
        .and_then(|cf| free_folders.iter().find(|f| f.as_str() == cf))
        .or_else(|| free_folders.first())
        .cloned()
        .ok_or_else(|| {
            EngineError::InvalidInput(format!(
                "no free folder in the book store for book id {book_id}"
            ))
        })?;

    let short = &sha256[..sha256.len().min(8)];
    let names = [
        store_path::file_name(title, "", format),
        store_path::file_name(title, &format!(" ({short})"), format),
    ];
    let mut first_free = None;
    for name in &names {
        let rel = format!("{folder}/{name}");
        if storage
            .store_path_taken(&store_path::key(&rel), file_id)
            .await?
        {
            continue;
        }
        let mine = current.is_some_and(|c| store_path::key(c) == store_path::key(&rel));
        if !mine
            && store_path::resolve(root, &rel)
                .map_or(true, |path| std::fs::symlink_metadata(path).is_ok())
        {
            continue;
        }
        if current == Some(rel.as_str()) {
            return Ok(rel);
        }
        first_free.get_or_insert(rel);
    }
    first_free.ok_or_else(|| {
        EngineError::InvalidInput(format!(
            "no free name in the book store for book id {book_id} in {folder}"
        ))
    })
}

/// Moves a book's files to where its title and authors put them. Files not here or mid-move are
/// left to [`reconcile`].
pub(crate) async fn relocate(
    storage: &Storage,
    location: &StoreLocation,
    book_id: i64,
    dry_run: bool,
) -> Result<Vec<StoreMove>> {
    let Some(book) = storage.get_book(book_id).await? else {
        return Ok(Vec::new());
    };
    let root = &location.root;
    let mut store = None;
    let mut moves = Vec::new();
    for file in storage.store_files_for_book(book_id).await? {
        let Some(place) = &file.place else { continue };
        if place.pending_path.is_some() {
            continue;
        }
        let from = if on_disk(root, &file) {
            place.rel_path.clone()
        } else {
            match spelled_on_disk(root, &place.rel_path, file.size, &file.sha256) {
                Some(found) => found,
                None => continue,
            }
        };
        let to = planned_path(
            storage,
            root,
            &book,
            Some(file.id),
            Some(&place.rel_path),
            &file.sha256,
            &file.format,
        )
        .await?;
        if to == from {
            continue;
        }
        let outcome = if dry_run {
            MoveOutcome::WouldMove
        } else {
            if store.is_none() {
                store = Some(open_for_write(storage, location).await?);
            }
            let open = store.as_ref().expect("opened above");
            match recorded_move(storage, open, file.id, &from, &to).await {
                Ok(()) => MoveOutcome::Moved,
                Err(e) => MoveOutcome::Failed(e.to_string()),
            }
        };
        moves.push(StoreMove {
            file_id: file.id,
            book_id,
            from,
            to,
            outcome,
        });
    }
    Ok(moves)
}

/// Where `rel_path` is on disk when the disk spells its names differently: the same names by
/// [`store_path::key`], and a regular file of `size` and `sha256`. A store folder whose case changed only on a
/// disk that ignores case keeps its old case there; moved to a disk that heeds case, its files are
/// found again this way, and tidying moves them to the recorded spelling.
fn spelled_on_disk(root: &Path, rel_path: &str, size: i64, sha256: &str) -> Option<String> {
    if !store_path::is_plain(rel_path) {
        return None;
    }
    let mut dir = root.to_path_buf();
    let mut found = Vec::new();
    for part in rel_path.split('/') {
        let names: Vec<String> = std::fs::read_dir(&dir)
            .ok()?
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        let name = if names.iter().any(|n| n == part) {
            part.to_string()
        } else {
            let key = store_path::key(part);
            let mut alike = names.into_iter().filter(|n| store_path::key(n) == key);
            let one = alike.next()?;
            if alike.next().is_some() {
                return None;
            }
            one
        };
        dir.push(&name);
        found.push(name);
    }
    let meta = std::fs::symlink_metadata(&dir).ok()?;
    let ours = meta.is_file()
        && meta.len() as i64 == size
        && files::sha256_of(&dir).is_ok_and(|sha| sha == sha256);
    ours.then(|| found.join("/"))
}

/// Finishes what an interrupted add or move left. A file at its pending path whose hash is the
/// record's is recorded there; a file still at its old path whose hash is the record's is moved
/// on; anything else is left as recorded (a file at both paths clears the pending one). Then
/// removes temp files that no record names, no process holds, and that have been still for
/// [`STRAY_AFTER`], and `.incoming` once it is empty. Does nothing, and writes nothing, when no
/// move was left and there is no `.incoming`, or when the folder is not this library's store.
pub(crate) async fn reconcile(storage: &Storage, location: &StoreLocation) -> Result<()> {
    let root = &location.root;
    let moving = storage.moving_store_files().await?;
    if moving.is_empty() && std::fs::symlink_metadata(root.join(INCOMING)).is_err() {
        return Ok(());
    }
    let home = storage.file_home().await?;
    let Some(id) = home.store_id else {
        return Ok(());
    };
    if state_of(root, location.is_default, Some(&id)) != StoreState::Ready {
        return Ok(());
    }
    let store = OpenStore::open(root, &id)?;
    for file in moving {
        let Some(place) = &file.place else { continue };
        let Some(pending) = place.pending_path.as_deref() else {
            continue;
        };
        if !store_path::is_plain(&place.rel_path) || !store_path::is_plain(pending) {
            continue;
        }
        let ours = |at: &(Dir, String, store_fs::Stat)| {
            at.2.len as i64 == file.size
                && at.0.hash(&at.1).is_ok_and(|(sha, _)| sha == file.sha256)
        };
        match (store.file_at(&place.rel_path), store.file_at(pending)) {
            (None, Some(new)) if ours(&new) => {
                storage.finish_store_move(file.id).await?;
                remove_empty_folders(&store, &place.rel_path);
            }
            (Some(old), None) if ours(&old) => {
                if let Err(e) = move_within(&store, &place.rel_path, pending) {
                    tracing::warn!(file_id = file.id, error = %e, "could not finish a move in the book store");
                } else {
                    storage.finish_store_move(file.id).await?;
                }
            }
            (Some(old), Some(new)) if old.2.id == new.2.id && old.2.id != (0, 0) => {
                storage.finish_store_move(file.id).await?;
            }
            (Some(_), Some(_)) => storage.set_store_pending(file.id, None).await?,
            _ => {}
        }
    }
    sweep(storage, &store).await;
    Ok(())
}

async fn sweep(storage: &Storage, store: &OpenStore) {
    let Ok(incoming) = store.dir.sub(INCOMING, false) else {
        return;
    };
    let ours = temp_prefix(&store.id);
    for name in incoming.names().unwrap_or_default() {
        let after = if name.ends_with(".part") {
            STRAY_AFTER
        } else if name.ends_with(FETCH_SUFFIX) {
            FETCH_STRAY_AFTER
        } else {
            continue;
        };
        if !name.starts_with(&ours) {
            continue;
        }
        let Ok(Some(stat)) = incoming.stat(&name) else {
            continue;
        };
        let still = stat
            .modified
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age >= after);
        if stat.kind != Kind::File || !still {
            continue;
        }
        let rel = format!("{INCOMING}/{name}");
        let recorded = storage
            .store_path_taken(&store_path::key(&rel), None)
            .await
            .unwrap_or(true);
        if !recorded {
            store_fs::remove_listed(&incoming, &name, stat.id).ok();
        }
    }
    store.dir.remove_dir(INCOMING).ok();
}

/// What this device has of `file`, by metadata only.
pub(crate) fn presence(root: &Path, state: StoreState, file: &StoreFile) -> Presence {
    let Some(place) = &file.place else {
        return Presence::NotHere;
    };
    if !readable_state(state) {
        return Presence::Unavailable;
    }
    let Ok(path) = store_path::resolve(root, &place.rel_path) else {
        return Presence::Refused;
    };
    if place.pending_path.is_some() {
        return Presence::Moving;
    }
    match std::fs::symlink_metadata(&path) {
        Ok(m) if m.is_file() => {
            if place.damaged_at.is_some() {
                Presence::Damaged
            } else if m.len() as i64 != file.size {
                Presence::Differs
            } else {
                Presence::Present
            }
        }
        _ => Presence::Missing,
    }
}

/// `file` as a listing shows it. `planned` is only worked out for a file that is here.
pub(crate) async fn describe(
    storage: &Storage,
    root: &Path,
    state: StoreState,
    file: StoreFile,
) -> Result<StoredFile> {
    let presence = presence(root, state, &file);
    describe_as(storage, root, file, presence).await
}

/// `file` as a listing shows it, with the presence already found for it.
pub(crate) async fn describe_as(
    storage: &Storage,
    root: &Path,
    file: StoreFile,
    presence: Presence,
) -> Result<StoredFile> {
    let book = match file.book_id {
        Some(id) => storage.get_book(id).await?,
        None => None,
    };
    let rel_path = file.place.as_ref().map(|p| p.rel_path.clone());
    let path = rel_path
        .as_deref()
        .and_then(|r| store_path::resolve(root, r).ok());
    let planned_path = match (&rel_path, &book, presence) {
        (Some(rel), Some(book), Presence::Present | Presence::Damaged | Presence::Differs) => {
            let planned = planned_path(
                storage,
                root,
                book,
                Some(file.id),
                Some(rel),
                &file.sha256,
                &file.format,
            )
            .await
            .ok();
            planned.filter(|p| p != rel)
        }
        _ => None,
    };
    Ok(StoredFile {
        id: file.id,
        book_id: file.book_id,
        book_title: book.and_then(|b| b.title),
        format: file.format,
        sha256: file.sha256,
        size: file.size,
        original_name: file.original_name,
        added_at: file.added_at,
        unreferenced_since: file.unreferenced_since,
        rel_path,
        path,
        presence,
        verified_at: file.place.as_ref().and_then(|p| p.verified_at),
        damaged_at: file.place.as_ref().and_then(|p| p.damaged_at),
        planned_path,
    })
}

/// Hashes each file this device holds and records whether it still matches. Files it cannot
/// reach are left as they were.
pub(crate) async fn verify(
    storage: &Storage,
    root: &Path,
    state: StoreState,
    files: Vec<StoreFile>,
) -> Result<()> {
    if !readable_state(state) {
        return Ok(());
    }
    for file in files {
        if !matches!(
            presence(root, state, &file),
            Presence::Present | Presence::Damaged | Presence::Differs
        ) {
            continue;
        }
        let Some(path) = file
            .place
            .as_ref()
            .and_then(|p| store_path::resolve(root, &p.rel_path).ok())
        else {
            continue;
        };
        let hashed = tokio::task::spawn_blocking(move || {
            let size = std::fs::metadata(&path)?.len() as i64;
            Ok::<_, EngineError>((files::sha256_of(&path)?, size))
        })
        .await
        .map_err(|e| EngineError::Other(format!("hash task: {e}")))?;
        match hashed {
            Ok((sha, size)) => {
                let damaged = sha != file.sha256 || size != file.size;
                storage
                    .set_store_verified(file.id, now_unix(), damaged)
                    .await?;
            }
            Err(e) => {
                tracing::warn!(file_id = file.id, error = %e, "could not read a file in the book store");
            }
        }
    }
    Ok(())
}

/// The one copy of calibre's files into the store, owed since Bookmole became the home. Resumes
/// where a stopped run left off, and is done only once every file is copied: a file calibre's
/// folder does not have now, or that no calibre import has recorded, keeps it owed. Once done it
/// copies nothing: calibre is not followed. A dry run while calibre is the home lists what making
/// Bookmole the home would copy.
pub(crate) async fn copy_from_calibre(
    storage: &Storage,
    location: &StoreLocation,
    dry_run: bool,
) -> Result<CalibreCopyReport> {
    let home = storage.file_home().await?;
    let is_home = home.home == FileHome::Bookmole;
    if !is_home && !dry_run {
        return Err(EngineError::InvalidInput(
            "calibre is this library's home of files; make Bookmole the home first".into(),
        ));
    }
    let mut report = CalibreCopyReport {
        dry_run,
        owed_since: home.calibre_copy_owed_since.filter(|_| is_home),
        done_at: home.calibre_copy_done_at.filter(|_| is_home),
        entries: Vec::new(),
        total_files: 0,
        total_bytes: Some(0),
    };
    if report.done_at.is_some() {
        return Ok(report);
    }
    report.entries = copy_calibre_files(storage, location, dry_run, None).await?;
    (report.total_files, report.total_bytes) = copy_totals(&report.entries);
    let complete = report.entries.iter().all(|e| {
        matches!(
            e.outcome,
            CalibreCopyOutcome::Copied | CalibreCopyOutcome::AlreadyHeld
        )
    });
    if !dry_run && complete {
        let at = now_unix();
        storage.set_calibre_copy_done(at).await?;
        report.done_at = Some(at);
    }
    Ok(report)
}

/// Copies into the store the calibre files of `books` (all books when `None`) that it does not
/// hold yet. The store's folder is opened again for each file, so one that goes away part-way
/// stops the run with what was copied kept.
pub(crate) async fn copy_calibre_files(
    storage: &Storage,
    location: &StoreLocation,
    dry_run: bool,
    books: Option<&[i64]>,
) -> Result<Vec<CalibreCopyEntry>> {
    let wanted = |id: i64| books.is_none_or(|b| b.contains(&id));
    if !dry_run {
        let home = storage.file_home().await?;
        let state = state_of(
            &location.root,
            location.is_default,
            home.store_id.as_deref(),
        );
        if !matches!(state, StoreState::Ready | StoreState::NotCreated) {
            return Err(unavailable(&location.root, state));
        }
    }
    let root = &location.root;
    let (files, bare) = storage.calibre_files().await?;
    let mut entries = Vec::new();
    for row in files.into_iter().filter(|r| wanted(r.book_id)) {
        let source = PathBuf::from(&row.path);
        let size = std::fs::metadata(&source)
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len() as i64);
        let held = storage
            .store_file_copied_from(row.book_id, &row.path)
            .await?
            .is_some_and(|f| on_disk(root, &f));
        let outcome = if held {
            CalibreCopyOutcome::AlreadyHeld
        } else if size.is_none() {
            CalibreCopyOutcome::SourceMissing
        } else if dry_run {
            CalibreCopyOutcome::WouldCopy
        } else {
            match add(storage, location, row.book_id, &source, Some(&row.path)).await {
                Ok((AddOutcome::AlreadyHeld, _)) => CalibreCopyOutcome::AlreadyHeld,
                Ok(_) => CalibreCopyOutcome::Copied,
                Err(e @ EngineError::StoreUnavailable { .. }) => return Err(e),
                Err(e) => CalibreCopyOutcome::Failed(e.to_string()),
            }
        };
        entries.push(CalibreCopyEntry {
            book_id: row.book_id,
            calibre_uuid: row.uuid.clone(),
            format: Some(row.format.clone()),
            source: Some(source),
            size,
            outcome,
        });
    }
    for (book_id, uuid) in bare.into_iter().filter(|(b, _)| wanted(*b)) {
        entries.push(CalibreCopyEntry {
            book_id,
            calibre_uuid: uuid,
            format: None,
            source: None,
            size: None,
            outcome: CalibreCopyOutcome::NotRecorded,
        });
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0123456789abcdef0123456789abcdef";

    fn location(root: &Path) -> StoreLocation {
        StoreLocation {
            root: root.to_path_buf(),
            is_default: false,
            state: StoreState::Ready,
            cloud: None,
            adoption: None,
        }
    }

    fn mark(root: &Path) {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join(MARKER), ID).unwrap();
    }

    #[test]
    fn a_missing_chosen_folder_is_missing_and_the_default_is_not_created_yet() {
        let tmp = tempfile::tempdir().unwrap();
        let books = tmp.path().join("books");
        assert_eq!(state_of(&books, true, None), StoreState::NotCreated);
        assert_eq!(
            state_of(&books, true, Some(ID)),
            StoreState::Missing,
            "a default folder the library made and lost is away, not to be made again"
        );
        assert_eq!(state_of(&books, false, Some(ID)), StoreState::Missing);
        assert_eq!(
            state_of(&tmp.path().join("no/such/drive"), true, None),
            StoreState::Missing
        );
        std::fs::write(&books, b"").unwrap();
        assert_eq!(state_of(&books, false, Some(ID)), StoreState::NotAFolder);
    }

    #[test]
    fn a_folder_without_this_librarys_marker_is_not_its_store() {
        let tmp = tempfile::tempdir().unwrap();
        let mount = tmp.path().join("media/Books");
        std::fs::create_dir_all(&mount).unwrap();
        assert_eq!(state_of(&mount, false, Some(ID)), StoreState::NotThisStore);
        assert_eq!(
            state_of(&mount, true, Some(ID)),
            StoreState::NotCreated,
            "an empty default folder is set up on first use"
        );
        std::fs::write(mount.join(MARKER), "another library").unwrap();
        assert_eq!(state_of(&mount, false, Some(ID)), StoreState::NotThisStore);
        assert_eq!(state_of(&mount, true, Some(ID)), StoreState::NotThisStore);
        std::fs::write(mount.join(MARKER), ID).unwrap();
        assert_eq!(state_of(&mount, false, Some(ID)), StoreState::Ready);
        assert_eq!(state_of(&mount, false, None), StoreState::NotThisStore);
    }

    const OLD: &str = "George Eliot/Middlemarch/Middlemarch.epub";
    const NEW: &str = "George Eliot/Romola/Romola.epub";
    const EPUB: &[u8] = b"epub";

    fn sha(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// A marked store with one recorded file at `OLD`, moving to `NEW`, and the bytes written where
    /// `at` says.
    async fn moving(at: &[(&str, &[u8])]) -> (tempfile::TempDir, Storage, i64) {
        let tmp = tempfile::tempdir().unwrap();
        mark(tmp.path());
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        s.set_store_id(ID).await.unwrap();
        let book = s
            .upsert_book(
                &Book {
                    title: Some("Middlemarch".into()),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        let id = s
            .insert_store_file(
                &NewStoreFile {
                    book_id: book,
                    format: "epub",
                    sha256: &sha(EPUB),
                    size: EPUB.len() as i64,
                    original_name: None,
                },
                &Arrival {
                    rel_path: OLD,
                    pending_path: NEW,
                    copied_from: None,
                },
            )
            .await
            .unwrap();
        for (rel, bytes) in at {
            let p = tmp.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, bytes).unwrap();
        }
        (tmp, s, id)
    }

    async fn recorded(s: &Storage, id: i64) -> (String, Option<String>) {
        let p = s.store_file(id).await.unwrap().unwrap().place.unwrap();
        (p.rel_path, p.pending_path)
    }

    #[tokio::test]
    async fn a_move_stopped_before_the_rename_is_carried_on() {
        let (tmp, s, id) = moving(&[(OLD, EPUB)]).await;
        reconcile(&s, &location(tmp.path())).await.unwrap();
        assert_eq!(recorded(&s, id).await, (NEW.into(), None));
        assert!(tmp.path().join(NEW).is_file());
        assert!(!tmp.path().join(OLD).exists());
        assert!(
            !tmp.path().join("George Eliot/Middlemarch").exists(),
            "the emptied folder goes"
        );
    }

    #[tokio::test]
    async fn a_move_stopped_after_the_rename_is_recorded_where_the_file_is() {
        let (tmp, s, id) = moving(&[(NEW, EPUB)]).await;
        reconcile(&s, &location(tmp.path())).await.unwrap();
        assert_eq!(recorded(&s, id).await, (NEW.into(), None));
        assert!(tmp.path().join(NEW).is_file());
    }

    #[tokio::test]
    async fn a_stranger_at_the_new_path_is_not_adopted() {
        let (tmp, s, id) = moving(&[(OLD, EPUB), (NEW, EPUB)]).await;
        reconcile(&s, &location(tmp.path())).await.unwrap();
        assert_eq!(recorded(&s, id).await, (OLD.into(), None));
        assert!(tmp.path().join(OLD).is_file() && tmp.path().join(NEW).is_file());
    }

    #[tokio::test]
    async fn a_same_sized_stranger_is_neither_adopted_nor_moved() {
        let (tmp, s, id) = moving(&[(NEW, b"abcd")]).await;
        reconcile(&s, &location(tmp.path())).await.unwrap();
        assert_eq!(recorded(&s, id).await, (OLD.into(), Some(NEW.into())));

        let (tmp, s, id) = moving(&[(OLD, b"abcd")]).await;
        reconcile(&s, &location(tmp.path())).await.unwrap();
        assert_eq!(recorded(&s, id).await, (OLD.into(), Some(NEW.into())));
        assert_eq!(std::fs::read(tmp.path().join(OLD)).unwrap(), b"abcd");
        assert!(!tmp.path().join(NEW).exists(), "the stranger was not moved");
    }

    #[tokio::test]
    async fn a_file_at_neither_path_keeps_both_recorded() {
        let (tmp, s, id) = moving(&[]).await;
        reconcile(&s, &location(tmp.path())).await.unwrap();
        assert_eq!(recorded(&s, id).await, (OLD.into(), Some(NEW.into())));
    }

    #[tokio::test]
    async fn an_unreachable_or_unmarked_store_is_left_alone() {
        let (tmp, s, id) = moving(&[(OLD, EPUB)]).await;
        reconcile(&s, &location(&tmp.path().join("not mounted")))
            .await
            .unwrap();
        assert_eq!(recorded(&s, id).await, (OLD.into(), Some(NEW.into())));
        std::fs::remove_file(tmp.path().join(MARKER)).unwrap();
        reconcile(&s, &location(tmp.path())).await.unwrap();
        assert_eq!(recorded(&s, id).await, (OLD.into(), Some(NEW.into())));
        assert!(tmp.path().join(OLD).is_file());
    }

    #[tokio::test]
    async fn a_temp_file_no_record_names_goes_once_it_is_still_and_a_recorded_one_stays() {
        let (tmp, s, _) = moving(&[(OLD, EPUB)]).await;
        s.set_store_pending(1, None).await.unwrap();
        let incoming = tmp.path().join(INCOMING);
        std::fs::create_dir_all(&incoming).unwrap();
        let stray = incoming.join(format!("{}1-1.part", temp_prefix(ID)));
        let fresh = incoming.join(format!("{}1-2.part", temp_prefix(ID)));
        let theirs = incoming.join("fedcba9876543210-1-1-00000000.part");
        std::fs::write(&theirs, b"another library's").unwrap();
        age(&theirs);
        std::fs::write(&stray, b"half").unwrap();
        std::fs::write(&fresh, b"half").unwrap();
        age(&stray);
        reconcile(&s, &location(tmp.path())).await.unwrap();
        assert!(!stray.exists());
        assert!(fresh.exists(), "a copy may still be writing it");
        assert!(
            theirs.exists(),
            "another library's temp file is never swept"
        );
    }

    fn age(path: &Path) {
        let old = std::time::SystemTime::now() - STRAY_AFTER - std::time::Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(old)
            .unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_temp_file_another_process_is_writing_is_never_swept() {
        let (tmp, s, _) = moving(&[(OLD, EPUB)]).await;
        s.set_store_pending(1, None).await.unwrap();
        let incoming = tmp.path().join(INCOMING);
        std::fs::create_dir_all(&incoming).unwrap();
        let slow = incoming.join(format!("{}9-9.part", temp_prefix(ID)));
        let held = store_fs::hold(std::fs::File::create(&slow).unwrap());
        age(&slow);
        reconcile(&s, &location(tmp.path())).await.unwrap();
        assert!(slow.exists(), "its writer still holds it");
        drop(held);
        reconcile(&s, &location(tmp.path())).await.unwrap();
        assert!(!slow.exists());
        assert!(!incoming.exists(), "an empty .incoming goes too");
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_swapped_incoming_folder_never_redirects_the_sweep() {
        let (tmp, s, _) = moving(&[(OLD, EPUB)]).await;
        s.set_store_pending(1, None).await.unwrap();
        let root = tmp.path().to_path_buf();
        let incoming = root.join(INCOMING);
        let outside = tempfile::tempdir().unwrap();
        for i in 0..200 {
            let name = format!("{}a{i:03}.part", temp_prefix(ID));
            std::fs::create_dir_all(&incoming).unwrap();
            std::fs::write(incoming.join(&name), b"x").unwrap();
            age(&incoming.join(&name));
            std::fs::write(outside.path().join(&name), b"precious").unwrap();
        }
        let (inc, out, rt) = (incoming.clone(), outside.path().to_path_buf(), root.clone());
        let swapper = std::thread::spawn(move || {
            let start = std::time::Instant::now();
            while std::fs::read_dir(&inc).map(|d| d.count()).unwrap_or(200) >= 200 {
                if start.elapsed().as_secs() > 20 {
                    return false;
                }
            }
            std::fs::rename(&inc, rt.join(".incoming-real")).unwrap();
            std::os::unix::fs::symlink(&out, &inc).unwrap();
            true
        });
        reconcile(&s, &location(&root)).await.unwrap();
        assert!(
            swapper.join().unwrap(),
            "the folder was swapped during the sweep"
        );
        assert_eq!(
            std::fs::read_dir(outside.path()).unwrap().count(),
            200,
            "nothing outside the store was deleted"
        );
    }

    fn aged(path: &Path, by: std::time::Duration) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - by)
            .unwrap();
    }

    /// A marked store, a book, and a record of its file this device does not hold, with the
    /// download's partial file written in `.incoming/`.
    async fn arriving() -> (tempfile::TempDir, Storage, i64, String) {
        let tmp = tempfile::tempdir().unwrap();
        mark(tmp.path());
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        s.set_store_id(ID).await.unwrap();
        let book = s
            .upsert_book(
                &Book {
                    title: Some("Middlemarch".into()),
                    authors: vec!["George Eliot".into()],
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO store_files (book_id, format, sha256, size, added_at)
             VALUES (?, 'epub', ?, ?, 0) RETURNING id",
        )
        .bind(book)
        .bind(sha(EPUB))
        .bind(EPUB.len() as i64)
        .fetch_one(s.pool())
        .await
        .unwrap();
        let store = OpenStore::open(tmp.path(), ID).unwrap();
        let name = store.partial_name(&sha(EPUB), "00112233445566778899aabbccddeeff");
        std::fs::create_dir_all(tmp.path().join(INCOMING)).unwrap();
        std::fs::write(tmp.path().join(INCOMING).join(&name), EPUB).unwrap();
        (tmp, s, id, name)
    }

    const PLANNED: &str = "George Eliot/Middlemarch/Middlemarch.epub";

    #[tokio::test]
    async fn a_download_stopped_between_recording_and_renaming_is_finished_at_the_next_open() {
        for renamed in [false, true] {
            let (tmp, s, id, name) = arriving().await;
            let tmp_rel = format!("{INCOMING}/{name}");
            s.replace_store_place(
                id,
                &Arrival {
                    rel_path: &tmp_rel,
                    pending_path: PLANNED,
                    copied_from: None,
                },
            )
            .await
            .unwrap();
            if renamed {
                std::fs::create_dir_all(tmp.path().join("George Eliot/Middlemarch")).unwrap();
                std::fs::rename(tmp.path().join(&tmp_rel), tmp.path().join(PLANNED)).unwrap();
            }
            reconcile(&s, &location(tmp.path())).await.unwrap();
            assert_eq!(
                recorded(&s, id).await,
                (PLANNED.into(), None),
                "renamed {renamed}"
            );
            assert_eq!(std::fs::read(tmp.path().join(PLANNED)).unwrap(), EPUB);
        }
    }

    #[tokio::test]
    async fn a_download_is_placed_at_its_books_path_and_recorded() {
        let (tmp, s, id, name) = arriving().await;
        let store = OpenStore::open(tmp.path(), ID).unwrap();
        let file = s.store_file(id).await.unwrap().unwrap();
        assert!(place_download(&s, &store, &file, &name).await.unwrap());
        assert_eq!(recorded(&s, id).await, (PLANNED.into(), None));
        assert!(!tmp.path().join(INCOMING).join(&name).exists());
    }

    #[tokio::test]
    async fn a_downloads_partial_file_is_swept_only_when_long_still_ours_and_free() {
        let (tmp, s, _, _) = arriving().await;
        let incoming = tmp.path().join(INCOMING);
        for entry in std::fs::read_dir(&incoming).unwrap() {
            std::fs::remove_file(entry.unwrap().path()).unwrap();
        }
        let week = std::time::Duration::from_secs(8 * 24 * 60 * 60);
        let old = incoming.join(format!("{}aaaa-1{FETCH_SUFFIX}", temp_prefix(ID)));
        let paused = incoming.join(format!("{}aaaa-2{FETCH_SUFFIX}", temp_prefix(ID)));
        let theirs = incoming.join(format!("fedcba9876543210-aaaa-3{FETCH_SUFFIX}"));
        let busy = incoming.join(format!("{}aaaa-4{FETCH_SUFFIX}", temp_prefix(ID)));
        for p in [&old, &paused, &theirs, &busy] {
            std::fs::write(p, b"part").unwrap();
        }
        for p in [&old, &theirs, &busy] {
            aged(p, week);
        }
        aged(&paused, STRAY_AFTER * 6);
        let held = store_fs::hold(std::fs::File::options().write(true).open(&busy).unwrap());

        reconcile(&s, &location(tmp.path())).await.unwrap();
        assert!(!old.exists(), "a week still and free goes");
        assert!(paused.exists(), "a paused download resumes from it");
        assert!(theirs.exists(), "another library's is never swept");
        #[cfg(unix)]
        assert!(busy.exists(), "a download writing it holds it");
        drop(held);
    }

    #[test]
    fn a_folder_spelled_in_another_case_is_found_by_its_names() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("george eliot/middlemarch")).unwrap();
        std::fs::write(
            tmp.path().join("george eliot/middlemarch/Middlemarch.epub"),
            EPUB,
        )
        .unwrap();
        assert_eq!(
            spelled_on_disk(
                tmp.path(),
                "George Eliot/Middlemarch/Middlemarch.epub",
                4,
                &sha(EPUB)
            )
            .as_deref(),
            Some("george eliot/middlemarch/Middlemarch.epub")
        );
        assert_eq!(
            spelled_on_disk(
                tmp.path(),
                "George Eliot/Middlemarch/Middlemarch.epub",
                4,
                &sha(b"abcd")
            ),
            None,
            "the same size with other bytes is another file"
        );
        assert_eq!(
            spelled_on_disk(tmp.path(), "George Eliot/Romola/Romola.epub", 4, &sha(EPUB)),
            None
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_book_left_under_an_old_case_author_folder_beside_a_new_case_one_is_not_found_by_tidy() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("george eliot/middlemarch")).unwrap();
        std::fs::write(
            tmp.path().join("george eliot/middlemarch/Middlemarch.epub"),
            EPUB,
        )
        .unwrap();
        std::fs::create_dir_all(tmp.path().join("George Eliot/Romola")).unwrap();
        assert_eq!(
            spelled_on_disk(
                tmp.path(),
                "George Eliot/Middlemarch/Middlemarch.epub",
                4,
                &sha(EPUB)
            ),
            None
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_crafted_marker_is_never_taken_as_an_id_and_nothing_panics() {
        let pipe = |p: &Path| {
            let made = std::process::Command::new("mkfifo").arg(p).status();
            assert!(made.is_ok_and(|s| s.success()), "mkfifo");
        };
        type Make = Box<dyn Fn(&Path)>;
        let cases: Vec<(&str, Make)> = vec![
            (
                "multi-byte at the cut",
                Box::new(|p| std::fs::write(p, "0123456789abcde\u{e9}x").unwrap()),
            ),
            (
                "a separator",
                Box::new(|p| std::fs::write(p, "01234567/9abcdef0123456789abcdef").unwrap()),
            ),
            (
                "dot dot",
                Box::new(|p| std::fs::write(p, "../../0123456789abcdef0123456789").unwrap()),
            ),
            (
                "a NUL",
                Box::new(|p| std::fs::write(p, "0123456789abcdef\u{0}123456789abcde").unwrap()),
            ),
            ("empty", Box::new(|p| std::fs::write(p, "").unwrap())),
            (
                "10 MB",
                Box::new(|p| std::fs::write(p, vec![b'a'; 10 << 20]).unwrap()),
            ),
            ("a folder", Box::new(|p| std::fs::create_dir(p).unwrap())),
            ("a pipe", Box::new(move |p| pipe(p))),
            (
                "upper case",
                Box::new(|p| std::fs::write(p, "0123456789ABCDEF0123456789ABCDEF").unwrap()),
            ),
        ];
        for (what, make) in cases {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("store");
            std::fs::create_dir(&root).unwrap();
            make(&root.join(MARKER));
            let s = Storage::connect("sqlite::memory:").await.unwrap();
            assert_eq!(
                state_of(&root, false, Some(ID)),
                StoreState::NotThisStore,
                "{what}"
            );
            assert!(marker_in(&root).is_none(), "{what}");
            assert!(OpenStore::open(&root, ID).is_err(), "{what}");
            let refused = adopt(&s, &root, false, None).await;
            assert!(
                matches!(
                    refused,
                    Err(EngineError::StoreNeedsAdopting {
                        reason: AdoptRefusal::MarkerUnreadable,
                        ..
                    })
                ),
                "{what}: {refused:?}"
            );
            assert_eq!(s.file_home().await.unwrap().store_id, None, "{what}");
            let _ = adopt(&s, &root, true, None).await;
            if let Some(id) = s.file_home().await.unwrap().store_id {
                assert!(is_store_id(&id), "{what}: {id:?}");
                assert_eq!(marker_in(&root), Some(id), "{what}");
            }
            let mut there: Vec<String> = std::fs::read_dir(tmp.path())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            there.sort();
            assert_eq!(there, ["store"], "{what}: nothing beside the store");
        }
    }

    #[test]
    fn a_copy_total_of_bytes_is_unknown_when_one_files_size_is() {
        let entry = |outcome, size| CalibreCopyEntry {
            book_id: 1,
            calibre_uuid: "uuid-m".into(),
            format: Some("epub".into()),
            source: None,
            size,
            outcome,
        };
        let mut entries = vec![
            entry(CalibreCopyOutcome::Copied, Some(3)),
            entry(CalibreCopyOutcome::AlreadyHeld, None),
            entry(CalibreCopyOutcome::SourceMissing, None),
        ];
        assert_eq!(copy_totals(&entries), (1, Some(3)));
        entries.push(entry(CalibreCopyOutcome::Copied, None));
        assert_eq!(copy_totals(&entries), (2, None));
        assert_eq!(copy_totals(&[]), (0, Some(0)));
    }

    #[test]
    fn a_temp_prefix_comes_only_from_a_well_formed_id() {
        assert_eq!(temp_prefix(ID), "0123456789abcdef-");
        for bad in ["0123456789abcde\u{e9}x", "../..", "", "a/b", "\u{0}"] {
            assert_eq!(temp_prefix(bad), "unknown-store-", "{bad:?}");
        }
    }

    #[test]
    fn a_book_file_never_lands_on_a_file_already_there() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("store");
        mark(&root);
        std::fs::create_dir_all(root.join("A")).unwrap();
        std::fs::write(root.join("A/new.epub"), b"new").unwrap();
        std::fs::write(root.join("A/old.epub"), b"someone's").unwrap();
        let store = OpenStore::open(&root, ID).unwrap();
        let (dir, _) = store.parent_of("A/new.epub", false).unwrap();
        assert!(place_into(&store, &dir, "new.epub", "A/old.epub").is_err());
        assert_eq!(
            std::fs::read(root.join("A/old.epub")).unwrap(),
            b"someone's"
        );
        assert_eq!(std::fs::read(root.join("A/new.epub")).unwrap(), b"new");
    }

    #[test]
    fn a_store_ejected_mid_add_is_never_made_again_at_its_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Volumes/Books");
        mark(&root);
        let store = OpenStore::open(&root, ID).unwrap();
        let (incoming, name, held) = new_temp(&store).unwrap();
        drop(held);
        std::fs::rename(&root, tmp.path().join("ejected")).unwrap();

        let err =
            place_into(&store, &incoming, &name, "George Eliot/Middlemarch/M.epub").unwrap_err();
        assert!(
            matches!(
                err,
                EngineError::StoreUnavailable {
                    state: StoreState::Missing,
                    ..
                }
            ),
            "{err:?}"
        );
        assert!(!root.exists(), "the chosen folder was made again");
        assert!(new_temp(&store).is_ok_and(|_| !root.exists()));
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_folder_says_so() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("ro");
        mark(&dir);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let state = state_of(&dir, false, Some(ID));
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(state, StoreState::ReadOnly);
    }

    #[cfg(unix)]
    #[test]
    fn a_move_never_lands_on_a_link_or_passes_through_one() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("store");
        let outside = tmp.path().join("outside");
        mark(&root);
        std::fs::create_dir_all(root.join("A")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("A/a.epub"), b"ours").unwrap();
        std::fs::write(outside.join("x.epub"), b"theirs").unwrap();
        let store = OpenStore::open(&root, ID).unwrap();

        std::os::unix::fs::symlink(outside.join("x.epub"), root.join("A/b.epub")).unwrap();
        assert!(move_within(&store, "A/a.epub", "A/b.epub").is_err());
        let (dir, _) = store.parent_of("A/a.epub", false).unwrap();
        assert!(place_into(&store, &dir, "a.epub", "A/b.epub").is_err());
        std::os::unix::fs::symlink(&outside, root.join("B")).unwrap();
        assert!(move_within(&store, "A/a.epub", "B/a.epub").is_err());
        assert!(move_within(&store, "A/a.epub", "B/new/a.epub").is_err());

        assert_eq!(std::fs::read(root.join("A/a.epub")).unwrap(), b"ours");
        assert_eq!(std::fs::read(outside.join("x.epub")).unwrap(), b"theirs");
        let mut there: Vec<_> = std::fs::read_dir(&outside)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        there.sort();
        assert_eq!(there, ["x.epub"], "nothing was written outside the store");
    }

    #[cfg(unix)]
    #[test]
    fn a_temp_file_is_never_created_through_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("store");
        mark(&root);
        let store = OpenStore::open(&root, ID).unwrap();
        let incoming = store.dir.sub(INCOMING, true).unwrap();
        let outside = tmp.path().join("outside.epub");
        std::fs::write(&outside, b"keep me").unwrap();
        std::os::unix::fs::symlink(&outside, root.join(INCOMING).join("planted.part")).unwrap();
        assert!(incoming.create_new("planted.part").is_err());
        std::os::unix::fs::symlink(
            tmp.path().join("made-through-link"),
            root.join(INCOMING).join("dangling.part"),
        )
        .unwrap();
        assert!(incoming.create_new("dangling.part").is_err());
        assert_eq!(std::fs::read(&outside).unwrap(), b"keep me");
        assert!(!tmp.path().join("made-through-link").exists());
    }
}
