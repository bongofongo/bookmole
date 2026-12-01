//! Book files' rows held away from the sync kernel's transfer runs while the book store cannot be
//! used, so that they are neither tried nor set aside and the first run once it is back takes
//! them up. The kernel offers a store no "not now" answer: every answer sets a row aside.
//!
//! `fongo_client_uploads` and `fongo_client_downloads` are the kernel's private queue tables. A
//! hold relies on how the kernel's upload `lease` and download `claim` leave alone a row another
//! run holds whose lease has not run out. Check this again at every move of the kernel pin, and
//! remove the hold once the kernel offers a store a "not now" answer.
//!
//! What a hold may do, and nothing more:
//! - Take a row only while no one holds it (`lease_owner IS NULL`), in one statement inside a
//!   write-first transaction: never one whose lease merely ran out, which may be a stalled run's
//!   that would then keep its partial file and progress against a new holder.
//! - Let go only of rows it still holds, back to NULL, leaving `lease_until` as the kernel's own
//!   release does.
//! - Write no other column of those tables.
//!
//! Its owner is longer than the 16 random bytes the kernel's runs name themselves by, so the
//! kernel never takes it for its own. A hold a crash leaves ends when its hour passes: the kernel
//! then sees a lease run out of a run that will not come back. A download row's claim then gives
//! the row a fresh token with no progress, whether or not the row had a token before, and an
//! upload's lease takes the row as it is; neither keeps anything of the hold's.

use fongo_sync_client::protocol::{FileRef, LibraryId};
use sqlx::Connection;
use sqlx::sqlite::SqliteConnection;

use crate::error::{EngineError, Result};

/// How every hold's owner begins.
pub(crate) const PREFIX: &[u8] = b"bookmole-store-hold:";
/// How long a hold lasts if the run that took it never lets go.
const HOLD_SECS: u64 = 60 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Queue {
    Uploads,
    Downloads,
}

impl Queue {
    fn table(self) -> &'static str {
        match self {
            Queue::Uploads => "fongo_client_uploads",
            Queue::Downloads => "fongo_client_downloads",
        }
    }
}

/// One run's hold.
pub(crate) struct Hold {
    owner: Vec<u8>,
}

async fn exists(conn: &mut SqliteConnection, table: &str) -> Result<bool> {
    let found: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?")
            .bind(table)
            .fetch_optional(&mut *conn)
            .await?;
    Ok(found.is_some())
}

impl Hold {
    pub(crate) fn new() -> Result<Hold> {
        let random = fongo_sync_client::protocol::random_request_nonce()
            .map_err(|_| EngineError::Other("no randomness for a hold".into()))?;
        let mut owner = PREFIX.to_vec();
        owner.extend_from_slice(&random);
        Ok(Hold { owner })
    }

    #[cfg(test)]
    pub(crate) fn owner(&self) -> &[u8] {
        &self.owner
    }

    /// Takes the rows of `files` in `queue` that no one holds; how many it took.
    pub(crate) async fn take(
        &self,
        conn: &mut SqliteConnection,
        library: LibraryId,
        queue: Queue,
        files: &[FileRef],
        now: u64,
    ) -> Result<usize> {
        let table = queue.table();
        let mut tx = conn.begin_with("BEGIN IMMEDIATE").await?;
        if files.is_empty() || !exists(&mut tx, table).await? {
            return Ok(0);
        }
        sqlx::query("CREATE TEMP TABLE IF NOT EXISTS bookmole_held (hash BLOB, size INTEGER)")
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM temp.bookmole_held")
            .execute(&mut *tx)
            .await?;
        for file in files {
            sqlx::query("INSERT INTO temp.bookmole_held (hash, size) VALUES (?, ?)")
                .bind(&file.hash.0[..])
                .bind(i64::try_from(file.size).unwrap_or(i64::MAX))
                .execute(&mut *tx)
                .await?;
        }
        let until = i64::try_from(now.saturating_add(HOLD_SECS)).unwrap_or(i64::MAX);
        let taken = sqlx::query(&format!(
            "UPDATE {table} SET lease_owner = ?1, lease_until = ?2
              WHERE library = ?3 AND lease_owner IS NULL
                AND (hash, size) IN (SELECT hash, size FROM temp.bookmole_held)"
        ))
        .bind(&self.owner)
        .bind(until)
        .bind(&library.0[..])
        .execute(&mut *tx)
        .await?
        .rows_affected();
        sqlx::query("DELETE FROM temp.bookmole_held")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(usize::try_from(taken).unwrap_or(usize::MAX))
    }

    /// Lets go of every row this hold still holds.
    pub(crate) async fn release(
        &self,
        conn: &mut SqliteConnection,
        library: LibraryId,
    ) -> Result<()> {
        for queue in [Queue::Uploads, Queue::Downloads] {
            let table = queue.table();
            if exists(conn, table).await? {
                sqlx::query(&format!(
                    "UPDATE {table} SET lease_owner = NULL WHERE library = ?1 AND lease_owner = ?2"
                ))
                .bind(&library.0[..])
                .bind(&self.owner)
                .execute(&mut *conn)
                .await?;
            }
        }
        Ok(())
    }
}
