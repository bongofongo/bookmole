//! A write dropped part way, as a caller that gives up on it drops it, leaves no transaction
//! behind: what the library's connections do next goes through.

use std::future::Future;
use std::time::Duration;

use sqlx::Connection;

use super::Storage;
use crate::Book;
use crate::error::Result;

/// Longer than any write here takes, and much shorter than the busy timeout a write left holding
/// the lock would make the next one wait out.
const PROMPT: Duration = Duration::from_secs(5);

async fn file_storage() -> (tempfile::TempDir, String, Storage) {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("app.db").display());
    let storage = Storage::open(&url).await.unwrap();
    (dir, url, storage)
}

fn titled(title: &str) -> Book {
    Book {
        title: Some(title.into()),
        ..Default::default()
    }
}

/// Polls `write` `polls` times, letting the connection's own thread run between, and drops it
/// unless it ended first.
async fn dropped_after(write: impl Future, polls: usize) {
    let mut write = std::pin::pin!(write);
    for _ in 0..polls {
        if futures::poll!(write.as_mut()).is_ready() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

/// A write as the engine's writes begin: one that takes the write lock with its first statement.
async fn written_immediately(s: &Storage) -> Result<()> {
    let mut tx = s.pool().begin_with("BEGIN IMMEDIATE").await?;
    sqlx::query("UPDATE books SET title = title WHERE id = -1")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// How many books of `title` another connection sees: only what was committed.
async fn committed(url: &str, title: &str) -> i64 {
    let mut other = sqlx::SqliteConnection::connect(url).await.unwrap();
    sqlx::query_scalar("SELECT count(*) FROM books WHERE title = ?")
        .bind(title)
        .fetch_one(&mut other)
        .await
        .unwrap()
}

/// Writes dropped at many points, from before their transaction began to after it ended, each
/// followed by a write and a read on every connection of the pool: each goes through well within
/// the busy timeout, and what is written is committed. A begin dropped after its `BEGIN` ran but before it returned
/// used to leave its connection in the pool inside the transaction, holding the write lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_dropped_part_way_leaves_the_library_writable() {
    let (_dir, url, s) = file_storage().await;
    for polls in 0..40 {
        dropped_after(written_immediately(&s), polls).await;
        dropped_after(s.upsert_book(&titled("Romola"), None), polls).await;

        let title = format!("Middlemarch {polls}");
        let began = std::time::Instant::now();
        let written = tokio::time::timeout(PROMPT, s.upsert_book(&titled(&title), None)).await;
        let id = match written {
            Ok(Ok(id)) => id,
            other => panic!(
                "the write after {polls} polls: {other:?} in {:?}",
                began.elapsed()
            ),
        };
        assert_eq!(committed(&url, &title).await, 1, "after {polls} polls");
        let mut held = Vec::new();
        for _ in 0..5 {
            let mut conn = s.pool().acquire().await.unwrap();
            let read = tokio::time::timeout(PROMPT, async {
                let mut tx = conn.begin_with("BEGIN IMMEDIATE").await?;
                let title: Option<String> =
                    sqlx::query_scalar("SELECT title FROM books WHERE id = ?")
                        .bind(id)
                        .fetch_one(&mut *tx)
                        .await?;
                tx.commit().await?;
                Ok::<_, sqlx::Error>(title)
            })
            .await;
            match read {
                Ok(Ok(Some(read))) => assert_eq!(read, title),
                other => panic!("a read after {polls} polls: {other:?}"),
            }
            held.push(conn);
        }
    }
}

/// A connection given back inside a transaction that a statement of its own began, which sqlx
/// does not count, is rolled back too: the next write goes through well within the busy timeout.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connection_given_back_inside_a_transaction_it_began_itself_is_rolled_back() {
    let (_dir, url, s) = file_storage().await;
    for (i, begin) in ["BEGIN IMMEDIATE", "SAVEPOINT given_back"]
        .into_iter()
        .enumerate()
    {
        let mut conn = s.pool().acquire().await.unwrap();
        sqlx::query(begin).execute(&mut *conn).await.unwrap();
        sqlx::query("INSERT INTO books (title, created_at, last_modified) VALUES ('Romola', 0, 0)")
            .execute(&mut *conn)
            .await
            .unwrap();
        drop(conn);

        let title = format!("Middlemarch {i}");
        let began = std::time::Instant::now();
        let written = tokio::time::timeout(PROMPT, s.upsert_book(&titled(&title), None)).await;
        assert!(
            matches!(written, Ok(Ok(_))),
            "after {begin}: {written:?} in {:?}",
            began.elapsed()
        );
        assert_eq!(committed(&url, &title).await, 1, "after {begin}");
        assert_eq!(committed(&url, "Romola").await, 0, "after {begin}");
    }
}
