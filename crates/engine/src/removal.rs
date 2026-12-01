//! Removing a book puts it in Recently deleted: its row and everything of it stay, hidden from
//! the library, on every device, until it is restored or its 30 days are over.

use crate::Engine;
use crate::diagnostic::Diagnostic;
use crate::error::{EngineError, Result};
use crate::storage::RemovedBook;

impl Engine {
    /// This device's time for counting removals, in unix seconds.
    pub(crate) fn removal_now(&self) -> i64 {
        let now = crate::storage::now_unix();
        #[cfg(test)]
        let now = now + self.clock_ahead.load(std::sync::atomic::Ordering::Relaxed);
        now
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
        Ok(Some(Diagnostic::book_restored(book_id, &title)))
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
        if !self.storage.is_removed(book_id).await? {
            return Ok(None);
        }
        if added && !dry_run {
            self.storage
                .newer_work_on(book_id, self.removal_now())
                .await?;
        }
        let title = self.removed_title(book_id).await?;
        Ok(Some(Diagnostic::book_in_recently_deleted(
            book_id, &title, added,
        )))
    }

    /// [`Engine::pulled_into`] for each book a KOReader pull wrote to, said in its warnings.
    pub(crate) async fn koreader_pulled(
        &self,
        stats: &crate::koreader::BookImportStats,
        dry_run: bool,
        warnings: &mut Vec<Diagnostic>,
    ) -> Result<()> {
        let added = stats.inserted + stats.updated + stats.flashcards > 0;
        if let Some(said) = self.pulled_into(stats.book_id, added, dry_run).await? {
            warnings.push(said);
        }
        Ok(())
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

    /// Refuses a write to a book in Recently deleted that only a reader who sees the book would
    /// make: progress, a reading, a card, a copy, a place on a list, a new note about it. Notes
    /// already written stay notes and can be edited. Pulls from a reader's device and other
    /// devices' syncs are not refused: they did not know.
    pub(crate) async fn refuse_removed(&self, book_id: i64) -> Result<()> {
        if self.storage.is_removed(book_id).await? {
            return Err(EngineError::InvalidInput(format!(
                "book id {book_id} is in Recently deleted; restore it to change it"
            )));
        }
        Ok(())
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
