//! Removing a book puts it in Recently deleted: its row and everything of it stay, hidden from
//! the library, on every device, until it is restored or its 30 days are over.

use crate::Engine;
use crate::diagnostic::Diagnostic;
use crate::error::{EngineError, Result};
use crate::storage::{GoneBook, LeftBookFile, RemovalNotice, RemovedBook};

/// What removing a file of no book from this device did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedFile {
    /// Where the file was.
    pub path: std::path::PathBuf,
    /// A synced field still names the file, as one may for a record kept from before removals
    /// for good cleared it: the server keeps its copy while one does. Otherwise the server's copy
    /// goes once every device has let go of the file and settled.
    pub still_named: bool,
}

/// Why a file the reader asked to remove was left as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKept {
    /// The bytes at its place are not the recorded ones.
    NotTheRecordedBytes,
    /// A book records the file, or the same bytes or place, again.
    OfABook,
    /// This device does not hold the file.
    NotHere,
    /// Nothing is at its place any more.
    Gone,
}

fn kept(reason: FileKept, message: String) -> EngineError {
    EngineError::FileKept { reason, message }
}

/// Books one step of a removal looks at, each removed in a transaction of its own.
const REMOVAL_STEP: i64 = 50;

/// What [`Engine::delete_book`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovedNow {
    /// The book is gone for good here; other devices follow at their next sync.
    Removed,
    /// The book waits in Recently deleted, asked to go: the library syncs, and a book goes for
    /// good only right after a sync that read the whole log, which could not be had now. It goes
    /// after the next one. Where the server deleted the library (the schedule is stopped by
    /// [`crate::SyncError::LibraryDeleted`]), which it may yet serve again, it waits until this
    /// device moves to a library made anew ([`crate::Engine::remake_sync_library`],
    /// [`crate::Engine::follow_sync_library`]) and goes after the first sync there, or until it
    /// leaves the library, and goes then.
    AfterSync,
    /// Another device brought the book back before this one could remove it, and the sync that
    /// had to come first showed it: it is in the library.
    RestoredElsewhere,
}

impl Engine {
    /// This device's time for counting removals, in unix seconds.
    pub(crate) fn removal_now(&self) -> i64 {
        self.storage.removal_now()
    }

    /// Puts a book in Recently deleted. Its readings, highlights, copies, files, covers and list
    /// places are kept everywhere, and its notes stay notes linked to it; restoring it from any
    /// device brings it all back. Removing a book already there changes nothing.
    pub async fn remove_book(&self, id: i64) -> Result<RemovedBook> {
        let now = self.removal_now();
        self.storage.remove_book(id, now).await?;
        self.storage
            .book_removal(id, now)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("book id {id}")))
    }

    /// Removes for good every book due by this device's count: 30 days after it learned of the
    /// removal or of newer work, or asked to go now. One book per transaction, and a book's cover
    /// file no other book uses is removed from disk, as covers always were; nothing else is.
    /// Called only with the data directory's sync lock held, right after a sync that read the
    /// whole log, or for a library that does not sync.
    pub(crate) async fn remove_due(&self) -> Result<Vec<GoneBook>> {
        let now = self.removal_now();
        self.storage.settle_removals(now).await?;
        let mut gone = Vec::new();
        let mut after = 0;
        loop {
            let due = self.storage.due_removals(now, after, REMOVAL_STEP).await?;
            let Some(&last) = due.last() else { break };
            after = last;
            for id in due {
                if let Some(removed) = self.storage.remove_if_due(id, now).await? {
                    if let Some(cover) = removed.orphaned_cover {
                        crate::drop_cover_file(&cover);
                    }
                    gone.push(removed.book);
                }
            }
        }
        Ok(gone)
    }

    /// Notices of what removals for good did, kept until dismissed, oldest first.
    pub async fn removal_notices(&self) -> Result<Vec<RemovalNotice>> {
        self.storage.removal_notices().await
    }

    /// Forgets a notice of a removal for good. False when there was none of that id.
    pub async fn dismiss_removal_notice(&self, id: i64) -> Result<bool> {
        self.storage.dismiss_removal_notice(id).await
    }

    /// Files of the content store whose book was removed for good. They stay on disk, at
    /// [`Engine::left_book_file_path`], until the reader removes them.
    pub async fn left_book_files(&self) -> Result<Vec<LeftBookFile>> {
        self.storage.left_book_files().await
    }

    /// Removes this device's copy of a file of no book in the book store, as the reader asks: only
    /// a file the store records, belonging to no book, held here, whose bytes are the recorded
    /// ones; anything else is refused ([`EngineError::FileKept`]) and left as it is. Its record
    /// stays, so another device's copy stays listed there.
    pub async fn remove_file_of_no_book(&self, file_id: i64) -> Result<RemovedFile> {
        let file = self
            .storage
            .store_file(file_id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("stored file id {file_id}")))?;
        if file.book_id.is_some() {
            return Err(kept(
                FileKept::OfABook,
                format!(
                    "stored file id {file_id} belongs to a book; only a file of no book is removed"
                ),
            ));
        }
        if self.storage.booked_file_shares(&file).await? {
            return Err(kept(
                FileKept::OfABook,
                format!(
                    "a book's record names the same file as stored file id {file_id}; it is \
                     left as it is"
                ),
            ));
        }
        let location = self.store_location().await?;
        let path = file
            .place
            .as_ref()
            .map(|p| location.root.join(&p.rel_path))
            .ok_or_else(|| {
                kept(
                    FileKept::NotHere,
                    format!("this device does not hold stored file id {file_id}"),
                )
            })?;
        crate::book_store::drop_copy(&self.storage, &location, &file).await?;
        Ok(RemovedFile {
            path,
            still_named: file.content.is_some(),
        })
    }

    /// Removes a file of [`Engine::left_book_files`] from disk, as the reader asks, when its bytes
    /// are the recorded ones; otherwise it is refused ([`EngineError::FileKept`]) and left as it
    /// is. Its record goes with it.
    pub async fn remove_left_book_file(&self, sha256: &str) -> Result<std::path::PathBuf> {
        let file = self
            .storage
            .left_book_files()
            .await?
            .into_iter()
            .find(|f| f.sha256 == sha256)
            .ok_or_else(|| {
                EngineError::NotFound(format!("no file of a removed book has hash {sha256}"))
            })?;
        if self.storage.book_file(sha256).await?.is_some() {
            self.storage.forget_left_book_file(sha256).await?;
            return Err(kept(
                FileKept::OfABook,
                format!("a book records the file {sha256} again; it is left as it is"),
            ));
        }
        let path = self.left_book_file_path(&file);
        let at = path.clone();
        let (sha, size) = (file.sha256.clone(), file.size);
        let ours = tokio::task::spawn_blocking(move || {
            let meta = std::fs::symlink_metadata(&at).ok()?;
            if !meta.file_type().is_file() || i64::try_from(meta.len()).ok()? != size {
                return Some(false);
            }
            Some(crate::files::sha256_of(&at).ok()? == sha)
        })
        .await
        .map_err(|e| EngineError::Other(format!("hash task: {e}")))?;
        match ours {
            Some(true) => {
                std::fs::remove_file(&path)?;
                self.storage.forget_left_book_file(sha256).await?;
                Ok(path)
            }
            Some(false) => Err(kept(
                FileKept::NotTheRecordedBytes,
                format!(
                    "{} is not the recorded file; it is left as it is",
                    path.display()
                ),
            )),
            None => {
                self.storage.forget_left_book_file(sha256).await?;
                Err(kept(
                    FileKept::Gone,
                    format!("{} is no longer there", path.display()),
                ))
            }
        }
    }

    /// Where a file of [`Engine::left_book_files`] lies.
    pub fn left_book_file_path(&self, file: &LeftBookFile) -> std::path::PathBuf {
        crate::files::content_path(&self.config.files_dir, &file.sha256, &file.format)
    }

    /// Brings a book back from Recently deleted, with everything it had. False when it was not
    /// there.
    pub async fn restore_book(&self, id: i64) -> Result<bool> {
        self.storage.restore_book(id).await
    }

    /// Every book in Recently deleted, latest removal first, with the earliest it may go.
    pub async fn removed_books(&self) -> Result<Vec<RemovedBook>> {
        self.storage.removed_books(self.removal_now()).await
    }

    /// The book as it stands in Recently deleted, or `None` when it is in the library. An unknown
    /// book is `NotFound`.
    pub async fn book_removal(&self, id: i64) -> Result<Option<RemovedBook>> {
        let now = self.removal_now();
        if let Some(removed) = self.storage.book_removal(id, now).await? {
            return Ok(Some(removed));
        }
        if self.storage.get_book(id).await?.is_none() {
            return Err(EngineError::NotFound(format!("book id {id}")));
        }
        Ok(None)
    }

    /// An import the reader ran to add books (a Goodreads file, an EPUB, a calibre library)
    /// matched `book_id`: a book in Recently deleted is brought back, and what to say of it is
    /// returned. With `dry_run` nothing is written and the same is said.
    pub(crate) async fn restored_by_import(
        &self,
        book_id: i64,
        dry_run: bool,
    ) -> Result<Option<Diagnostic>> {
        if !self.storage.is_removed(book_id).await? {
            return Ok(None);
        }
        if !dry_run {
            self.storage.restore_book(book_id).await?;
        }
        let title = self.removed_title(book_id).await?;
        Ok(Some(Diagnostic::book_restored(book_id, &title, !dry_run)))
    }

    /// A pull from a reader's device (KOReader, a Kindle, Apple Books) matched `book_id`: a book
    /// in Recently deleted stays there, what was new is kept under it, and, when anything was
    /// (`added`), that is newer work and its 30 days start again. What to say of it is returned.
    pub(crate) async fn pulled_into(
        &self,
        book_id: i64,
        added: bool,
        dry_run: bool,
    ) -> Result<Option<Diagnostic>> {
        self.storage
            .pulled_into(book_id, added, dry_run, self.removal_now())
            .await
    }

    /// [`Engine::pulled_into`] for each book a Kindle clippings file wrote to.
    pub(crate) async fn kindle_pulled(
        &self,
        report: &mut crate::kindle_clippings::KindleClippingsReport,
    ) -> Result<()> {
        for book in &report.books {
            let added = book.inserted + book.updated > 0;
            if let Some(said) = self
                .pulled_into(book.book_id, added, report.dry_run)
                .await?
            {
                report.summary.diagnostics.push(said);
            }
        }
        Ok(())
    }

    /// The books in Recently deleted now, to tell afterwards whether a call brought one back.
    pub(crate) async fn removed_now(&self) -> Result<std::collections::HashSet<i64>> {
        self.storage.removed_book_ids().await
    }

    /// Whether a book of `before` ([`Engine::removed_now`]) is back in the library.
    pub(crate) async fn restored_since(
        &self,
        before: &std::collections::HashSet<i64>,
    ) -> Result<bool> {
        let now = self.storage.removed_book_ids().await?;
        for id in before.difference(&now) {
            if self.storage.get_book(*id).await?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Refuses a write to a book in Recently deleted that only a reader who sees the book would
    /// make: progress, a reading, a card, a copy, a place on a list, a new note about it. Notes
    /// already written stay notes and can be edited. Pulls from a reader's device and other
    /// devices' syncs are not refused: they did not know.
    pub(crate) async fn refuse_removed(&self, book_id: i64) -> Result<()> {
        if self.storage.is_removed(book_id).await? {
            return Err(EngineError::InRecentlyDeleted { book_id });
        }
        Ok(())
    }

    /// [`Engine::refuse_removed`] for the book a copy is of. An unknown copy is left to the
    /// write itself to refuse.
    pub(crate) async fn refuse_removed_copy(&self, copy_id: i64) -> Result<()> {
        match self.storage.get_copy(copy_id).await? {
            Some(copy) => self.refuse_removed(copy.book_id).await,
            None => Ok(()),
        }
    }

    /// [`Engine::refuse_removed`] for the book a reading is of.
    pub(crate) async fn refuse_removed_reading(&self, reading_id: i64) -> Result<()> {
        match self.storage.get_reading(reading_id).await? {
            Some(reading) => self.refuse_removed(reading.book_id).await,
            None => Ok(()),
        }
    }

    async fn removed_title(&self, book_id: i64) -> Result<String> {
        Ok(self
            .storage
            .get_book(book_id)
            .await?
            .map(|b| b.display_title().to_string())
            .unwrap_or_default())
    }
}

#[cfg(test)]
#[path = "removal_tests.rs"]
mod tests;
