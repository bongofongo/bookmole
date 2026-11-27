//! What may be held twice once another device's rows arrive, and folding it away: the notice a
//! sync raises, and a merge of readings another device applies as it applies any edit.

use fongo_sync_client::Apply;
use sqlx::Connection;

use super::Receiver;
use super::tests::{Side, count, exchange, installed_pair, outbox};
use crate::book::Book;
use crate::copies::{CopyForm, LearnedFrom, NewCopy, Tenure};
use crate::storage::{NewHighlight, NewNoteMeta, Storage};

const DAY: i64 = 86_400;
/// 2024-10-04, midnight UTC.
const OCT_4: i64 = 20_000 * DAY;

fn romola() -> Book {
    Book {
        title: Some("Romola".into()),
        authors: vec!["George Eliot".into()],
        isbn_13: Some("9780140434705".into()),
        ..Default::default()
    }
}

fn passage(text: &str) -> NewHighlight {
    NewHighlight {
        text: text.into(),
        chapter: None,
        page: None,
        pos0: None,
        pos1: None,
        ko_datetime: None,
        ko_datetime_updated: None,
        color: None,
        note: None,
        source: "manual".into(),
    }
}

/// Applies what `from` wrote on `to` through a sync's receiver, and says whether it brought in or
/// changed something that may now be held twice.
async fn arrive(from: Side<'_>, to: Side<'_>) -> bool {
    let out = outbox(from).await;
    let mut receiver = Receiver::default();
    let mut conn = to.1.pool().acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    let applied = receiver.apply(&mut tx, to.0, &out.changes).await.unwrap();
    assert!(applied.held.is_empty(), "{:?}", applied.held);
    tx.commit().await.unwrap();
    drop(conn);
    let mut conn = from.1.pool().acquire().await.unwrap();
    from.0.acknowledge(&mut conn, out.through).await.unwrap();
    to.1.duplicates_arrived(&receiver.arrived).await.unwrap()
}

async fn print_copy(s: &Storage, book: i64, form: CopyForm) -> i64 {
    s.create_copy(&NewCopy::new(
        book,
        Some(form),
        Tenure::Own,
        LearnedFrom::User,
    ))
    .await
    .unwrap()
    .id
}

#[tokio::test]
async fn a_copy_that_arrives_beside_one_of_its_kind_is_reported_and_one_that_does_not_is_not() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let on_a = a.upsert_book(&romola(), None).await.unwrap();
    print_copy(&a, on_a, CopyForm::Print).await;
    assert!(!arrive((&ra, &a), (&rb, &b)).await, "nothing was here");

    let on_b = b.upsert_book(&romola(), None).await.unwrap();
    print_copy(&b, on_b, CopyForm::File).await;
    assert!(!arrive((&rb, &b), (&ra, &a)).await, "a file beside a print");
    print_copy(&b, on_b, CopyForm::Print).await;
    assert!(arrive((&rb, &b), (&ra, &a)).await, "a second print");
}

/// A change another device made, not only a row it made, can make two rows alike: a copy whose
/// form changes to that of another, or a reading re-dated to another's finish.
#[tokio::test]
async fn a_remote_change_that_makes_two_rows_alike_is_reported() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let book = a.upsert_book(&romola(), None).await.unwrap();
    print_copy(&a, book, CopyForm::Print).await;
    print_copy(&a, book, CopyForm::File).await;
    a.record_reading(book, None, Some(OCT_4), "finished", "manual")
        .await
        .unwrap();
    a.record_reading(book, None, Some(OCT_4 + 9 * DAY), "finished", "manual")
        .await
        .unwrap();
    arrive((&ra, &a), (&rb, &b)).await;

    let on_b = b.copies_for_book(book_on(&b).await).await.unwrap();
    let mut file = on_b
        .into_iter()
        .find(|c| c.form == Some(CopyForm::File))
        .unwrap();
    file.note = Some("from the second-hand shop".into());
    b.update_copy(&file).await.unwrap();
    assert!(
        !arrive((&rb, &b), (&ra, &a)).await,
        "a note makes nothing alike"
    );
    file.form = Some(CopyForm::Print);
    b.update_copy(&file).await.unwrap();
    assert!(arrive((&rb, &b), (&ra, &a)).await, "now two prints");

    let later: i64 = sqlx::query_scalar("SELECT id FROM readings ORDER BY finished_at DESC")
        .fetch_one(b.pool())
        .await
        .unwrap();
    b.close_reading_at(later, OCT_4 + 3_600, "finished")
        .await
        .unwrap();
    assert!(
        arrive((&rb, &b), (&ra, &a)).await,
        "now finished the same day"
    );
    assert_eq!(a.possible_duplicates().await.unwrap().readings.len(), 1);
}

async fn book_on(s: &Storage) -> i64 {
    sqlx::query_scalar("SELECT id FROM books")
        .fetch_one(s.pool())
        .await
        .unwrap()
}

async fn reflection(s: &Storage, book: i64, reading: i64, path: &str) -> i64 {
    s.insert_note(
        NewNoteMeta {
            book_id: Some(book),
            reading_id: Some(reading),
            highlight_id: None,
            page: None,
            location: None,
            file_path: path,
            title: "Romola",
            kind: "reflection",
        },
        "Florence, and what it asks of her.",
        &[],
    )
    .await
    .unwrap()
}

/// Two readings of one book, each with a highlight, a reflection and a logged day, folded into one
/// on one device: the other applies it as an ordinary edit, nothing held, and both show one
/// reading carrying everything, one reflection and the other text kept as a note.
#[tokio::test]
async fn readings_folded_on_one_device_are_folded_on_the_other() {
    use crate::storage::{Confidence, NewReadingEvent};

    let ((ra, a), (rb, b)) = installed_pair().await;
    let book = a.upsert_book(&romola(), None).await.unwrap();
    let keep = a
        .record_reading(book, Some(OCT_4 - DAY), Some(OCT_4), "finished", "manual")
        .await
        .unwrap();
    let drop = a
        .record_reading(
            book,
            Some(OCT_4 - 9 * DAY),
            Some(OCT_4 + 3_600),
            "finished",
            "manual",
        )
        .await
        .unwrap();
    for (reading, text, path) in [
        (
            keep,
            "The highest love is ready to suffer.",
            "Romola/one.md",
        ),
        (
            drop,
            "We can only have the highest happiness.",
            "Romola/two.md",
        ),
    ] {
        let h = a
            .insert_highlight(book, &passage(text))
            .await
            .unwrap()
            .unwrap();
        sqlx::query("UPDATE highlights SET reading_id = ? WHERE id = ?")
            .bind(reading)
            .bind(h)
            .execute(a.pool())
            .await
            .unwrap();
        reflection(&a, book, reading, path).await;
        if reading == drop {
            sqlx::query(
                "UPDATE readings SET card_highlight_id = ?, current_page = 40 WHERE id = ?",
            )
            .bind(h)
            .bind(drop)
            .execute(a.pool())
            .await
            .unwrap();
        }
    }
    a.record_reading_events(&[NewReadingEvent {
        book_id: book,
        reading_id: Some(drop),
        day: "2024-09-26".into(),
        minutes: Some(30),
        pages: Some(12),
        source: "local".into(),
        confidence: Confidence::Measured,
    }])
    .await
    .unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    assert_eq!(b.possible_duplicates().await.unwrap().readings.len(), 1);

    a.merge_readings(keep, drop).await.unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        assert_eq!(count(s, "SELECT count(*) FROM readings").await, 1);
        let kept: i64 = sqlx::query_scalar("SELECT id FROM readings")
            .fetch_one(s.pool())
            .await
            .unwrap();
        for sql in [
            "SELECT count(*) FROM highlights WHERE reading_id IS ?",
            "SELECT count(*) FROM notes WHERE reading_id IS ?",
        ] {
            let n: i64 = sqlx::query_scalar(sql)
                .bind(kept)
                .fetch_one(s.pool())
                .await
                .unwrap();
            assert_eq!(n, 2, "{sql}");
        }
        assert_eq!(
            count(s, "SELECT count(*) FROM notes WHERE kind = 'reflection'").await,
            1
        );
        assert_eq!(
            count(
                s,
                "SELECT count(*) FROM reading_events WHERE reading_id = (SELECT id FROM readings)"
            )
            .await,
            1
        );
        let (started, page, card): (Option<i64>, Option<i64>, Option<i64>) =
            sqlx::query_as("SELECT started_at, current_page, card_highlight_id FROM readings")
                .fetch_one(s.pool())
                .await
                .unwrap();
        assert_eq!((started, page), (Some(OCT_4 - 9 * DAY), Some(40)));
        assert!(card.is_some());
        assert!(s.possible_duplicates().await.unwrap().is_empty());
    }
    let kept_reflection: String =
        sqlx::query_scalar("SELECT file_path FROM notes WHERE kind = 'reflection'")
            .fetch_one(b.pool())
            .await
            .unwrap();
    assert_eq!(kept_reflection, "Romola/one.md");
}

#[tokio::test]
async fn readings_of_two_books_are_never_folded_together() {
    let (_, (_, s)) = installed_pair().await;
    let romola = s.upsert_book(&romola(), None).await.unwrap();
    let felix = s
        .upsert_book(
            &Book {
                title: Some("Felix Holt".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let one = s
        .record_reading(romola, None, Some(OCT_4), "finished", "manual")
        .await
        .unwrap();
    let two = s
        .record_reading(felix, None, Some(OCT_4), "finished", "manual")
        .await
        .unwrap();
    assert!(matches!(
        s.merge_readings(one, two).await,
        Err(crate::EngineError::InvalidInput(_))
    ));
    assert!(matches!(
        s.merge_readings(one, 999).await,
        Err(crate::EngineError::NotFound(_))
    ));
    s.merge_readings(one, one).await.unwrap();
    assert_eq!(count(&s, "SELECT count(*) FROM readings").await, 2);
}

fn bare(title: &str) -> Book {
    Book {
        title: Some(title.into()),
        authors: vec!["George Eliot".into()],
        ..Default::default()
    }
}

/// A book without an ISBN arriving under a title one here has is reported; so is one renamed
/// elsewhere to such a title.
#[tokio::test]
async fn a_book_without_an_isbn_that_arrives_or_is_renamed_alike_is_reported() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    b.upsert_book(&bare("Felix Holt"), None).await.unwrap();
    b.upsert_book(&bare("Adam Bede"), None).await.unwrap();
    assert!(!arrive((&rb, &b), (&ra, &a)).await, "nothing was here");
    a.upsert_book(&bare("Felix Holt"), None).await.unwrap();
    assert!(arrive((&ra, &a), (&rb, &b)).await, "a second Felix Holt");

    let silas = a.upsert_book(&bare("Silas Marner"), None).await.unwrap();
    assert!(!arrive((&ra, &a), (&rb, &b)).await, "no other Silas Marner");
    a.enrich_book(silas, &bare("Adam Bede"), None)
        .await
        .unwrap();
    assert!(arrive((&ra, &a), (&rb, &b)).await, "now a second Adam Bede");
}
