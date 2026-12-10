//! A write that reads first, made while another connection holds the write lock, waits for it
//! and then succeeds. SQLite calls no busy handler when a transaction that has read asks to
//! write, so such a transaction must take the write lock when it begins.

use std::future::Future;
use std::time::{Duration, Instant};

use sqlx::Connection;

use super::Storage;
use crate::Book;
use crate::copies::{LearnedFrom, NewCopy, Tenure};
use crate::error::Result;

const HELD: Duration = Duration::from_millis(300);

async fn file_storage() -> (tempfile::TempDir, String, Storage) {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("app.db").display());
    let storage = Storage::open(&url).await.unwrap();
    (dir, url, storage)
}

fn book(title: &str, id: Option<i64>, isbn_13: Option<&str>) -> Book {
    Book {
        id,
        title: Some(title.into()),
        isbn_13: isbn_13.map(Into::into),
        ..Default::default()
    }
}

/// Runs `write` while another connection on `url` holds the write lock for [`HELD`]; panics
/// unless it succeeds, and only once the lock is let go.
async fn waits<T: std::fmt::Debug>(
    url: &str,
    what: &str,
    write: impl Future<Output = Result<T>>,
) -> T {
    let mut other = sqlx::SqliteConnection::connect(url).await.unwrap();
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut other)
        .await
        .unwrap();
    let began = Instant::now();
    let holder = async {
        tokio::time::sleep(HELD).await;
        sqlx::query("COMMIT").execute(&mut other).await.unwrap();
    };
    let writer = async {
        let written = write.await;
        (written, began.elapsed())
    };
    let ((written, took), ()) = tokio::join!(writer, holder);
    let written = written.unwrap_or_else(|e| panic!("{what}: {e}"));
    assert!(took >= HELD, "{what} did not wait: {took:?}");
    written
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_book_saved_with_its_first_copy_waits_for_another_writer() {
    let (_dir, url, s) = file_storage().await;
    let first_copy = |id| NewCopy::new(id, None, Tenure::Unrecorded, LearnedFrom::User);
    let id = waits(
        &url,
        "a save with a first copy",
        s.upsert_book_with_first_copy(
            &book("Middlemarch", None, Some("9780141439549")),
            &[],
            first_copy,
        ),
    )
    .await;
    assert_eq!(s.copies_for_book(id).await.unwrap().len(), 1);
}
