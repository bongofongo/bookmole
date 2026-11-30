//! What may be held twice once another device's rows arrive, and folding it away: the notice a
//! sync raises, and a merge of readings another device applies as it applies any edit.

use fongo_sync_client::Apply;
use fongo_sync_sqlite::Replica;
use sqlx::Connection;

use super::Receiver;
use super::tests::{Side, count, exchange, installed_pair, outbox, settle};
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
    assert!(matches!(
        s.merge_readings(one, one).await,
        Err(crate::EngineError::InvalidInput(_))
    ));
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

async fn reading_ids(s: &Storage) -> Vec<i64> {
    sqlx::query_scalar("SELECT id FROM readings ORDER BY finished_at, id")
        .fetch_all(s.pool())
        .await
        .unwrap()
}

/// A row that stays in the group it was in is not news, whatever else changed about it: filling
/// in the start of one of two readings finished on one day says nothing. A third reading arriving
/// into that pair, or one re-dated out of one group into another, does.
#[tokio::test]
async fn only_a_row_that_joins_a_group_is_news() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let book = a.upsert_book(&romola(), None).await.unwrap();
    for at in [OCT_4, OCT_4 + 3_600, OCT_4 + 7_200, OCT_4 + 9 * DAY] {
        a.record_reading(book, None, Some(at), "finished", "manual")
            .await
            .unwrap();
    }
    assert!(
        arrive((&ra, &a), (&rb, &b)).await,
        "three finished on one day"
    );

    let on_b = reading_ids(&b).await;
    b.fill_reading_start(on_b[0], OCT_4 - 9 * DAY)
        .await
        .unwrap();
    assert!(
        !arrive((&rb, &b), (&ra, &a)).await,
        "the group is as it was"
    );

    let on_b_book = book_on(&b).await;
    b.record_reading(on_b_book, None, Some(OCT_4 + 60), "finished", "manual")
        .await
        .unwrap();
    assert!(
        arrive((&rb, &b), (&ra, &a)).await,
        "a fourth joins the group"
    );

    b.close_reading_at(on_b[2], OCT_4 + 9 * DAY + 60, "finished")
        .await
        .unwrap();
    assert!(
        arrive((&rb, &b), (&ra, &a)).await,
        "one moves to the lone reading's day"
    );
}

/// A book with neither ISBN arriving under an Open Library id one here has is news, though its
/// title differs.
#[tokio::test]
async fn a_book_arriving_under_a_provider_id_here_is_news() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    b.upsert_book(
        &Book {
            openlibrary_key: Some("/works/OL1W".into()),
            ..bare("Felix Holt")
        },
        None,
    )
    .await
    .unwrap();
    arrive((&rb, &b), (&ra, &a)).await;
    a.upsert_book(
        &Book {
            openlibrary_key: Some("/works/OL1W".into()),
            ..bare("Felix Holt, the Radical")
        },
        None,
    )
    .await
    .unwrap();
    assert!(arrive((&ra, &a), (&rb, &b)).await);
}

/// Two readings of one book on both devices, with a highlight, a reflection and a logged day each.
async fn folded_pair() -> ((Replica, Storage), (Replica, Storage), [i64; 2]) {
    use crate::storage::{Confidence, NewReadingEvent};

    let ((ra, a), (rb, b)) = installed_pair().await;
    let book = a.upsert_book(&romola(), None).await.unwrap();
    let mut ids = [0; 2];
    for (n, (at, text, path, day)) in [
        (
            OCT_4,
            "The highest love is ready to suffer.",
            "Romola/one.md",
            "2024-09-26",
        ),
        (
            OCT_4 + 3_600,
            "We can only have the highest happiness.",
            "Romola/two.md",
            "2024-09-27",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let reading = a
            .record_reading(book, None, Some(at), "finished", "manual")
            .await
            .unwrap();
        ids[n] = reading;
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
        a.record_reading_events(&[NewReadingEvent {
            book_id: book,
            reading_id: Some(reading),
            day: day.into(),
            minutes: Some(30),
            pages: Some(12),
            source: "local".into(),
            confidence: Confidence::Measured,
        }])
        .await
        .unwrap();
    }
    exchange((&ra, &a), (&rb, &b)).await;
    ((ra, a), (rb, b), ids)
}

/// One reading, with both highlights, both notes and both logged days on it.
async fn one_reading_with_everything(s: &Storage) {
    assert_eq!(count(s, "SELECT count(*) FROM readings").await, 1);
    for sql in [
        "SELECT count(*) FROM highlights WHERE reading_id = (SELECT id FROM readings)",
        "SELECT count(*) FROM notes WHERE reading_id = (SELECT id FROM readings)",
        "SELECT count(*) FROM reading_events WHERE reading_id = (SELECT id FROM readings)",
    ] {
        assert_eq!(count(s, sql).await, 2, "{sql}");
    }
}

/// The same two readings folded on both devices, named either way round: one row is removed on
/// both, so one reading remains with everything on it. Which device's choice of status wins is
/// the later edit's.
#[tokio::test]
async fn one_fold_made_on_two_devices_either_way_round_keeps_one_reading() {
    for swapped in [true, false] {
        let ((ra, a), (rb, b), [one, two]) = folded_pair().await;
        let on_b = reading_ids(&b).await;
        let stays_a = a.merge_readings(one, two).await.unwrap();
        let stays_b = if swapped {
            b.merge_readings(on_b[1], on_b[0]).await.unwrap()
        } else {
            b.merge_readings(on_b[0], on_b[1]).await.unwrap()
        };
        let gid = |r: &Replica, s: &Storage, id: i64| {
            let (r, s) = (r.clone(), s.clone());
            async move {
                r.gid_of(&mut s.pool().acquire().await.unwrap(), "readings", id)
                    .await
                    .unwrap()
            }
        };
        assert_eq!(gid(&ra, &a, stays_a).await, gid(&rb, &b, stays_b).await);
        exchange((&ra, &a), (&rb, &b)).await;
        let mut kept = Vec::new();
        for s in [&a, &b] {
            one_reading_with_everything(s).await;
            let reflections: Vec<String> =
                sqlx::query_scalar("SELECT file_path FROM notes WHERE kind = 'reflection'")
                    .fetch_all(s.pool())
                    .await
                    .unwrap();
            kept.push(reflections);
        }
        assert_eq!(kept[0].len(), 1, "{kept:?}");
        assert_eq!(kept[0], kept[1]);
    }
}

/// While one device folds two readings, the other, not yet synced, attaches a highlight and a
/// note to the row the fold removes. They stay attached to the one reading left, on both devices.
#[tokio::test]
async fn what_another_device_attaches_to_the_removed_reading_follows_the_reading_kept() {
    let ((ra, a), (rb, b), [one, two]) = folded_pair().await;
    let on_b = [
        same_row((&ra, &a), (&rb, &b), "readings", one).await,
        same_row((&ra, &a), (&rb, &b), "readings", two).await,
    ];
    let stays = a.merge_readings(one, two).await.unwrap();
    let goes_on_b = if stays == one { on_b[1] } else { on_b[0] };
    let book = book_on(&b).await;
    let h = b
        .insert_highlight(book, &passage("A third passage, marked late."))
        .await
        .unwrap()
        .unwrap();
    sqlx::query("UPDATE highlights SET reading_id = ? WHERE id = ?")
        .bind(goes_on_b)
        .bind(h)
        .execute(b.pool())
        .await
        .unwrap();
    b.insert_note(
        NewNoteMeta {
            book_id: Some(book),
            reading_id: Some(goes_on_b),
            highlight_id: None,
            page: None,
            location: None,
            file_path: "Romola/late.md",
            title: "Romola",
            kind: "note",
        },
        "Written while the other device folded.",
        &[],
    )
    .await
    .unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        assert_eq!(count(s, "SELECT count(*) FROM readings").await, 1);
        assert_eq!(
            count(
                s,
                "SELECT count(*) FROM highlights WHERE reading_id = (SELECT id FROM readings)"
            )
            .await,
            3
        );
        assert_eq!(
            count(
                s,
                "SELECT count(*) FROM notes WHERE file_path = 'Romola/late.md'
                    AND reading_id = (SELECT id FROM readings)"
            )
            .await,
            1
        );
    }
}

/// While one device folds two copies, the other, not yet synced, marks a passage in the copy the
/// fold removes and records where that copy's file lies on it, which no other device is told.
/// Both follow the copy kept.
#[tokio::test]
async fn what_another_device_adds_to_the_removed_copy_follows_the_copy_kept() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let book = a.upsert_book(&romola(), None).await.unwrap();
    let one = print_copy(&a, book, CopyForm::Print).await;
    let two = print_copy(&a, book, CopyForm::Print).await;
    exchange((&ra, &a), (&rb, &b)).await;
    let on_b = [
        same_row((&ra, &a), (&rb, &b), "copies", one).await,
        same_row((&ra, &a), (&rb, &b), "copies", two).await,
    ];
    let stays = a.merge_copies(one, two).await.unwrap();
    let goes_b = if stays == one { on_b[1] } else { on_b[0] };
    let h = b
        .insert_highlight(
            book_on(&b).await,
            &passage("Marked in the copy folded away."),
        )
        .await
        .unwrap()
        .unwrap();
    sqlx::query("UPDATE highlights SET copy_id = ? WHERE id = ?")
        .bind(goes_b)
        .bind(h)
        .execute(b.pool())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO copy_places (copy_id, kind, ref, last_seen_at) VALUES (?, 'path', ?, 1)",
    )
    .bind(goes_b)
    .bind("/books/Romola.epub")
    .execute(b.pool())
    .await
    .unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        assert_eq!(count(s, "SELECT count(*) FROM copies").await, 1);
        assert_eq!(
            count(
                s,
                "SELECT count(*) FROM highlights WHERE copy_id = (SELECT id FROM copies)"
            )
            .await,
            1
        );
    }
    assert_eq!(
        count(
            &b,
            "SELECT count(*) FROM copy_places WHERE copy_id = (SELECT id FROM copies)"
        )
        .await,
        1
    );
}

/// The row on `to` that is the row `id` of `from`.
async fn same_row(from: Side<'_>, to: Side<'_>, table: &str, id: i64) -> i64 {
    let gid = from
        .0
        .gid_of(&mut from.1.pool().acquire().await.unwrap(), table, id)
        .await
        .unwrap()
        .unwrap();
    to.0.key_for_gid(&mut to.1.pool().acquire().await.unwrap(), table, gid)
        .await
        .unwrap()
        .and_then(|k| serde_json::from_str::<Vec<i64>>(&k).ok())
        .and_then(|k| k.first().copied())
        .unwrap()
}

/// The same two copies folded on both devices, named either way round, leave one copy with
/// both copies' places and highlights.
#[tokio::test]
async fn one_fold_of_copies_made_on_two_devices_either_way_round_keeps_one_copy() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let book = a.upsert_book(&romola(), None).await.unwrap();
    let one = print_copy(&a, book, CopyForm::Print).await;
    let two = print_copy(&a, book, CopyForm::Print).await;
    for (copy, text) in [(one, "The first passage."), (two, "The second passage.")] {
        let h = a
            .insert_highlight(book, &passage(text))
            .await
            .unwrap()
            .unwrap();
        sqlx::query("UPDATE highlights SET copy_id = ? WHERE id = ?")
            .bind(copy)
            .bind(h)
            .execute(a.pool())
            .await
            .unwrap();
    }
    exchange((&ra, &a), (&rb, &b)).await;
    let (one_b, two_b) = (
        same_row((&ra, &a), (&rb, &b), "copies", one).await,
        same_row((&ra, &a), (&rb, &b), "copies", two).await,
    );
    a.merge_copies(one, two).await.unwrap();
    b.merge_copies(two_b, one_b).await.unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        assert_eq!(count(s, "SELECT count(*) FROM copies").await, 1);
        assert_eq!(
            count(
                s,
                "SELECT count(*) FROM highlights WHERE copy_id = (SELECT id FROM copies)"
            )
            .await,
            2
        );
    }
}

/// Each apply of one sync records the rows it touches; a row touched by two is judged against
/// how it stood before the first. A copy that left its group and came back within one sync joined
/// nothing.
#[tokio::test]
async fn a_row_changed_in_two_applies_of_one_sync_is_judged_against_how_it_stood_before_both() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let book = a.upsert_book(&romola(), None).await.unwrap();
    print_copy(&a, book, CopyForm::Print).await;
    let copy = print_copy(&a, book, CopyForm::Print).await;
    exchange((&ra, &a), (&rb, &b)).await;
    let on_b = same_row((&ra, &a), (&rb, &b), "copies", copy).await;
    let mut pages = Vec::new();
    for form in [CopyForm::File, CopyForm::Print] {
        let mut changed = b.get_copy(on_b).await.unwrap().unwrap();
        changed.form = Some(form);
        b.update_copy(&changed).await.unwrap();
        let out = outbox((&rb, &b)).await;
        rb.acknowledge(&mut b.pool().acquire().await.unwrap(), out.through)
            .await
            .unwrap();
        pages.push(out.changes);
    }
    let mut receiver = Receiver::default();
    for changes in &pages {
        let mut conn = a.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        let applied = receiver.apply(&mut tx, &ra, changes).await.unwrap();
        assert!(applied.held.is_empty());
        tx.commit().await.unwrap();
    }
    assert!(!a.duplicates_arrived(&receiver.arrived).await.unwrap());
}

/// An open reading put down or picked up again on another device stays in the put-down group it
/// was in: not news. A finished reading changed to put down from that start joins it: news.
#[tokio::test]
async fn a_reading_picked_up_in_its_put_down_group_is_not_news_and_one_put_down_into_it_is() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let book = a.upsert_book(&romola(), None).await.unwrap();
    a.record_reading(
        book,
        Some(OCT_4),
        Some(OCT_4 + 5 * DAY),
        "abandoned",
        "manual",
    )
    .await
    .unwrap();
    let finished = a
        .record_reading(
            book,
            Some(OCT_4 - 20 * DAY),
            Some(OCT_4 - 10 * DAY),
            "finished",
            "manual",
        )
        .await
        .unwrap();
    a.record_reading(book, Some(OCT_4 + 3_600), None, "abandoned", "manual")
        .await
        .unwrap();
    assert!(arrive((&ra, &a), (&rb, &b)).await, "a put-down group");
    let on_b = book_on(&b).await;
    assert!(b.pick_up_reading(on_b).await.unwrap());
    assert!(
        !arrive((&rb, &b), (&ra, &a)).await,
        "picked up, and still in the group"
    );
    assert_eq!(a.possible_duplicates().await.unwrap().readings.len(), 1);
    let finished_b = same_row((&ra, &a), (&rb, &b), "readings", finished).await;
    sqlx::query("UPDATE readings SET status = 'abandoned', started_at = ? WHERE id = ?")
        .bind(OCT_4 + 7_200)
        .bind(finished_b)
        .execute(b.pool())
        .await
        .unwrap();
    assert!(
        arrive((&rb, &b), (&ra, &a)).await,
        "put down into the group"
    );
    let found = a.possible_duplicates().await.unwrap();
    assert_eq!(found.readings[0].reading_ids.len(), 3, "{found:?}");
}

/// The copy kept keeps the day it was recorded and where it was learned of, as it does in a
/// library that does not sync: a declared fold would otherwise show the other copy's.
#[tokio::test]
async fn a_fold_keeps_when_and_how_the_copy_kept_was_recorded() {
    let plain = Storage::open("sqlite::memory:").await.unwrap();
    let ((_, synced), _) = installed_pair().await;
    for s in [&plain, &synced] {
        let book = s.upsert_book(&romola(), None).await.unwrap();
        let mut ids = Vec::new();
        for (learned, at) in [
            (LearnedFrom::User, OCT_4),
            (LearnedFrom::Calibre, OCT_4 + DAY),
        ] {
            let id = s
                .create_copy(&NewCopy::new(
                    book,
                    Some(CopyForm::Print),
                    Tenure::Own,
                    learned,
                ))
                .await
                .unwrap()
                .id;
            sqlx::query("UPDATE copies SET created_at = ? WHERE id = ?")
                .bind(at)
                .bind(id)
                .execute(s.pool())
                .await
                .unwrap();
            ids.push(id);
        }
        let stays = s.merge_copies(ids[1], ids[0]).await.unwrap();
        assert_eq!(stays, ids[0], "the older copy's row remains");
        let kept: (i64, String) =
            sqlx::query_as("SELECT created_at, learned_from FROM copies WHERE id = ?")
                .bind(stays)
                .fetch_one(s.pool())
                .await
                .unwrap();
        assert_eq!(kept, (OCT_4, "user".to_string()));
    }
}

/// The reading kept keeps the day it was recorded, as it does in a library that does not sync.
#[tokio::test]
async fn a_fold_keeps_the_day_the_reading_kept_was_recorded() {
    let plain = Storage::open("sqlite::memory:").await.unwrap();
    let ((_, synced), _) = installed_pair().await;
    for s in [&plain, &synced] {
        let book = s.upsert_book(&romola(), None).await.unwrap();
        let mut ids = Vec::new();
        for at in [OCT_4, OCT_4 + DAY] {
            let id = s
                .record_reading(book, None, Some(OCT_4 + 3_600), "finished", "manual")
                .await
                .unwrap();
            sqlx::query("UPDATE readings SET created_at = ? WHERE id = ?")
                .bind(at)
                .bind(id)
                .execute(s.pool())
                .await
                .unwrap();
            ids.push(id);
        }
        let stays = s.merge_readings(ids[1], ids[0]).await.unwrap();
        assert_eq!(stays, ids[0], "the older reading's row remains");
        let created: i64 = sqlx::query_scalar("SELECT created_at FROM readings WHERE id = ?")
            .bind(stays)
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert_eq!(created, OCT_4);
    }
}

/// A current reading and an earlier finished read logged after it, on both devices. The first
/// folds the two keeping the current reading's details, while the second, not yet synced,
/// finishes the current reading before the fold (`before`) or after it. The fold's choice is
/// written as new, so it beats the finish made before it, which has to be made again; a finish
/// made after it stands. What each device shows, as (status, finished_at).
async fn a_finish_elsewhere_of_the_reading_kept(before: bool) -> Vec<(String, Option<i64>)> {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let book = a.upsert_book(&romola(), None).await.unwrap();
    let open = a
        .record_reading(book, Some(OCT_4), None, "reading", "manual")
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let done = a
        .record_reading(
            book,
            Some(OCT_4 - 30 * DAY),
            Some(OCT_4 - 20 * DAY),
            "finished",
            "manual",
        )
        .await
        .unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    let open_b = same_row((&ra, &a), (&rb, &b), "readings", open).await;
    let finish = async {
        sqlx::query(
            "UPDATE readings SET status = 'finished', finished_at = ?,
                    last_modified = last_modified + 1
              WHERE id = ?",
        )
        .bind(OCT_4 + 5 * DAY)
        .bind(open_b)
        .execute(b.pool())
        .await
        .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    if before {
        finish.await;
        a.merge_readings(open, done).await.unwrap();
    } else {
        a.merge_readings(open, done).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        finish.await;
    }
    exchange((&ra, &a), (&rb, &b)).await;
    let mut shown = Vec::new();
    for s in [&a, &b] {
        let rows: Vec<(String, Option<i64>)> =
            sqlx::query_as("SELECT status, finished_at FROM readings")
                .fetch_all(s.pool())
                .await
                .unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        shown.extend(rows);
    }
    shown
}

#[tokio::test]
async fn a_fold_beats_a_finish_of_the_reading_kept_made_elsewhere_before_it() {
    let open = ("reading".to_string(), None);
    assert_eq!(
        a_finish_elsewhere_of_the_reading_kept(true).await,
        [open.clone(), open]
    );
}

#[tokio::test]
async fn a_finish_of_the_reading_kept_made_elsewhere_after_a_fold_stands() {
    let finished = ("finished".to_string(), Some(OCT_4 + 5 * DAY));
    assert_eq!(
        a_finish_elsewhere_of_the_reading_kept(false).await,
        [finished.clone(), finished]
    );
}

/// Two readings of one book on both devices, the first with a reflection made at `kept` (unix
/// seconds); the second device, not yet synced, writes a reflection made at `added` on the second
/// reading; then the first device folds the two readings. Each device ends with one reading,
/// nothing held, both texts, and the earlier reflection still one, the later a plain note. Run over
/// several pairs of libraries, since which row the second device keeps follows the ids sync
/// gives the readings.
async fn reflections_meeting_in_a_fold(kept: i64, added: i64) {
    for _ in 0..6 {
        let ((ra, a), (rb, b)) = installed_pair().await;
        let book = a.upsert_book(&romola(), None).await.unwrap();
        let one = a
            .record_reading(book, None, Some(OCT_4), "finished", "manual")
            .await
            .unwrap();
        let two = a
            .record_reading(book, None, Some(OCT_4 + 3_600), "finished", "manual")
            .await
            .unwrap();
        let note = reflection(&a, book, one, "Romola/one.md").await;
        made_at(&a, note, kept).await;
        exchange((&ra, &a), (&rb, &b)).await;
        let two_b = same_row((&ra, &a), (&rb, &b), "readings", two).await;
        let note = reflection(&b, book_on(&b).await, two_b, "Romola/two.md").await;
        made_at(&b, note, added).await;
        a.merge_readings(one, two).await.unwrap();
        let held = settle((&ra, &a), (&rb, &b)).await;
        assert!(held.is_empty(), "{held:?}");
        let (earlier, later) = if kept < added {
            ("Romola/one.md", "Romola/two.md")
        } else {
            ("Romola/two.md", "Romola/one.md")
        };
        for s in [&a, &b] {
            assert_eq!(count(s, "SELECT count(*) FROM readings").await, 1);
            let notes: Vec<(String, String)> = sqlx::query_as(
                "SELECT file_path, kind FROM notes
                  WHERE reading_id = (SELECT id FROM readings) ORDER BY file_path",
            )
            .fetch_all(s.pool())
            .await
            .unwrap();
            let mut want = vec![
                (earlier.to_string(), "reflection".to_string()),
                (later.to_string(), "note".to_string()),
            ];
            want.sort();
            assert_eq!(notes, want);
        }
    }
}

async fn made_at(s: &Storage, note: i64, at: i64) {
    sqlx::query("UPDATE notes SET created_at = ? WHERE id = ?")
        .bind(at)
        .bind(note)
        .execute(s.pool())
        .await
        .unwrap();
}

/// A reflection written elsewhere on the reading a fold removes meets the reflection of the
/// reading kept: whichever was written later becomes a plain note, the same on both devices.
#[tokio::test]
async fn a_reflection_written_elsewhere_on_the_reading_folded_away_meets_the_kept_one() {
    reflections_meeting_in_a_fold(2_000, 1_000).await;
    reflections_meeting_in_a_fold(2_000, 3_000).await;
}
