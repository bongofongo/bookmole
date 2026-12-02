//! Two items holding the same identifier of a scheme that joins (a DOI, an arXiv id) are one item.
//! In a library that syncs, each such pair of books in the library is declared one record, as a
//! reader's fold is ([`fongo_sync_sqlite::Replica::declare_same`]), so every device ends with one
//! book holding everything of both, whichever device saw the pair first, and two devices
//! declaring the same pair agree.
//!
//! Two books carrying ISBNs of different books are not joined: they stay two and are listed as
//! possible duplicates. A pair the kernel refuses, or holds back, is left exactly as it was,
//! never folded by a delete, and tried again by the next pass.

use fongo_sync_sqlite::{Declared, Replica, Touched};
use sqlx::SqliteConnection;

use crate::error::Result;
use crate::storage::{Survivors, identifiers, synced};

/// Most shared identifiers one pass looks at; the rest wait for the next pass.
pub(crate) const MOST_SHARED: usize = 64;

/// What one pass declared.
#[derive(Debug, Default)]
pub(crate) struct Joined {
    /// Pairs declared one.
    pub declared: usize,
    /// The rows the declarations wrote or removed.
    pub touched: Vec<Touched>,
}

/// Declares one each pair of books in the library sharing a joining identifier, in the caller's
/// transaction; with `only`, just the identifiers that book holds. The book that remains of
/// each pair is the one a reader's fold would keep.
pub(crate) async fn declare(
    conn: &mut SqliteConnection,
    replica: &Replica,
    only: Option<i64>,
) -> Result<Joined> {
    let mut joined = Joined::default();
    let shared = identifiers::shared(&mut *conn, only, MOST_SHARED).await?;
    if shared.is_empty() {
        return Ok(joined);
    }
    let survivors = Survivors::of(&mut *conn).await?;
    for group in shared {
        let mut ranked = Vec::with_capacity(group.books.len());
        for &id in &group.books {
            if live(conn, id).await? {
                ranked.push((survivors.rank(conn, "books", id).await?, id));
            }
        }
        ranked.sort();
        let Some(&(_, mut keep)) = ranked.first() else {
            continue;
        };
        for &(_, other) in &ranked[1..] {
            if !live(conn, keep).await?
                || !live(conn, other).await?
                || identifiers::isbns_differ(conn, keep, other).await?
            {
                continue;
            }
            let Some(declared) = declare_pair(conn, replica, keep, other).await? else {
                continue;
            };
            joined.declared += 1;
            if let Some(&kept) = synced::ids(&declared.kept).first() {
                keep = kept;
            }
            joined.touched.extend(declared.touched);
        }
    }
    Ok(joined)
}

/// In the library and not in Recently deleted.
async fn live(conn: &mut SqliteConnection, id: i64) -> Result<bool> {
    Ok(
        sqlx::query_scalar::<_, i64>("SELECT 1 FROM books WHERE id = ? AND removed_at IS NULL")
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?
            .is_some(),
    )
}

/// Declares `keep` and `fold` one, inside a savepoint: where the kernel refuses, or capture is
/// suspended, everything it did is rolled back and `None` says so.
async fn declare_pair(
    conn: &mut SqliteConnection,
    replica: &Replica,
    keep: i64,
    fold: i64,
) -> Result<Option<Declared>> {
    use fongo_sync_sqlite::Error as Kernel;

    sqlx::query("SAVEPOINT bookmole_same_item")
        .execute(&mut *conn)
        .await?;
    let declared = replica
        .declare_same(
            &mut *conn,
            "books",
            &format!("[{keep}]"),
            &format!("[{fold}]"),
        )
        .await;
    match declared {
        Ok(declared) => {
            sqlx::query("RELEASE bookmole_same_item")
                .execute(&mut *conn)
                .await?;
            return Ok(Some(declared));
        }
        Err(Kernel::Refused(refusal)) => {
            tracing::debug!(keep, fold, %refusal, "not declared one; left as two");
        }
        Err(Kernel::Suspended) => {
            tracing::debug!(keep, fold, "capture suspended; left as two");
        }
        Err(e) => {
            // A failure of the kernel's can have ended the transaction, and the savepoint with it.
            let _ = sqlx::query("ROLLBACK TO bookmole_same_item")
                .execute(&mut *conn)
                .await;
            return Err(crate::sync::kernel(e));
        }
    }
    sqlx::query("ROLLBACK TO bookmole_same_item")
        .execute(&mut *conn)
        .await?;
    sqlx::query("RELEASE bookmole_same_item")
        .execute(&mut *conn)
        .await?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use sqlx::Connection;

    use super::*;
    use crate::book::Book;
    use crate::storage::{Source, Storage};

    async fn paper(s: &Storage, title: &str, isbn_13: Option<&str>) -> i64 {
        let id = s
            .upsert_book(
                &Book {
                    title: Some(title.into()),
                    isbn_13: isbn_13.map(Into::into),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        s.link_item_identifier(id, "doi", "10.5555/same", Source::User)
            .await
            .unwrap();
        id
    }

    async fn pass(s: &Storage, replica: &Replica) -> usize {
        let mut conn = s.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        let joined = declare(&mut tx, replica, None).await.unwrap();
        tx.commit().await.unwrap();
        joined.declared
    }

    async fn books(s: &Storage) -> Vec<i64> {
        sqlx::query_scalar("SELECT id FROM books ORDER BY id")
            .fetch_all(s.pool())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn books_sharing_a_doi_are_declared_one_once() {
        let ((replica, s), _) = crate::sync::tests::installed_pair().await;
        let first = paper(&s, "Middlemarch", None).await;
        paper(&s, "Middlemarch, again", Some("9780141439549")).await;
        assert_eq!(pass(&s, &replica).await, 1);
        assert_eq!(books(&s).await, [first], "the older remains");
        let book = s.get_book(first).await.unwrap().unwrap();
        assert_eq!(book.isbn_13.as_deref(), Some("9780141439549"));
        assert_eq!(s.item_identifiers(first).await.unwrap().len(), 1);
        assert_eq!(pass(&s, &replica).await, 0, "nothing left to join");
    }

    #[tokio::test]
    async fn books_with_different_isbns_or_in_recently_deleted_are_left_alone() {
        let ((replica, s), _) = crate::sync::tests::installed_pair().await;
        paper(&s, "Middlemarch", Some("9780141439549")).await;
        let romola = paper(&s, "Romola", Some("9780140434705")).await;
        let before = books(&s).await;
        assert_eq!(pass(&s, &replica).await, 0);
        assert_eq!(books(&s).await, before);

        sqlx::query("UPDATE books SET isbn_13 = NULL, removed_at = 1 WHERE id = ?")
            .bind(romola)
            .execute(s.pool())
            .await
            .unwrap();
        assert_eq!(pass(&s, &replica).await, 0);
        assert_eq!(books(&s).await, before);
    }

    /// A refusal leaves the transaction as it was and both rows standing: never a delete.
    #[tokio::test]
    async fn a_refused_declaration_changes_nothing() {
        let ((replica, s), _) = crate::sync::tests::installed_pair().await;
        let keep = paper(&s, "Middlemarch", None).await;
        let mut conn = s.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        let missing = keep + 100;
        assert!(
            declare_pair(&mut tx, &replica, keep, missing)
                .await
                .unwrap()
                .is_none()
        );
        tx.commit().await.unwrap();
        drop(conn);
        assert_eq!(books(&s).await, [keep]);
        assert_eq!(s.item_identifiers(keep).await.unwrap().len(), 1);
    }
}
