//! A long run of writes committed a chunk at a time, so each commit's cost is paid once per
//! chunk. Every statement of a [`Chunk`]'s storage runs on a connection of its own, inside a
//! write transaction that commits only at [`Chunk::commit`]; a write transaction begun inside it
//! is a savepoint of it ([`Storage::begin_write`]). The writes are in units, each kept whole or
//! not at all: [`Chunk::unit_done`] ends one, [`Chunk::undo_unit`] undoes the one not ended. A
//! chunk dropped before it commits closes its connection, which leaves what the last commit
//! left, as a crash does.

use std::time::{Duration, Instant};

use sqlx::sqlite::SqlitePoolOptions;
use sqlx::{Database, Sqlite, Transaction, TransactionManager};

use super::{Storage, begin};
use crate::error::Result;

type Manager = <Sqlite as Database>::TransactionManager;

pub(crate) struct Chunk {
    storage: Storage,
    begun: Option<Instant>,
}

impl Storage {
    /// A chunk of writes, begun. Where this storage has one connection, an in-memory database
    /// no other connection sees, each write commits by itself as it would outside a chunk.
    pub(crate) async fn chunk(&self) -> Result<Chunk> {
        if self.pool.options().get_max_connections() == 1 {
            return Ok(Chunk {
                storage: self.clone(),
                begun: None,
            });
        }
        let pool = super::telling_commits(SqlitePoolOptions::new(), &self.commits)
            .max_connections(1)
            // Closing the connection rolls the chunk back.
            .max_lifetime(None)
            .idle_timeout(None)
            .connect_with((*self.pool.connect_options()).clone())
            .await?;
        let mut chunk = Chunk {
            storage: Storage {
                pool,
                pinned: true,
                commits: self.commits.clone(),
                watcher: self.watcher.clone(),
                #[cfg(test)]
                clock_ahead: self.clock_ahead.clone(),
                imports: self.imports.clone(),
            },
            begun: None,
        };
        chunk.lock_next().await?;
        Ok(chunk)
    }

    /// A write transaction: one of its own, or within a [`Chunk`], a savepoint of the chunk's.
    pub(crate) async fn begin_write(&self) -> Result<Transaction<'static, Sqlite>> {
        Ok(if self.pinned {
            begin::within(&self.pool).await?
        } else {
            begin::write(&self.pool).await?
        })
    }
}

impl Chunk {
    pub(crate) fn storage(&self) -> &Storage {
        &self.storage
    }

    /// Whether the chunk's writes are in a transaction of their own, which takes the write lock.
    pub(crate) fn holds_lock(&self) -> bool {
        self.storage.pinned
    }

    /// How long the chunk has held the write lock; zero once committed.
    pub(crate) fn age(&self) -> Duration {
        self.begun.map_or(Duration::ZERO, |b| b.elapsed())
    }

    /// Takes the write lock for the next chunk, and begins its first unit.
    pub(crate) async fn lock_next(&mut self) -> Result<()> {
        if self.storage.pinned && self.begun.is_none() {
            let mut conn = self.storage.pool.acquire().await?;
            begin::write_by_hand(&mut conn).await?;
            self.begun = Some(Instant::now());
            begin::savepoint_by_hand(&mut conn).await?;
        }
        Ok(())
    }

    /// Ends a unit, kept with the chunk, and begins the next.
    pub(crate) async fn unit_done(&mut self) -> Result<()> {
        if self.begun.is_some() {
            let mut conn = self.storage.pool.acquire().await?;
            while Manager::get_transaction_depth(&conn) > 1 {
                Manager::commit(&mut conn).await?;
            }
            begin::savepoint_by_hand(&mut conn).await?;
        }
        Ok(())
    }

    /// Undoes what the unit not yet ended wrote.
    pub(crate) async fn undo_unit(&mut self) -> Result<()> {
        if self.begun.is_some() {
            let mut conn = self.storage.pool.acquire().await?;
            while Manager::get_transaction_depth(&conn) > 1 {
                Manager::rollback(&mut conn).await?;
            }
        }
        Ok(())
    }

    /// Commits what the chunk wrote and lets the write lock go, until [`Chunk::lock_next`].
    pub(crate) async fn commit(&mut self) -> Result<()> {
        if self.begun.is_some() {
            let mut conn = self.storage.pool.acquire().await?;
            while Manager::get_transaction_depth(&conn) > 0 {
                Manager::commit(&mut conn).await?;
            }
            self.begun = None;
        }
        Ok(())
    }

    /// Lets the chunk go; what it wrote since its last commit is undone.
    pub(crate) async fn close(self) {
        if self.storage.pinned {
            self.storage.pool.close().await;
        }
    }
}
