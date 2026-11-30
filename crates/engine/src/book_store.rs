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
//! The same bytes under two books are two files, each in its own book's folder: no hard links and
//! no sharing.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::book::Book;
use crate::error::{EngineError, Result};
use crate::files;
use crate::storage::{Arrival, FileHome, NewStoreFile, Storage, StoreFile, now_unix};
use crate::store_path::{self, INCOMING, Refusal};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// A temp file left in `.incoming/` by a run that stopped is removed once it has been still this
/// long; a copy in progress keeps touching its file.
const STRAY_AFTER: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// What the store's folder is like now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreState {
    Ready,
    /// The default folder, not made yet; the first file added makes it.
    NotCreated,
    /// Nothing is at the path: moved, deleted, or on a drive that is not mounted.
    Missing,
    NotAFolder,
    ReadOnly,
    /// The folder is there but cannot be listed.
    Unreadable,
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
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreLocation {
    pub root: PathBuf,
    /// The folder beside the vault, not one the reader chose.
    pub is_default: bool,
    pub state: StoreState,
}

/// Whether this device holds a recorded file. Only a verify the reader asks for hashes; listing
/// compares sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    Present,
    /// The store's folder is there and the file is not.
    Missing,
    /// The last verify found other bytes, or the size on disk is not the recorded one.
    Damaged,
    /// The store's folder itself cannot be reached, so nothing is known about the file.
    Unavailable,
    /// A move was interrupted; the next open finishes it.
    Moving,
    /// This device does not hold the file.
    NotHere,
    /// The recorded path is not plain or passes through a symbolic link; it is never opened.
    Refused,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredFile {
    pub id: i64,
    pub book_id: Option<i64>,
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
    /// Set once every file was copied or reported; after that calibre is not followed.
    pub done_at: Option<i64>,
    pub entries: Vec<CalibreCopyEntry>,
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

/// What the folder is like, by metadata only: a read-only folder reads as `Ready` here, and
/// [`writable`] finds out.
pub(crate) fn state_of(root: &Path, is_default: bool) -> StoreState {
    match looked(root, is_default) {
        Ok(()) => StoreState::Ready,
        Err(state) => state,
    }
}

/// [`state_of`], and for a folder that is there, whether a file can be made in it: writes an
/// empty probe file and removes it.
pub(crate) fn probed_state_of(root: &Path, is_default: bool) -> StoreState {
    if let Err(state) = looked(root, is_default) {
        return state;
    }
    let probe = root.join(format!(".bookmole-probe-{}", std::process::id()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            std::fs::remove_file(&probe).ok();
            StoreState::Ready
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => StoreState::Ready,
        Err(_) => StoreState::ReadOnly,
    }
}

fn looked(root: &Path, is_default: bool) -> std::result::Result<(), StoreState> {
    let meta = match std::fs::metadata(root) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(if is_default && root.parent().is_some_and(Path::is_dir) {
                StoreState::NotCreated
            } else {
                StoreState::Missing
            });
        }
        Err(_) => return Err(StoreState::Unreadable),
    };
    if !meta.is_dir() {
        return Err(StoreState::NotAFolder);
    }
    if std::fs::read_dir(root).is_err() {
        return Err(StoreState::Unreadable);
    }
    Ok(())
}

/// Only the default folder is ever created: a chosen one that is missing may be a drive that is not
/// mounted, and creating it would write onto another disk.
pub(crate) fn writable(location: &StoreLocation) -> Result<&Path> {
    let state = match location.state {
        StoreState::Ready => probed_state_of(&location.root, location.is_default),
        other => other,
    };
    match state {
        StoreState::Ready => Ok(&location.root),
        StoreState::NotCreated => {
            std::fs::create_dir_all(&location.root)?;
            Ok(&location.root)
        }
        state => Err(EngineError::StoreUnavailable {
            root: location.root.clone(),
            state,
        }),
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

fn same_file(a: &Path, b: &Path) -> bool {
    match (
        crate::notes::file_identity(a),
        crate::notes::file_identity(b),
    ) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// A book's file in the store: copied from `src` while hashing, then put at its readable path.
pub(crate) async fn add(
    storage: &Storage,
    root: &Path,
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
    let format = files::format_of(src);
    let tmp_rel = format!(
        "{INCOMING}/{}-{}.part",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let incoming = store_path::resolve(root, INCOMING).map_err(|why| refused(INCOMING, why))?;
    std::fs::create_dir_all(&incoming)?;
    let tmp = store_path::resolve(root, &tmp_rel).map_err(|why| refused(&tmp_rel, why))?;
    let (from, to) = (src.to_path_buf(), tmp.clone());
    let copied = tokio::task::spawn_blocking(move || files::copy_and_hash_into_new(&from, &to))
        .await
        .map_err(|e| EngineError::Other(format!("copy task: {e}")))?;
    let (sha256, size) = copied?;
    let original_name = src.file_name().map(|n| n.to_string_lossy().into_owned());

    let result = async {
        if let Some(existing) = storage.store_file_for(book_id, &sha256).await? {
            let here = existing.place.as_ref().is_some_and(|p| {
                p.pending_path.is_none() && p.damaged_at.is_none() && on_disk(root, &existing)
            });
            if here {
                std::fs::remove_file(&tmp).ok();
                return Ok((AddOutcome::AlreadyHeld, existing.id));
            }
            let current = existing.place.as_ref().map(|p| p.rel_path.as_str());
            let dest = planned_path(
                storage,
                root,
                &book,
                Some(existing.id),
                current,
                &sha256,
                &format,
            )
            .await?;
            prepare(root, &dest)?;
            storage
                .replace_store_place(
                    existing.id,
                    &Arrival {
                        rel_path: &tmp_rel,
                        pending_path: &dest,
                        copied_from,
                    },
                )
                .await?;
            let damaged = existing.place.as_ref().is_some_and(|p| p.rel_path == dest);
            let replace = if damaged {
                Replace::Damaged
            } else {
                Replace::Never
            };
            finish_move_replacing(storage, root, existing.id, &tmp_rel, &dest, replace).await?;
            return Ok((AddOutcome::Restored, existing.id));
        }
        let dest = planned_path(storage, root, &book, None, None, &sha256, &format).await?;
        prepare(root, &dest)?;
        let id = storage
            .insert_store_file(
                &NewStoreFile {
                    book_id,
                    format: &format,
                    sha256: &sha256,
                    size,
                    original_name: original_name.as_deref(),
                },
                &Arrival {
                    rel_path: &tmp_rel,
                    pending_path: &dest,
                    copied_from,
                },
            )
            .await?;
        finish_move(storage, root, id, &tmp_rel, &dest).await?;
        Ok((AddOutcome::Added, id))
    }
    .await;
    if result.is_err() && tmp.is_file() && !recorded_at(storage, &tmp_rel).await {
        std::fs::remove_file(&tmp).ok();
    }
    result
}

async fn recorded_at(storage: &Storage, rel_path: &str) -> bool {
    storage
        .store_path_taken(&store_path::key(rel_path), None)
        .await
        .unwrap_or(true)
}

fn on_disk(root: &Path, file: &StoreFile) -> bool {
    file.place
        .as_ref()
        .and_then(|p| store_path::resolve(root, &p.rel_path).ok())
        .and_then(|p| std::fs::metadata(p).ok())
        .is_some_and(|m| m.is_file() && m.len() as i64 == file.size)
}

/// Moves a recorded file from `from` to its pending path `to` and confirms it. On a failed rename
/// the pending path is cleared and the file stays where it is recorded.
async fn finish_move(
    storage: &Storage,
    root: &Path,
    file_id: i64,
    from: &str,
    to: &str,
) -> Result<()> {
    finish_move_replacing(storage, root, file_id, from, to, Replace::Never).await
}

/// Whether a move may land on a file already there: only on the damaged file it repairs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Replace {
    Never,
    Damaged,
}

async fn finish_move_replacing(
    storage: &Storage,
    root: &Path,
    file_id: i64,
    from: &str,
    to: &str,
    replace: Replace,
) -> Result<()> {
    let moved = move_file(root, from, to, replace);
    if let Err(e) = moved {
        storage.set_store_pending(file_id, None).await?;
        return Err(e);
    }
    storage.finish_store_move(file_id).await?;
    remove_empty_folders(root, from);
    Ok(())
}

/// The folders `to` needs, made, and the file it names, checked again once they exist.
fn prepare(root: &Path, to: &str) -> Result<PathBuf> {
    let dest = store_path::resolve(root, to).map_err(|why| refused(to, why))?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    store_path::resolve(root, to).map_err(|why| refused(to, why))
}

fn move_file(root: &Path, from: &str, to: &str, replace: Replace) -> Result<()> {
    let src = store_path::resolve(root, from).map_err(|why| refused(from, why))?;
    let dest = prepare(root, to)?;
    let taken = match std::fs::symlink_metadata(&dest) {
        Err(_) => false,
        Ok(m) if same_file(&src, &dest) && !m.file_type().is_symlink() => false,
        Ok(m) => replace == Replace::Never || !m.file_type().is_file(),
    };
    if taken {
        return Err(EngineError::InvalidInput(format!(
            "{} is already taken in the book store",
            dest.display()
        )));
    }
    std::fs::rename(&src, &dest)?;
    Ok(())
}

/// The folders `rel_path` sat in, from the deepest, while each is empty. Never the store itself
/// nor `.incoming`.
fn remove_empty_folders(root: &Path, rel_path: &str) {
    let parts: Vec<&str> = rel_path.split('/').collect();
    for depth in (1..parts.len()).rev() {
        let folder = parts[..depth].join("/");
        if folder == INCOMING {
            break;
        }
        let Ok(path) = store_path::resolve(root, &folder) else {
            break;
        };
        if std::fs::remove_dir(&path).is_err() {
            break;
        }
    }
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
    root: &Path,
    book_id: i64,
    dry_run: bool,
) -> Result<Vec<StoreMove>> {
    let Some(book) = storage.get_book(book_id).await? else {
        return Ok(Vec::new());
    };
    let mut moves = Vec::new();
    for file in storage.store_files_for_book(book_id).await? {
        let Some(place) = &file.place else { continue };
        if place.pending_path.is_some() || !on_disk(root, &file) {
            continue;
        }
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
        if to == place.rel_path {
            continue;
        }
        let outcome = if dry_run {
            MoveOutcome::WouldMove
        } else {
            storage.set_store_pending(file.id, Some(&to)).await?;
            match finish_move(storage, root, file.id, &place.rel_path, &to).await {
                Ok(()) => MoveOutcome::Moved,
                Err(e) => MoveOutcome::Failed(e.to_string()),
            }
        };
        moves.push(StoreMove {
            file_id: file.id,
            book_id,
            from: place.rel_path.clone(),
            to,
            outcome,
        });
    }
    Ok(moves)
}

/// Finishes what an interrupted add or move left: a file found at its pending path is recorded
/// there, a file still at its old path is moved on, and a file at both or neither is left as
/// recorded. Then removes temp files no record names that have been still for [`STRAY_AFTER`].
/// Does nothing while the store's folder cannot be written.
pub(crate) async fn reconcile(storage: &Storage, root: &Path) -> Result<()> {
    let moving = storage.moving_store_files().await?;
    if moving.is_empty() && !root.join(INCOMING).is_dir() {
        return Ok(());
    }
    if probed_state_of(root, false) != StoreState::Ready {
        return Ok(());
    }
    for file in moving {
        let Some(place) = &file.place else { continue };
        let Some(pending) = place.pending_path.as_deref() else {
            continue;
        };
        let at = |rel: &str| {
            store_path::resolve(root, rel)
                .ok()
                .filter(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file()))
        };
        let size_ok = |p: &Path| std::fs::metadata(p).is_ok_and(|m| m.len() as i64 == file.size);
        match (at(&place.rel_path), at(pending)) {
            (None, Some(new)) if size_ok(&new) => {
                storage.finish_store_move(file.id).await?;
                remove_empty_folders(root, &place.rel_path);
            }
            (Some(old), None) if size_ok(&old) => {
                if let Err(e) = finish_move(storage, root, file.id, &place.rel_path, pending).await
                {
                    tracing::warn!(file_id = file.id, error = %e, "could not finish a move in the book store");
                }
            }
            (Some(old), Some(new)) if same_file(&old, &new) => {
                storage.finish_store_move(file.id).await?;
            }
            (Some(_), Some(_)) => storage.set_store_pending(file.id, None).await?,
            _ => {}
        }
    }
    remove_strays(storage, root).await
}

async fn remove_strays(storage: &Storage, root: &Path) -> Result<()> {
    let Ok(dir) = store_path::resolve(root, INCOMING) else {
        return Ok(());
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Ok(meta) = entry.metadata() else { continue };
        let still = meta
            .modified()
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age >= STRAY_AFTER);
        if !meta.is_file() || !still || !name.ends_with(".part") {
            continue;
        }
        let rel = format!("{INCOMING}/{name}");
        if !recorded_at(storage, &rel).await {
            std::fs::remove_file(entry.path()).ok();
        }
    }
    Ok(())
}

/// What this device has of `file`, by metadata only.
pub(crate) fn presence(root: &Path, state: StoreState, file: &StoreFile) -> Presence {
    let Some(place) = &file.place else {
        return Presence::NotHere;
    };
    if !readable_state(state) {
        return Presence::Unavailable;
    }
    if place.pending_path.is_some() {
        return Presence::Moving;
    }
    let Ok(path) = store_path::resolve(root, &place.rel_path) else {
        return Presence::Refused;
    };
    match std::fs::metadata(&path) {
        Ok(m) if m.is_file() => {
            if m.len() as i64 != file.size || place.damaged_at.is_some() {
                Presence::Damaged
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
    let rel_path = file.place.as_ref().map(|p| p.rel_path.clone());
    let path = rel_path
        .as_deref()
        .and_then(|r| store_path::resolve(root, r).ok());
    let planned_path = match (&rel_path, file.book_id, presence) {
        (Some(rel), Some(book_id), Presence::Present | Presence::Damaged) => {
            match storage.get_book(book_id).await? {
                Some(book) => {
                    let planned = planned_path(
                        storage,
                        root,
                        &book,
                        Some(file.id),
                        Some(rel),
                        &file.sha256,
                        &file.format,
                    )
                    .await
                    .ok();
                    planned.filter(|p| p != rel)
                }
                None => None,
            }
        }
        _ => None,
    };
    Ok(StoredFile {
        id: file.id,
        book_id: file.book_id,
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
            Presence::Present | Presence::Damaged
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
/// where a stopped run left off; once every file is copied or reported it is done and calibre is
/// not followed again. A dry run while calibre is the home lists what making Bookmole the home
/// would copy.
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
    };
    if report.done_at.is_some() {
        return Ok(report);
    }
    let root = if dry_run {
        location.root.clone()
    } else {
        writable(location)?.to_path_buf()
    };
    let (files, bare) = storage.calibre_files().await?;
    for row in files {
        let source = PathBuf::from(&row.path);
        let size = std::fs::metadata(&source)
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len() as i64);
        let entry = |outcome| CalibreCopyEntry {
            book_id: row.book_id,
            calibre_uuid: row.uuid.clone(),
            format: Some(row.format.clone()),
            source: Some(source.clone()),
            size,
            outcome,
        };
        let held = storage
            .store_file_copied_from(row.book_id, &row.path)
            .await?
            .is_some_and(|f| on_disk(&root, &f));
        let outcome = if held {
            CalibreCopyOutcome::AlreadyHeld
        } else if size.is_none() {
            CalibreCopyOutcome::SourceMissing
        } else if dry_run {
            CalibreCopyOutcome::WouldCopy
        } else {
            match add(storage, &root, row.book_id, &source, Some(&row.path)).await {
                Ok((AddOutcome::AlreadyHeld, _)) => CalibreCopyOutcome::AlreadyHeld,
                Ok(_) => CalibreCopyOutcome::Copied,
                Err(e @ EngineError::StoreUnavailable { .. }) => return Err(e),
                Err(e) => CalibreCopyOutcome::Failed(e.to_string()),
            }
        };
        report.entries.push(entry(outcome));
    }
    for (book_id, uuid) in bare {
        report.entries.push(CalibreCopyEntry {
            book_id,
            calibre_uuid: uuid,
            format: None,
            source: None,
            size: None,
            outcome: CalibreCopyOutcome::NotRecorded,
        });
    }
    let failed = report
        .entries
        .iter()
        .any(|e| matches!(e.outcome, CalibreCopyOutcome::Failed(_)));
    if !dry_run && !failed {
        let at = now_unix();
        storage.set_calibre_copy_done(at).await?;
        report.done_at = Some(at);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_chosen_folder_is_missing_and_the_default_is_not_created_yet() {
        let tmp = tempfile::tempdir().unwrap();
        let books = tmp.path().join("books");
        assert_eq!(state_of(&books, true), StoreState::NotCreated);
        assert_eq!(state_of(&books, false), StoreState::Missing);
        assert_eq!(
            state_of(&tmp.path().join("no/such/drive"), true),
            StoreState::Missing
        );
        std::fs::write(&books, b"").unwrap();
        assert_eq!(state_of(&books, false), StoreState::NotAFolder);
    }

    #[test]
    fn a_missing_chosen_folder_is_never_created() {
        let tmp = tempfile::tempdir().unwrap();
        let chosen = StoreLocation {
            root: tmp.path().join("Volumes/Books"),
            is_default: false,
            state: StoreState::Missing,
        };
        let err = writable(&chosen).unwrap_err();
        assert!(matches!(
            err,
            EngineError::StoreUnavailable {
                state: StoreState::Missing,
                ..
            }
        ));
        assert!(!chosen.root.exists());
    }

    const OLD: &str = "George Eliot/Middlemarch/Middlemarch.epub";
    const NEW: &str = "George Eliot/Romola/Romola.epub";

    /// A store with one recorded file at `OLD`, moving to `NEW`, and the bytes written where
    /// `at` says.
    async fn moving(at: &[&str]) -> (tempfile::TempDir, Storage, i64) {
        let tmp = tempfile::tempdir().unwrap();
        let s = Storage::connect("sqlite::memory:").await.unwrap();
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
                    sha256: "aa",
                    size: 4,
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
        for rel in at {
            let p = tmp.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"epub").unwrap();
        }
        (tmp, s, id)
    }

    async fn recorded(s: &Storage, id: i64) -> (String, Option<String>) {
        let p = s.store_file(id).await.unwrap().unwrap().place.unwrap();
        (p.rel_path, p.pending_path)
    }

    #[tokio::test]
    async fn a_move_stopped_before_the_rename_is_carried_on() {
        let (tmp, s, id) = moving(&[OLD]).await;
        reconcile(&s, tmp.path()).await.unwrap();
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
        let (tmp, s, id) = moving(&[NEW]).await;
        reconcile(&s, tmp.path()).await.unwrap();
        assert_eq!(recorded(&s, id).await, (NEW.into(), None));
        assert!(tmp.path().join(NEW).is_file());
    }

    #[tokio::test]
    async fn a_stranger_at_the_new_path_is_not_adopted() {
        let (tmp, s, id) = moving(&[OLD, NEW]).await;
        reconcile(&s, tmp.path()).await.unwrap();
        assert_eq!(recorded(&s, id).await, (OLD.into(), None));
        assert!(tmp.path().join(OLD).is_file() && tmp.path().join(NEW).is_file());
    }

    #[tokio::test]
    async fn a_file_at_neither_path_keeps_both_recorded() {
        let (tmp, s, id) = moving(&[]).await;
        reconcile(&s, tmp.path()).await.unwrap();
        assert_eq!(recorded(&s, id).await, (OLD.into(), Some(NEW.into())));
    }

    #[tokio::test]
    async fn an_unreachable_store_is_left_alone() {
        let (tmp, s, id) = moving(&[OLD]).await;
        reconcile(&s, &tmp.path().join("not mounted"))
            .await
            .unwrap();
        assert_eq!(recorded(&s, id).await, (OLD.into(), Some(NEW.into())));
        assert!(tmp.path().join(OLD).is_file());
    }

    #[tokio::test]
    async fn a_temp_file_no_record_names_goes_once_it_is_still_and_a_recorded_one_stays() {
        let (tmp, s, _) = moving(&[OLD]).await;
        let incoming = tmp.path().join(INCOMING);
        std::fs::create_dir_all(&incoming).unwrap();
        let stray = incoming.join("1-1.part");
        let fresh = incoming.join("1-2.part");
        std::fs::write(&stray, b"half").unwrap();
        std::fs::write(&fresh, b"half").unwrap();
        let old = std::time::SystemTime::now() - STRAY_AFTER - std::time::Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&stray)
            .unwrap()
            .set_modified(old)
            .unwrap();
        reconcile(&s, tmp.path()).await.unwrap();
        assert!(!stray.exists());
        assert!(fresh.exists(), "a copy may still be writing it");
    }

    #[cfg(unix)]
    #[test]
    fn a_move_never_lands_on_a_link_or_passes_through_one() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("store");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(root.join("A")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("A/a.epub"), b"ours").unwrap();
        std::fs::write(outside.join("x.epub"), b"theirs").unwrap();

        std::os::unix::fs::symlink(outside.join("x.epub"), root.join("A/b.epub")).unwrap();
        for replace in [Replace::Never, Replace::Damaged] {
            assert!(move_file(&root, "A/a.epub", "A/b.epub", replace).is_err());
        }
        std::os::unix::fs::symlink(&outside, root.join("B")).unwrap();
        assert!(move_file(&root, "A/a.epub", "B/a.epub", Replace::Never).is_err());
        assert!(move_file(&root, "A/a.epub", "B/new/a.epub", Replace::Never).is_err());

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
    fn a_read_only_folder_says_so() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("ro");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let state = probed_state_of(&dir, false);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(state, StoreState::ReadOnly);
    }
}
