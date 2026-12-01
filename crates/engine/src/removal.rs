//! Removing a book puts it in Recently deleted: its row and everything of it stay, hidden from
//! the library, on every device, until it is restored or its 30 days are over.

use crate::Engine;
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
}
