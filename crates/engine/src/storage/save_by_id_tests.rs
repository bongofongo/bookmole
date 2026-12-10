//! A record saved by its id, with no ISBN to find it by: into the book that holds the id when
//! that book never lost it, and when it did, only a record made when the book holding it now was,
//! and not when one that went was.

use super::Storage;
use crate::Book;

async fn storage() -> Storage {
    Storage::connect("sqlite::memory:").await.unwrap()
}

async fn add(s: &Storage, title: &str, made: i64) -> i64 {
    let id = s
        .upsert_book(
            &Book {
                title: Some(title.into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    sqlx::query("UPDATE books SET created_at = ? WHERE id = ?")
        .bind(made)
        .bind(id)
        .execute(s.pool())
        .await
        .unwrap();
    id
}

async fn record(s: &Storage, id: i64) -> Book {
    s.get_book(id).await.unwrap().unwrap()
}

/// Saves `record` with `pages`, answering the id it was saved into.
async fn save(s: &Storage, record: &Book, pages: i64) -> i64 {
    let mut sent = record.clone();
    sent.page_count = Some(pages);
    s.save_book_attributed(&sent, &[]).await.unwrap()
}

async fn pages(s: &Storage, id: i64) -> Option<i64> {
    record(s, id).await.page_count
}

/// An id no book here has lost finds its book whatever the record says of when it was made: a
/// fold elsewhere may have given the book an earlier date since the record was read, and a client
/// may send none.
#[tokio::test]
async fn an_id_never_lost_finds_its_book_whatever_its_date() {
    let s = storage().await;
    let id = add(&s, "Middlemarch", 2_000).await;
    let mut read = record(&s, id).await;
    sqlx::query("UPDATE books SET created_at = 1000 WHERE id = ?")
        .bind(id)
        .execute(s.pool())
        .await
        .unwrap();
    assert_eq!(save(&s, &read, 880).await, id);
    read.created_at = None;
    assert_eq!(save(&s, &read, 881).await, id);
    assert_eq!(pages(&s, id).await, Some(881));
}

/// Once the book holding an id goes and another takes the id, a record of the book that went is
/// a new book; a record of the book holding it now is saved into it, and one with no date is a
/// new book. Where the two have the same `created_at` no record tells them apart, so neither
/// writes into the book holding the id.
#[tokio::test]
async fn an_id_taken_again_finds_only_the_book_that_holds_it() {
    let s = storage().await;
    let kept = add(&s, "Adam Bede", 1_000).await;
    let romola = add(&s, "Romola", 2_000).await;
    let romola_read = record(&s, romola).await;
    s.merge_books(romola, kept).await.unwrap();
    let mill = add(&s, "The Mill on the Floss", 3_000).await;
    assert_eq!(mill, romola, "the id was not taken again");

    let stale = save(&s, &romola_read, 880).await;
    assert!(stale != mill && stale != kept);
    let mut mill_read = record(&s, mill).await;
    assert_eq!(save(&s, &mill_read, 500).await, mill);
    mill_read.created_at = None;
    assert_ne!(save(&s, &mill_read, 501).await, mill);

    sqlx::query("UPDATE books SET created_at = 2000 WHERE id = ?")
        .bind(mill)
        .execute(s.pool())
        .await
        .unwrap();
    assert_ne!(save(&s, &romola_read, 882).await, mill);
    let same_second = record(&s, mill).await;
    assert_ne!(save(&s, &same_second, 883).await, mill);
    assert_eq!(pages(&s, mill).await, Some(500));
    assert_eq!(pages(&s, kept).await, None);
}

/// Every book that held an id counts, not only the last: a record of the first is a new book
/// though the book holding the id now has the same `created_at` as it.
#[tokio::test]
async fn every_book_that_held_an_id_counts() {
    let s = storage().await;
    add(&s, "Adam Bede", 1_000).await;
    let romola = add(&s, "Romola", 2_000).await;
    let romola_read = record(&s, romola).await;
    s.delete_book(romola).await.unwrap();
    let mill = add(&s, "The Mill on the Floss", 3_000).await;
    s.delete_book(mill).await.unwrap();
    let felix = add(&s, "Felix Holt", 2_000).await;
    assert_eq!(
        (mill, felix),
        (romola, romola),
        "the id was not taken again"
    );
    assert_ne!(save(&s, &romola_read, 880).await, felix);
    assert_eq!(pages(&s, felix).await, None);
}

/// A record read before a fold gave its book an earlier date finds it, though its id went from
/// another book before: the date written over is the book's still.
#[tokio::test]
async fn a_record_read_before_its_book_was_dated_again_finds_it() {
    let s = storage().await;
    add(&s, "Adam Bede", 1_000).await;
    let romola = add(&s, "Romola", 2_000).await;
    s.delete_book(romola).await.unwrap();
    let mill = add(&s, "The Mill on the Floss", 3_000).await;
    assert_eq!(mill, romola, "the id was not taken again");
    let read = record(&s, mill).await;
    sqlx::query("UPDATE books SET created_at = 1500 WHERE id = ?")
        .bind(mill)
        .execute(s.pool())
        .await
        .unwrap();
    assert_eq!(save(&s, &read, 880).await, mill);
    assert_eq!(pages(&s, mill).await, Some(880));
}

/// A book an importer dates as it makes it never had the date it was made with: a book made then
/// that takes its id once it went, removed or folded into another, is the only book its own
/// record can be of.
#[tokio::test]
async fn a_book_an_importer_dated_never_had_the_date_it_was_made_with() {
    for folded in [false, true] {
        let s = storage().await;
        let kept = add(&s, "Adam Bede", 1_000).await;
        let romola = s
            .upsert_book(
                &Book {
                    title: Some("Romola".into()),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        let made = record(&s, romola)
            .await
            .created_at
            .unwrap()
            .unix_timestamp();
        s.set_book_created_at(romola, 1_578_182_400).await.unwrap();
        if folded {
            s.merge_books(romola, kept).await.unwrap();
        } else {
            s.delete_book(romola).await.unwrap();
        }
        let felix: i64 = sqlx::query_scalar(
            "INSERT INTO books (id, title, created_at, last_modified)
             VALUES (?1, 'Felix Holt', ?2, ?2) RETURNING id",
        )
        .bind(romola)
        .bind(made)
        .fetch_one(s.pool())
        .await
        .unwrap();
        let own = record(&s, felix).await;
        assert_eq!(save(&s, &own, 880).await, felix, "folded: {folded}");
        assert_eq!(pages(&s, felix).await, Some(880));
    }
}

/// A sync step that removed an id twice gives its sync id to the latest going alone, and never
/// to a going it did not cause.
#[tokio::test]
async fn a_sync_id_is_given_only_to_the_latest_going_of_an_id() {
    use fongo_sync_sqlite::Touched;
    use fongo_sync_sqlite::core::Gid;

    let s = storage().await;
    let mut gone = Vec::new();
    for (title, made) in [
        ("Adam Bede", 1_000),
        ("Romola", 2_000),
        ("Felix Holt", 3_000),
    ] {
        let id = add(&s, title, made).await;
        s.delete_book(id).await.unwrap();
        gone.push(id);
    }
    assert_eq!(gone, [gone[0]; 3], "the id was not taken again");
    let removed = |gid: u8| Touched {
        collection: "books".into(),
        key: format!("[{}]", gone[0]),
        gid: Gid([gid; 16]),
        deleted: true,
    };
    let mut conn = s.pool().acquire().await.unwrap();
    super::books::ids_gone_by_sync(&mut conn, &[removed(1), removed(2)])
        .await
        .unwrap();
    super::books::ids_gone_by_sync(&mut conn, &[removed(3)])
        .await
        .unwrap();
    let known: Vec<(i64, Option<Vec<u8>>)> = sqlx::query_as(
        "SELECT created_at, gid FROM book_ids_gone WHERE NOT redated ORDER BY rowid",
    )
    .fetch_all(&mut *conn)
    .await
    .unwrap();
    assert_eq!(
        known,
        [(1_000, None), (2_000, None), (3_000, Some(vec![2; 16]))]
    );
}
