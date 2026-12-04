//! Notes' files written into this device's vault from what other devices sent.
//!
//! A note's text travels as rows. Once a sync has applied them, each note another device
//! changed gets its file here. A file is written over only when it is this device's own copy,
//! proved by the hash recorded when it was last written or read in; a file holding the reader's
//! edit is kept, and what arrived is written beside it. Nothing is ever removed that is not that
//! own copy, and nothing is written outside the vault: every file operation goes through folders
//! held open below it, never through a link.

use std::collections::HashSet;
use std::io::{self, Write};
use std::path::Path;

use crate::error::{EngineError, Result};
use crate::notes::{self, NOTE_BODY_MAX, body_sha256, sha256_hex};
use crate::storage::begin;
use crate::storage::{
    Looked, NoteFileNotice, NoteFileNoticeKind, NoteFileRecord, NoteToWrite, Storage,
    record_note_file_in,
};
use crate::store_fs::{Dir, Kind, Stat};
use crate::sync::FilesFailure;

/// What one sync did with notes' files: whether things happened, never how many.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NoteFilesOutcome {
    /// Notes whose file was written or brought up to date here.
    pub written: Vec<i64>,
    /// Files this sync kept or left for the reader, as [`crate::Engine::note_file_notices`]
    /// lists them until they are settled.
    pub attention: Vec<NoteFileNotice>,
    /// Notes whose file could not be written; later syncs try again. One too long is said once,
    /// and looked at again when the note changes.
    pub unwritten: Vec<NoteFileUnwritten>,
    /// Work on notes' files stopped; the rows synced all the same, and the next sync carries on.
    pub failed: Option<FilesFailure>,
}

impl NoteFilesOutcome {
    pub(crate) fn is_empty(&self) -> bool {
        self.written.is_empty()
            && self.attention.is_empty()
            && self.unwritten.is_empty()
            && self.failed.is_none()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoteFileUnwritten {
    pub note_id: i64,
    pub reason: UnwrittenReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnwrittenReason {
    /// The note's text is longer than [`NOTE_BODY_MAX`].
    TooLarge,
    /// A folder, a link or something else that is not a plain file is where the file or one of
    /// its folders would be.
    NotAFile,
    /// The disk refused the write.
    Refused,
}

/// Room for a file's frontmatter beyond the longest body.
const HEADER_SLACK: usize = 64 << 10;
/// A temp file of ours this much older than now is left from an interrupted write.
const TEMP_SETTLE: std::time::Duration = std::time::Duration::from_secs(60 * 60);
const TEMP_PREFIX: &str = ".bookmole-";
const TEMP_SUFFIX: &str = ".tmp";
/// The most copies tried beside one file before giving up.
const COPY_TRIES: usize = 100;

/// Replaces the note file at `rel` in `vault` with `bytes`, only while it still holds `read`:
/// `Ok(false)` otherwise, with nothing changed. A save writes its note's file as the file pass
/// does, never over a file changed since it was read, nor half. A link the reader made inside
/// the vault stays a link: the file it names is the one replaced.
pub(crate) fn replace_note_file(
    vault: &Path,
    rel: &str,
    read: &[u8],
    bytes: &[u8],
) -> io::Result<bool> {
    let root = std::fs::canonicalize(vault)?;
    let resolved = std::fs::canonicalize(vault.join(rel))?;
    let rel = notes::vault_relative(&root, &resolved).unwrap_or_else(|| rel.to_owned());
    let max = read.len().max(NOTE_BODY_MAX + HEADER_SLACK);
    Vault::open(&root)?.replace_within(&rel, &sha256_hex(read), bytes, max, split(&rel).1)
}

/// Holds the file pass after it took the write lock to replace a note's file, until the test
/// answers.
#[cfg(test)]
pub(crate) static REPLACE_PAUSE: std::sync::Mutex<Option<crate::based::SavePause>> =
    std::sync::Mutex::new(None);

/// The vault, through folders held open below it.
struct Vault {
    root: Dir,
}

fn split(rel: &str) -> (&str, &str) {
    rel.rsplit_once('/').unwrap_or(("", rel))
}

fn temp_name() -> String {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).ok();
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{TEMP_PREFIX}{hex}{TEMP_SUFFIX}")
}

/// Whether a folder on the way is missing, as opposed to being something that is not a folder.
fn missing(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound
}

impl Vault {
    fn open(vault: &Path) -> io::Result<Vault> {
        Ok(Vault {
            root: Dir::open_root(vault)?,
        })
    }

    /// The folder holding `rel`, and its name in it.
    fn parent<'a>(&self, rel: &'a str, create: bool) -> io::Result<(Dir, &'a str)> {
        let (dir, name) = split(rel);
        Ok((self.root.walk(dir, create)?, name))
    }

    /// What is at `rel`; `None` when nothing is, a missing folder on the way included.
    fn stat(&self, rel: &str) -> io::Result<Option<Stat>> {
        match self.parent(rel, false) {
            Ok((dir, name)) => dir.stat(name),
            Err(e) if missing(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// `rel`'s bytes when it is a regular file of at most `max` bytes.
    fn read(&self, rel: &str, max: usize) -> io::Result<Option<Vec<u8>>> {
        match self.parent(rel, false) {
            Ok((dir, name)) => dir.read_small(name, max),
            Err(e) if missing(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// A temp file in `dir` holding `bytes`, flushed to disk. One to go in the place of the file
    /// `like`, or beside it, has its permissions before it holds a byte, so nobody reads there
    /// what they could not read in the file.
    fn temp(dir: &Dir, bytes: &[u8], like: Option<&str>) -> io::Result<String> {
        sweep_temps(dir);
        let name = temp_name();
        let mut file = match like {
            Some(_) => dir.create_private(&name)?,
            None => dir.create_new(&name)?,
        };
        let written = like
            .map_or(Ok(()), |like| dir.copy_permissions(like, &file))
            .and_then(|()| file.write_all(bytes))
            .and_then(|()| file.sync_all());
        if let Err(e) = written {
            dir.unlink(&name).ok();
            return Err(e);
        }
        Ok(name)
    }

    /// Writes `bytes` at `rel` whole, unless anything at all is there: `Ok(false)` then.
    fn place_new(&self, rel: &str, bytes: &[u8]) -> io::Result<bool> {
        self.place_like(rel, bytes, None)
    }

    /// [`Vault::place_new`], with the permissions of the file `like` in the same folder.
    fn place_like(&self, rel: &str, bytes: &[u8], like: Option<&str>) -> io::Result<bool> {
        let (dir, name) = self.parent(rel, true)?;
        let temp = Self::temp(&dir, bytes, like)?;
        let placed = dir.link_new(&temp, &dir, name);
        dir.unlink(&temp).ok();
        if placed.as_ref().is_ok_and(|p| *p) {
            dir.sync().ok();
        }
        placed
    }

    /// Replaces the file at `rel` with `bytes`, only while its bytes still hash to `own`:
    /// `Ok(false)` otherwise, with nothing changed.
    fn replace_own(&self, rel: &str, own: &str, bytes: &[u8]) -> io::Result<bool> {
        let max = NOTE_BODY_MAX + HEADER_SLACK;
        self.replace_within(rel, own, bytes, max, split(rel).1)
    }

    /// [`Vault::replace_own`] for a file of at most `max` bytes, leaving it with the permissions
    /// of the file `like` in the same folder.
    fn replace_within(
        &self,
        rel: &str,
        own: &str,
        bytes: &[u8],
        max: usize,
        like: &str,
    ) -> io::Result<bool> {
        let (dir, name) = self.parent(rel, false)?;
        // Gone or no file: nothing here is this device's to replace.
        if !matches!(dir.stat(name)?, Some(st) if st.kind == Kind::File) {
            return Ok(false);
        }
        let temp = Self::temp(&dir, bytes, Some(like))?;
        let replaced = dir.read_small(name, max).and_then(|now| {
            if now.is_none_or(|b| sha256_hex(&b) != own) {
                return Ok(false);
            }
            dir.rename(&temp, &dir, name).map(|()| true)
        });
        if !matches!(replaced, Ok(true)) {
            dir.unlink(&temp).ok();
            return replaced;
        }
        dir.sync().ok();
        Ok(true)
    }

    /// Removes the file at `rel`, only while it is the regular file whose bytes hash to `own`.
    fn remove_own(&self, rel: &str, own: &str) -> io::Result<bool> {
        let (dir, name) = self.parent(rel, false)?;
        let Some(st) = dir.stat(name)? else {
            return Ok(false);
        };
        if st.kind != Kind::File
            || !dir
                .read_small(name, NOTE_BODY_MAX + HEADER_SLACK)?
                .is_some_and(|b| sha256_hex(&b) == own)
        {
            return Ok(false);
        }
        crate::store_fs::remove_listed(&dir, name, st.id)
    }

    /// Gives the file at `from`, while its bytes hash to `own`, the name `to`, where nothing
    /// may be yet, then lets go of `from`. `Ok(false)` with nothing changed otherwise.
    fn move_own(&self, from: &str, own: &str, to: &str) -> io::Result<bool> {
        let (from_dir, from_name) = self.parent(from, false)?;
        let Some(st) = from_dir.stat(from_name)? else {
            return Ok(false);
        };
        if st.kind != Kind::File
            || !from_dir
                .read_small(from_name, NOTE_BODY_MAX + HEADER_SLACK)?
                .is_some_and(|b| sha256_hex(&b) == own)
        {
            return Ok(false);
        }
        let (to_dir, to_name) = self.parent(to, true)?;
        if !from_dir.link_new(from_name, &to_dir, to_name)? {
            return Ok(false);
        }
        if from_dir.stat(from_name)?.is_some() {
            crate::store_fs::remove_listed(&from_dir, from_name, st.id)?;
        }
        to_dir.sync().ok();
        Ok(true)
    }
}

/// Removes temp files of ours an interrupted write left in `dir`. They are never a note's file:
/// a note's name ends in `.md`.
fn sweep_temps(dir: &Dir) {
    let Ok(names) = dir.names() else { return };
    let now = std::time::SystemTime::now();
    for name in names {
        if !(name.starts_with(TEMP_PREFIX) && name.ends_with(TEMP_SUFFIX)) {
            continue;
        }
        let Ok(Some(st)) = dir.stat(&name) else {
            continue;
        };
        let old = st
            .modified
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|age| age >= TEMP_SETTLE);
        if st.kind == Kind::File && old {
            crate::store_fs::remove_listed(dir, &name, st.id).ok();
        }
    }
}

/// A name for a conflict copy beside `name`: `<stem>.conflict.md`, then `<stem>.conflict-2.md`
/// and on, its stem shortened to keep the name within what a disk takes.
fn copy_name(name: &str, n: usize) -> String {
    let stem = name
        .len()
        .checked_sub(3)
        .filter(|&at| name.is_char_boundary(at) && name[at..].eq_ignore_ascii_case(".md"))
        .map_or(name, |at| &name[..at]);
    let tail = if n == 1 {
        ".conflict.md".to_string()
    } else {
        format!(".conflict-{n}.md")
    };
    let mut cut = stem.len().min(255 - tail.len());
    while !stem.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}{tail}", &stem[..cut])
}

fn io_err(e: io::Error) -> EngineError {
    EngineError::Io(e)
}

struct Writer<'a> {
    storage: &'a Storage,
    vault_dir: &'a Path,
    vault: Vault,
    out: NoteFilesOutcome,
}

/// What became of one note's file.
enum Done {
    /// Dealt with: written, recorded, kept or reported.
    Settled,
    /// Not dealt with; the next sync or open tries again.
    Retry,
    /// Left as it was, with no record of it: looked at again only once the note or the file
    /// (as seen here) changes.
    Left(Looked),
}

fn nanos(t: std::time::SystemTime) -> Option<i64> {
    t.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_nanos()).ok())
}

/// Whether `rel` may be looked up in the vault at all: a plain path that stays inside it.
fn resolvable(vault: &Path, rel: &str) -> bool {
    notes::note_path_is_plain(rel) && notes::note_file(vault, rel).is_ok()
}

/// Brings notes' files in line with their synced rows: those another device changed, those with
/// no record at their path (arrived before this version, or interrupted), and those that moved;
/// and reports the files of notes deleted elsewhere. Whether a note's body won a conflict over
/// an edit made here is read from the database, where the apply recorded it.
pub(crate) async fn bring_in(storage: &Storage, vault: &Path) -> Result<NoteFilesOutcome> {
    let mut w = Writer {
        storage,
        vault_dir: vault,
        vault: Vault::open(vault).map_err(io_err)?,
        out: NoteFilesOutcome::default(),
    };
    for rec in storage.orphaned_note_files().await? {
        w.left_after_delete(&rec).await?;
    }
    let all = storage.note_files().await?;
    let owners = crate::storage::file_owners(all.iter().map(|n| (n.id, n.file_path.as_str())));
    let mut work = storage.notes_to_write().await?;
    for (id, path, looked) in storage.looked_notes().await? {
        if resolvable(vault, &path) && w.seen(&path) != looked {
            work.push(id);
        }
    }
    for id in work {
        match w.note(id, &owners).await? {
            Done::Settled => storage.note_file_done(id).await?,
            Done::Retry => {}
            Done::Left(seen) => {
                if let Some(note) = storage.note_to_write(id).await? {
                    storage.note_file_looked(id, &note.file_path, seen).await?;
                }
                storage.note_file_done(id).await?;
            }
        }
    }
    storage.forget_gone_due().await?;
    settle_notices(storage, vault).await?;
    Ok(w.out)
}

/// Records, for every note with no record at its path whose file holds the body the index
/// holds, that the file is this device's own; one that holds other text is recorded as looked
/// at. Run before a sync applies anything, so a note whose file predates these records is known
/// as this device's own when its text next arrives.
pub(crate) async fn take_stock(storage: &Storage, vault_dir: &Path) -> Result<()> {
    let w = Writer {
        storage,
        vault_dir,
        vault: Vault::open(vault_dir).map_err(io_err)?,
        out: NoteFilesOutcome::default(),
    };
    let all = storage.note_files().await?;
    let owners = crate::storage::file_owners(all.iter().map(|n| (n.id, n.file_path.as_str())));
    for (id, path, title, body) in storage.unrecorded_note_files().await? {
        if !owners.contains(&id)
            || !resolvable(vault_dir, &path)
            || notes::check_body_size(&body).is_err()
        {
            continue;
        }
        let seen = w.seen(&path);
        if seen.is_none() {
            continue;
        }
        let text = match w.vault.read(&path, NOTE_BODY_MAX + HEADER_SLACK) {
            Ok(bytes) => bytes.and_then(|b| String::from_utf8(b).ok()),
            Err(_) => continue,
        };
        match text {
            Some(text) if notes::note_body(&text).trim_end() == body.trim_end() => {
                storage
                    .record_note_file(
                        &path,
                        id,
                        &title,
                        Some(&sha256_hex(text.as_bytes())),
                        &body_sha256(&body),
                    )
                    .await?;
            }
            _ => storage.note_file_looked(id, &path, seen).await?,
        }
    }
    Ok(())
}

/// Drops the notices the reader has settled by removing the file each is about.
pub(crate) async fn settle_notices(storage: &Storage, vault_dir: &Path) -> Result<()> {
    let vault = Vault::open(vault_dir).map_err(io_err)?;
    for notice in storage.note_file_notices().await? {
        if matches!(vault.stat(notice.settled_by()), Ok(None)) {
            storage.forget_note_file_notice(notice.id).await?;
        }
    }
    Ok(())
}

impl Writer<'_> {
    /// What is at `rel` as [`Looked`] records it.
    fn seen(&self, rel: &str) -> Looked {
        match self.vault.stat(rel) {
            Ok(Some(st)) => Some((
                i64::try_from(st.len).unwrap_or(i64::MAX),
                st.modified.and_then(nanos),
            )),
            _ => None,
        }
    }

    fn unwritten(&mut self, note_id: i64, reason: UnwrittenReason) {
        self.out
            .unwritten
            .push(NoteFileUnwritten { note_id, reason });
    }

    fn refused(&mut self, note_id: i64, e: &io::Error) -> Done {
        tracing::debug!(note_id, error = %e, "a note's file was not written");
        let reason = match e.raw_os_error() {
            #[cfg(unix)]
            Some(code)
                if code == nix::errno::Errno::ELOOP as i32
                    || code == nix::errno::Errno::ENOTDIR as i32 =>
            {
                UnwrittenReason::NotAFile
            }
            _ if e.kind() == io::ErrorKind::NotADirectory => UnwrittenReason::NotAFile,
            _ => UnwrittenReason::Refused,
        };
        self.unwritten(note_id, reason);
        Done::Retry
    }

    /// Reports the file of a note deleted elsewhere as left, whoever's it was.
    async fn left_after_delete(&mut self, rec: &NoteFileRecord) -> Result<()> {
        let there = resolvable(self.vault_dir, &rec.path)
            && matches!(self.vault.stat(&rec.path), Ok(Some(st)) if st.kind == Kind::File);
        if there {
            let notice = self
                .storage
                .put_note_file_notice(
                    NoteFileNoticeKind::LeftAfterDelete,
                    None,
                    &rec.title,
                    &rec.path,
                    None,
                    None,
                )
                .await?;
            self.out.attention.push(notice);
        }
        self.storage.forget_note_file(&rec.path).await
    }

    /// Whether the file at `rel`, holding `text`, is this device's own as `rec` records it:
    /// its bytes, or its body under a header the reader edited.
    fn own(rec: Option<&NoteFileRecord>, text: &str) -> bool {
        let Some(rec) = rec.filter(|r| r.file_sha256.is_some()) else {
            return false;
        };
        rec.file_sha256.as_deref() == Some(&sha256_hex(text.as_bytes()))
            || body_sha256(&notes::note_body(text)) == rec.body_sha256
    }

    /// `text` with its header's `kind:` set to the row's `kind`, when it names another kind.
    fn kind_in_step(text: &str, kind: &str) -> Option<String> {
        let named = notes::header_kind(text)?;
        if named
            .as_str()
            .eq_ignore_ascii_case(notes::NoteKind::from_stored(kind).as_str())
        {
            return None;
        }
        notes::with_kind(text, kind)
    }

    /// The file a note leaves behind when it moves: moved along when it is this device's own,
    /// else left and reported. One the reader removed stays removed at the new path too.
    async fn left_after_move(&mut self, note: &NoteToWrite, rec: &NoteFileRecord) -> Result<()> {
        let st = match self.vault.stat(&rec.path) {
            Ok(Some(st)) => st,
            Ok(None) => {
                if rec.file_sha256.is_some()
                    && self
                        .storage
                        .note_file_record(&note.file_path, note.id)
                        .await?
                        .is_none()
                {
                    self.storage
                        .record_note_file(
                            &note.file_path,
                            note.id,
                            &note.title,
                            rec.file_sha256.as_deref(),
                            &rec.body_sha256,
                        )
                        .await?;
                }
                return self.storage.forget_note_file(&rec.path).await;
            }
            Err(e) => {
                self.refused(note.id, &e);
                return Ok(());
            }
        };
        let text = self
            .vault
            .read(&rec.path, NOTE_BODY_MAX + HEADER_SLACK)
            .map_err(io_err)?
            .and_then(|b| String::from_utf8(b).ok())
            .filter(|_| st.kind == Kind::File);
        if let Some(text) = text.filter(|t| Self::own(Some(rec), t)) {
            let sha = sha256_hex(text.as_bytes());
            let moved = match self.vault.stat(&note.file_path) {
                Ok(None) => self.vault.move_own(&rec.path, &sha, &note.file_path),
                Ok(Some(_)) => self.vault.remove_own(&rec.path, &sha).map(|_| false),
                Err(e) => Err(e),
            };
            match moved {
                Ok(true) => {
                    self.storage
                        .record_note_file(
                            &note.file_path,
                            note.id,
                            &note.title,
                            Some(&sha),
                            &rec.body_sha256,
                        )
                        .await?;
                }
                Ok(false) => {}
                Err(e) => {
                    self.refused(note.id, &e);
                    return Ok(());
                }
            }
            return self.storage.forget_note_file(&rec.path).await;
        }
        let notice = self
            .storage
            .put_note_file_notice(
                NoteFileNoticeKind::LeftAfterMove,
                Some(note.id),
                &note.title,
                &rec.path,
                None,
                Some(&note.file_path),
            )
            .await?;
        self.out.attention.push(notice);
        self.storage.forget_note_file(&rec.path).await
    }

    /// A whole file for `note`: the frontmatter `create_note` writes, from the row, then `body`.
    async fn generated(&self, note: &NoteToWrite, body: &str) -> Result<String> {
        let book = match note.book_id {
            Some(id) => self.storage.get_book(id).await?,
            None => None,
        };
        let created = time::OffsetDateTime::from_unix_timestamp(note.created_at)
            .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
            .format(&time::format_description::well_known::Rfc3339)?;
        let header = notes::frontmatter(
            book.as_ref(),
            note.reading_id,
            note.highlight_id,
            note.page,
            note.location.as_deref(),
            &note.kind,
            &created,
        );
        Ok(format!("{header}{}\n", body.trim_end()))
    }

    async fn note(&mut self, id: i64, owners: &HashSet<i64>) -> Result<Done> {
        let Some(note) = self.storage.note_to_write(id).await? else {
            return Ok(Done::Settled);
        };
        let due = self.storage.note_file_due(id).await?;
        if !owners.contains(&id) || !resolvable(self.vault_dir, &note.file_path) {
            return Ok(Done::Left(None));
        }
        let Some(body) = note.body.clone() else {
            return Ok(Done::Left(None));
        };
        if notes::check_body_size(&body).is_err() {
            self.unwritten(id, UnwrittenReason::TooLarge);
            return Ok(Done::Left(self.seen(&note.file_path)));
        }
        for rec in self
            .storage
            .note_files_elsewhere(id, &note.file_path)
            .await?
        {
            self.left_after_move(&note, &rec).await?;
        }
        let rec = self.storage.note_file_record(&note.file_path, id).await?;
        match self.vault.stat(&note.file_path) {
            Err(e) => Ok(self.refused(id, &e)),
            Ok(None) => {
                // A file this device wrote or read in and that is gone was removed by the reader.
                if rec.as_ref().is_some_and(|r| r.file_sha256.is_some()) {
                    return Ok(Done::Settled);
                }
                let content = self.generated(&note, &body).await?;
                match self.vault.place_new(&note.file_path, content.as_bytes()) {
                    Ok(true) => {
                        self.storage
                            .record_note_file(
                                &note.file_path,
                                id,
                                &note.title,
                                Some(&sha256_hex(content.as_bytes())),
                                &body_sha256(&body),
                            )
                            .await?;
                        self.out.written.push(id);
                        Ok(Done::Settled)
                    }
                    Ok(false) => self.present(&note, &body, rec.as_ref(), due).await,
                    Err(e) => Ok(self.refused(id, &e)),
                }
            }
            Ok(Some(st)) if st.kind != Kind::File => {
                self.unwritten(id, UnwrittenReason::NotAFile);
                Ok(match due {
                    Some(_) => Done::Retry,
                    None => Done::Left(self.seen(&note.file_path)),
                })
            }
            Ok(Some(_)) => self.present(&note, &body, rec.as_ref(), due).await,
        }
    }

    /// Replaces this device's own copy of `note`, whose file hashes to `sha`, with `updated`, the
    /// same body under a header naming the note's kind.
    async fn follow_kind(
        &mut self,
        note: &NoteToWrite,
        sha: &str,
        updated: &str,
        incoming: &str,
    ) -> Result<Done> {
        Ok(
            match self
                .vault
                .replace_own(&note.file_path, sha, updated.as_bytes())
            {
                Ok(true) => {
                    self.storage
                        .record_note_file(
                            &note.file_path,
                            note.id,
                            &note.title,
                            Some(&sha256_hex(updated.as_bytes())),
                            incoming,
                        )
                        .await?;
                    self.out.written.push(note.id);
                    Done::Settled
                }
                Ok(false) => Done::Retry,
                Err(e) => self.refused(note.id, &e),
            },
        )
    }

    /// A note whose path holds a file already. `due` is `Some(contested)` for a note another
    /// device changed.
    async fn present(
        &mut self,
        note: &NoteToWrite,
        body: &str,
        rec: Option<&NoteFileRecord>,
        due: Option<bool>,
    ) -> Result<Done> {
        let id = note.id;
        let incoming = body_sha256(body);
        let contested = due == Some(true);
        let text = match self
            .vault
            .read(&note.file_path, NOTE_BODY_MAX + HEADER_SLACK)
        {
            Ok(bytes) => bytes.and_then(|b| String::from_utf8(b).ok()),
            Err(e) => return Ok(self.refused(id, &e)),
        };
        if let Some(text) = &text {
            let on_disk = notes::note_body(text);
            let sha = sha256_hex(text.as_bytes());
            if on_disk.trim_end() == body.trim_end() {
                // The kind changed on another device: this device's own copy's header follows it.
                if Self::own(rec, text)
                    && !contested
                    && let Some(updated) = Self::kind_in_step(text, &note.kind)
                {
                    return self.follow_kind(note, &sha, &updated, &incoming).await;
                }
                if rec.is_none_or(|r| {
                    r.file_sha256.as_deref() != Some(&sha) || r.body_sha256 != incoming
                }) {
                    self.storage
                        .record_note_file(&note.file_path, id, &note.title, Some(&sha), &incoming)
                        .await?;
                }
                return Ok(Done::Settled);
            }
            if Self::own(rec, text) && !contested {
                // The body is this device's; a header the reader edited is kept, but for the kind.
                let updated = notes::with_body(text, body);
                let updated = Self::kind_in_step(&updated, &note.kind).unwrap_or(updated);
                // Under the write lock a save from a base holds from its read to its write, so
                // neither replaces the file between the other's check and its rename.
                let mut tx = begin::write(self.storage.pool()).await?;
                #[cfg(test)]
                {
                    let pause = REPLACE_PAUSE
                        .lock()
                        .unwrap()
                        .take_if(|(path, ..)| *path == note.file_path);
                    if let Some((_, reached, release)) = pause {
                        let _ = reached.send(());
                        let _ = release.await;
                    }
                }
                return Ok(
                    match self
                        .vault
                        .replace_own(&note.file_path, &sha, updated.as_bytes())
                    {
                        Ok(true) => {
                            record_note_file_in(
                                &mut tx,
                                &note.file_path,
                                id,
                                &note.title,
                                Some(&sha256_hex(updated.as_bytes())),
                                &incoming,
                            )
                            .await?;
                            tx.commit().await?;
                            self.out.written.push(id);
                            Done::Settled
                        }
                        // The reader saved meanwhile; the next sync looks again.
                        Ok(false) => Done::Retry,
                        Err(e) => self.refused(id, &e),
                    },
                );
            }
        }
        if !contested && rec.is_some_and(|r| r.body_sha256 == incoming) {
            // Nothing arrived since: the reader's edit is read in as any edit is.
            return Ok(Done::Settled);
        }
        if rec.is_none() && due.is_none() {
            return Ok(Done::Left(self.seen(&note.file_path)));
        }
        let copy_content = self.generated(note, body).await?;
        let copy = match self.write_copy(&note.file_path, &copy_content).await {
            Ok(copy) => copy,
            Err(e) => return Ok(self.refused(id, &e)),
        };
        let notice = self
            .storage
            .put_note_file_notice(
                NoteFileNoticeKind::Conflict,
                Some(id),
                &note.title,
                &note.file_path,
                Some((&copy, &sha256_hex(copy_content.as_bytes()))),
                None,
            )
            .await?;
        self.out.attention.push(notice);
        let was_own = rec.is_some_and(|r| r.file_sha256.is_some());
        match text {
            // The reader's edit is the note's text again, and is sent by the next sync.
            Some(text) if was_own => {
                notes::take_in(self.storage, id, &note.file_path, &note.title, &text).await?;
            }
            _ => {
                self.storage
                    .record_note_file(&note.file_path, id, &note.title, None, &incoming)
                    .await?;
            }
        }
        Ok(Done::Settled)
    }

    /// Writes `content` beside the file at `rel` as its conflict copy, over an earlier copy only
    /// while that is still this device's own; the copy's path.
    async fn write_copy(&self, rel: &str, content: &str) -> io::Result<String> {
        let sha = sha256_hex(content.as_bytes());
        let earlier = self
            .storage
            .conflict_copy_of(rel)
            .await
            .map_err(io::Error::other)?;
        let (dir, name) = split(rel);
        let max = NOTE_BODY_MAX + HEADER_SLACK;
        if let Some((path, own)) = earlier {
            match self.vault.read(&path, max)? {
                // Even with the same text: the note may have been made private since.
                Some(bytes)
                    if sha256_hex(&bytes) == own
                        && self.vault.replace_within(
                            &path,
                            &own,
                            content.as_bytes(),
                            max,
                            name,
                        )? =>
                {
                    return Ok(path);
                }
                Some(bytes) if sha256_hex(&bytes) == sha => return Ok(path),
                _ => {}
            }
        }
        for n in 1..=COPY_TRIES {
            let copy_name = copy_name(name, n);
            let path = if dir.is_empty() {
                copy_name
            } else {
                format!("{dir}/{copy_name}")
            };
            if self
                .vault
                .place_like(&path, content.as_bytes(), Some(name))?
            {
                return Ok(path);
            }
            if self
                .vault
                .read(&path, NOTE_BODY_MAX + HEADER_SLACK)?
                .is_some_and(|b| sha256_hex(&b) == sha)
            {
                return Ok(path);
            }
        }
        Err(io::Error::other("no free name for a conflict copy"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_replaced_moved_or_removed_only_while_its_bytes_are_the_ones_named() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("eliot")).unwrap();
        let rel = "eliot/prelude.md";
        let path = root.path().join(rel);
        std::fs::write(&path, "the reader's edit\n").unwrap();
        let vault = Vault::open(root.path()).unwrap();
        let earlier = sha256_hex(b"what this device wrote\n");

        assert!(!vault.replace_own(rel, &earlier, b"arrived\n").unwrap());
        assert!(!vault.move_own(rel, &earlier, "eliot/moved.md").unwrap());
        assert!(!vault.remove_own(rel, &earlier).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "the reader's edit\n"
        );
        assert!(!root.path().join("eliot/moved.md").exists());
        assert_eq!(
            std::fs::read_dir(root.path().join("eliot"))
                .unwrap()
                .count(),
            1,
            "a temp file was left"
        );

        let own = sha256_hex(b"the reader's edit\n");
        assert!(vault.replace_own(rel, &own, b"arrived\n").unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "arrived\n");
        assert!(!vault.place_new(rel, b"again\n").unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "arrived\n");
    }

    #[cfg(unix)]
    #[test]
    fn placing_by_rename_on_a_disk_without_links_never_replaces_a_name() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("taken.md"), "the reader's").unwrap();
        std::os::unix::fs::symlink(root.path().join("nowhere"), root.path().join("link.md"))
            .unwrap();
        let dir = Dir::open_root(root.path()).unwrap();
        for (temp, to) in [("a.tmp", "taken.md"), ("b.tmp", "link.md")] {
            std::fs::write(root.path().join(temp), "arrived").unwrap();
            assert!(!dir.rename_new(temp, &dir, to).unwrap(), "{to}");
        }
        assert_eq!(
            std::fs::read_to_string(root.path().join("taken.md")).unwrap(),
            "the reader's"
        );
        assert!(std::fs::symlink_metadata(root.path().join("link.md")).is_ok());
        assert!(dir.rename_new("a.tmp", &dir, "free.md").unwrap());
        assert_eq!(
            std::fs::read_to_string(root.path().join("free.md")).unwrap(),
            "arrived"
        );
        assert!(!root.path().join("a.tmp").exists());
    }

    #[test]
    fn a_copy_is_named_beside_its_file_and_never_as_a_note() {
        assert_eq!(copy_name("prelude.md", 1), "prelude.conflict.md");
        assert_eq!(copy_name("Prelude.MD", 3), "Prelude.conflict-3.md");
        let long = format!("{}.md", "é".repeat(126));
        for n in [1, 2, 100] {
            let name = copy_name(&long, n);
            assert!(name.len() <= 255, "{n}: {}", name.len());
            assert!(notes::is_conflict_copy_name(&name), "{name}");
            assert!(
                !notes::note_path_is_plain(&format!("notes/{name}")),
                "{name}"
            );
        }
        assert!(!notes::is_conflict_copy_name("prelude.md"));
        assert!(!notes::is_conflict_copy_name("conflict.md"));
        assert!(!notes::is_conflict_copy_name("x.conflict-.md"));
        assert!(!notes::is_conflict_copy_name("x.conflicts.md"));
    }
}
