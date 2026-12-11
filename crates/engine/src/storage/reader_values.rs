//! What the reader said of an item's details and of its kind (`item_reader_values`), kept apart
//! from what providers and files say (`item_fields`, `books.kind`). An item shows the reader's
//! say where there is one, else the providers': a value, or a clearing ('', which shows none).
//! A row whose value is NULL gave the field back to the providers.

use sqlx::SqliteConnection;

use super::field_provenance::user_owns;
use crate::error::{EngineError, Result};

/// The row of `item_reader_values` that holds the reader's kind; no detail has this name.
pub(crate) const KIND: &str = "kind";

/// SQL: the item `book` (a `books` alias) shows `field` (a compile-time name): the reader's say
/// where it holds one, a clearing as NULL, else `providers`.
pub(super) fn shown(book: &str, field: &str, providers: &str) -> String {
    let row =
        format!("FROM item_reader_values r WHERE r.book_id = {book}.id AND r.field = '{field}'");
    format!(
        "CASE WHEN EXISTS (SELECT 1 {row} AND r.value IS NOT NULL)
              THEN (SELECT NULLIF(r.value, '') {row})
              ELSE {providers} END"
    )
}

/// SQL: the kind providers and files say `book` is. A `books.kind` the reader owned is one
/// written before the reader's layer, the reader's and not theirs.
pub(crate) fn providers_kind_sql(book: &str) -> String {
    format!(
        "CASE WHEN {} THEN NULL ELSE {book}.kind END",
        user_owns(&format!("{book}.id"), KIND)
    )
}

/// SQL: the kind `book` (a `books` alias) shows.
pub(crate) fn kind_sql(book: &str) -> String {
    shown(book, KIND, &providers_kind_sql(book))
}

/// SQL: `(book_id, field, value, source, fetched_at)` for every detail an item shows, its value
/// never empty: the reader's (source `user`, `fetched_at` in seconds), else a provider's. A
/// provider row whose source is `user` was the reader's before the reader's layer.
pub(super) const SHOWN_DETAILS: &str = "
    SELECT r.book_id, r.field, r.value, 'user' AS source, r.set_at / 1000 AS fetched_at
      FROM item_reader_values r
     WHERE r.field != 'kind' AND r.value != ''
    UNION ALL
    SELECT f.book_id, f.field, f.value, f.source, f.fetched_at
      FROM item_fields f
     WHERE f.source != 'user' AND f.value != '' AND f.field != 'kind'
       AND NOT EXISTS (SELECT 1 FROM item_reader_values r
                        WHERE r.book_id = f.book_id AND r.field = f.field
                          AND r.value IS NOT NULL)";

fn now_millis() -> i64 {
    i64::try_from(time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000)
        .unwrap_or(i64::MAX)
}

/// Writes the reader's say on `field` of `book_id`: a value, '' to clear it, or `None` to give it
/// back to the providers. Written whatever this device holds, so it orders against an act made
/// elsewhere that has not arrived. Dated later than every act on `field` held here, of any item,
/// whatever the clock: a fold weighs two items' acts on a field by their dates, and an act from a
/// device whose clock runs ahead must not outweigh a correction made after it arrived. At
/// `i64::MAX` the date stays there: past it SQLite would store a REAL.
pub(super) async fn say(
    conn: &mut SqliteConnection,
    book_id: i64,
    field: &str,
    value: Option<&str>,
) -> Result<()> {
    let here: Option<i64> = sqlx::query_scalar("SELECT id FROM books WHERE id = ?")
        .bind(book_id)
        .fetch_optional(&mut *conn)
        .await?;
    if here.is_none() {
        return Err(EngineError::NotFound(format!("book id {book_id}")));
    }
    sqlx::query(
        "INSERT INTO item_reader_values (book_id, field, value, set_at)
         VALUES (?1, ?2, ?3,
                 max(?4, COALESCE((SELECT min(max(set_at), 9223372036854775806) + 1
                                     FROM item_reader_values WHERE field = ?2), ?4)))
         ON CONFLICT (book_id, field) DO UPDATE
            SET value = excluded.value, set_at = excluded.set_at",
    )
    .bind(book_id)
    .bind(field)
    .bind(value)
    .bind(now_millis())
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The reader's say on `field` of `book_id` here: `None` where there is none, `Some("")` for a
/// clearing.
pub(super) async fn said(
    conn: &mut SqliteConnection,
    book_id: i64,
    field: &str,
) -> Result<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT value FROM item_reader_values
          WHERE book_id = ? AND field = ? AND value IS NOT NULL",
    )
    .bind(book_id)
    .bind(field)
    .fetch_optional(&mut *conn)
    .await?)
}

/// A fold of `goes` into `stays`: each field takes the reader's later act of the two, a tie
/// going to `keep`'s. `stays`' row is written in place, and only where `goes`' wins; `goes`'
/// rows go with it.
pub(super) async fn repoint(
    conn: &mut SqliteConnection,
    goes: i64,
    stays: i64,
    keep: i64,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO item_reader_values (book_id, field, value, set_at)
         SELECT ?1, g.field, g.value, g.set_at FROM item_reader_values g WHERE g.book_id = ?2
         ON CONFLICT (book_id, field) DO UPDATE
            SET value = excluded.value, set_at = excluded.set_at
          WHERE excluded.set_at > item_reader_values.set_at
             OR (excluded.set_at = item_reader_values.set_at AND ?3 = ?2
                 AND excluded.value IS NOT item_reader_values.value)",
    )
    .bind(stays)
    .bind(goes)
    .bind(keep)
    .execute(&mut *conn)
    .await?;
    sqlx::query("DELETE FROM item_reader_values WHERE book_id = ?")
        .bind(goes)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::book::Book;
    use crate::storage::{Source, Storage};

    async fn book(s: &Storage, title: &str) -> i64 {
        s.upsert_book(
            &Book {
                title: Some(title.into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap()
    }

    async fn row(s: &Storage, book_id: i64, field: &str) -> Option<(Option<String>, i64, i64)> {
        sqlx::query_as(
            "SELECT value, set_at, rowid FROM item_reader_values WHERE book_id = ? AND field = ?",
        )
        .bind(book_id)
        .bind(field)
        .fetch_optional(s.pool())
        .await
        .unwrap()
    }

    /// An act is dated later than the one it replaces on this device, though the clock was set
    /// back since, and by the clock otherwise.
    #[tokio::test]
    async fn an_act_is_dated_after_the_one_it_replaces_whatever_the_clock() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = book(&s, "Middlemarch").await;
        let ahead = now_millis() + 3_600_000;
        sqlx::query(
            "INSERT INTO item_reader_values (book_id, field, value, set_at)
             VALUES (?, 'volume', '2', ?)",
        )
        .bind(id)
        .bind(ahead)
        .execute(s.pool())
        .await
        .unwrap();
        s.set_item_field(id, "volume", "3", Source::User)
            .await
            .unwrap();
        assert_eq!(row(&s, id, "volume").await.unwrap().1, ahead + 1);
        assert!(s.clear_item_field(id, "volume").await.unwrap());
        assert_eq!(row(&s, id, "volume").await.unwrap().1, ahead + 2);

        let before = now_millis();
        s.set_item_field(id, "page", "98-118", Source::User)
            .await
            .unwrap();
        let (_, at, _) = row(&s, id, "page").await.unwrap();
        assert!(at >= before && at <= now_millis(), "{at}");
    }

    /// An act after one dated `i64::MAX` is dated `i64::MAX` too, still an integer.
    #[tokio::test]
    async fn an_act_after_the_last_date_stays_at_it_as_an_integer() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let (held, here) = (
            book(&s, "Middlemarch").await,
            book(&s, "Daniel Deronda").await,
        );
        sqlx::query(
            "INSERT INTO item_reader_values (book_id, field, value, set_at)
             VALUES (?, 'volume', '2', ?)",
        )
        .bind(held)
        .bind(i64::MAX)
        .execute(s.pool())
        .await
        .unwrap();
        s.set_item_field(here, "volume", "3", Source::User)
            .await
            .unwrap();
        let (kind, at): (String, String) = sqlx::query_as(
            "SELECT typeof(set_at), CAST(set_at AS TEXT) FROM item_reader_values
              WHERE book_id = ? AND field = 'volume'",
        )
        .bind(here)
        .fetch_one(s.pool())
        .await
        .unwrap();
        assert_eq!((kind.as_str(), at), ("integer", i64::MAX.to_string()));
    }

    /// A say dated by a clock an hour ahead, held on one book, does not outlive a correction made
    /// here afterwards on another book of the same item: an act is dated after every act on its
    /// field held here, so the correction wins when the two are made one, whichever stays.
    #[tokio::test]
    async fn a_correction_outlives_a_say_from_a_clock_ahead_whichever_book_stays() {
        for ahead_goes in [true, false] {
            let s = Storage::connect("sqlite::memory:").await.unwrap();
            let held = book(&s, "Middlemarch").await;
            let here = book(&s, "Middlemarch (2)").await;
            let ahead = now_millis() + 3_600_000;
            sqlx::query(
                "INSERT INTO item_reader_values (book_id, field, value, set_at)
                 VALUES (?, 'volume', '2', ?)",
            )
            .bind(held)
            .bind(ahead)
            .execute(s.pool())
            .await
            .unwrap();
            s.set_item_field(here, "volume", "3", Source::User)
                .await
                .unwrap();
            assert_eq!(row(&s, here, "volume").await.unwrap().1, ahead + 1);
            let (src, dst) = if ahead_goes {
                (held, here)
            } else {
                (here, held)
            };
            let remains = s.merge_books(src, dst).await.unwrap().remains;
            let shown = s.item_field(remains, "volume").await.unwrap().unwrap();
            assert_eq!(
                shown.value, "3",
                "the book a clock ahead said it of goes: {ahead_goes}"
            );
        }
    }

    /// A clearing and a giving back are written where this device holds no say, and a giving
    /// back is NULL, not a clearing.
    #[tokio::test]
    async fn a_clearing_and_a_giving_back_are_written_where_nothing_was_said() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = book(&s, "Middlemarch").await;
        assert!(!s.clear_item_field(id, "volume").await.unwrap());
        assert_eq!(row(&s, id, "volume").await.unwrap().0.as_deref(), Some(""));
        assert!(!s.reset_item_field(id, "page").await.unwrap());
        assert_eq!(row(&s, id, "page").await.unwrap().0, None);
        assert!(!s.clear_item_kind(id).await.unwrap());
        assert_eq!(row(&s, id, KIND).await.unwrap().0.as_deref(), Some(""));
        assert!(s.reset_item_kind(id).await.unwrap());
        assert_eq!(row(&s, id, KIND).await.unwrap().0, None);
        assert!(!s.reset_item_kind(id).await.unwrap());
        for refused in [
            s.clear_item_field(id + 1, "volume").await,
            s.reset_item_field(id + 1, "volume").await,
            s.clear_item_kind(id + 1).await,
            s.reset_item_kind(id + 1).await,
        ] {
            assert!(
                matches!(refused, Err(EngineError::NotFound(_))),
                "{refused:?}"
            );
        }
        assert!(matches!(
            s.clear_item_field(id, " kind ").await,
            Err(EngineError::InvalidInput(_))
        ));
    }

    /// Two books made one: each field takes the later act of the two, a tie going to the kept
    /// book's, written over the remaining row's in place; the other's rows go.
    #[tokio::test]
    async fn a_fold_takes_each_fields_later_act_in_place() {
        for keep_stays in [true, false] {
            let s = Storage::connect("sqlite::memory:").await.unwrap();
            let (stays, goes) = (
                book(&s, "Middlemarch").await,
                book(&s, "Middlemarch (2)").await,
            );
            for (id, field, value, at) in [
                (stays, "volume", Some("2"), 100),
                (goes, "volume", Some("3"), 200),
                (stays, "page", Some("9"), 300),
                (goes, "page", Some("8"), 200),
                (goes, "issue", Some(""), 50),
                (stays, "number", Some("a"), 150),
                (goes, "number", Some("b"), 150),
                (stays, "kind", None, 400),
                (goes, "kind", Some("essay"), 10),
            ] {
                sqlx::query(
                    "INSERT INTO item_reader_values (book_id, field, value, set_at)
                     VALUES (?, ?, ?, ?)",
                )
                .bind(id)
                .bind(field)
                .bind(value)
                .bind(at)
                .execute(s.pool())
                .await
                .unwrap();
            }
            let volume_row = row(&s, stays, "volume").await.unwrap().2;
            let keep = if keep_stays { stays } else { goes };
            let mut conn = s.pool().acquire().await.unwrap();
            repoint(&mut conn, goes, stays, keep).await.unwrap();
            drop(conn);
            let got: Vec<(String, Option<String>, i64)> = sqlx::query_as(
                "SELECT field, value, set_at FROM item_reader_values WHERE book_id = ?
                  ORDER BY field",
            )
            .bind(stays)
            .fetch_all(s.pool())
            .await
            .unwrap();
            let tie = if keep_stays { "a" } else { "b" };
            assert_eq!(
                got,
                [
                    ("issue".into(), Some(String::new()), 50),
                    ("kind".into(), None, 400),
                    ("number".into(), Some(tie.into()), 150),
                    ("page".into(), Some("9".into()), 300),
                    ("volume".into(), Some("3".into()), 200),
                ],
                "keep stays: {keep_stays}"
            );
            assert_eq!(
                row(&s, stays, "volume").await.unwrap().2,
                volume_row,
                "in place"
            );
            let left: i64 =
                sqlx::query_scalar("SELECT count(*) FROM item_reader_values WHERE book_id = ?")
                    .bind(goes)
                    .fetch_one(s.pool())
                    .await
                    .unwrap();
            assert_eq!(left, 0);
        }
    }
}
