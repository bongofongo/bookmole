//! Marks of rows that look alike but are two things, made on one device and kept on every other:
//! a marked group stays out of the listing until a row joins it.

use fongo_sync_client::Apply;
use sqlx::Connection;

use super::Receiver;
use super::tests::{Side, count, exchange, installed_pair, outbox};
use crate::book::Book;
use crate::copies::{CopyForm, LearnedFrom, NewCopy, Tenure};
use crate::storage::{DuplicateKind, PossibleDuplicates, Storage};

const DAY: i64 = 86_400;
/// 2024-10-04, midnight UTC.
const OCT_4: i64 = 20_000 * DAY;

fn eliot(title: &str, isbn_13: Option<&str>) -> Book {
    Book {
        title: Some(title.into()),
        authors: vec!["George Eliot".into()],
        isbn_13: isbn_13.map(str::to_string),
        ..Default::default()
    }
}

async fn borrowed(s: &Storage, book: i64) -> i64 {
    s.create_copy(&NewCopy::new(
        book,
        Some(CopyForm::Print),
        Tenure::Borrowed,
        LearnedFrom::User,
    ))
    .await
    .unwrap()
    .id
}

/// Ids of the rows of `table` on `s`, ascending.
async fn ids(s: &Storage, table: &str) -> Vec<i64> {
    sqlx::query_scalar(&format!("SELECT id FROM {table} ORDER BY id"))
        .fetch_all(s.pool())
        .await
        .unwrap()
}

/// How many groups of each kind, as (copies, readings, books).
fn shape(found: &PossibleDuplicates) -> (usize, usize, usize) {
    (found.copies.len(), found.readings.len(), found.books.len())
}

/// Romola borrowed twice and read twice on one day, and two books named Felix Holt without an
/// ISBN, all made on the first device and synced to the second.
async fn alike_on_two_devices(a: Side<'_>, b: Side<'_>) {
    let romola =
        a.1.upsert_book(&eliot("Romola", Some("9780140434705")), None)
            .await
            .unwrap();
    for _ in 0..2 {
        borrowed(a.1, romola).await;
    }
    for hour in [1, 20] {
        a.1.record_reading(
            romola,
            None,
            Some(OCT_4 + hour * 3_600),
            "finished",
            "manual",
        )
        .await
        .unwrap();
    }
    for _ in 0..2 {
        a.1.upsert_book(&eliot("Felix Holt", None), None)
            .await
            .unwrap();
    }
    exchange(a, b).await;
    for s in [a.1, b.1] {
        assert_eq!(shape(&s.possible_duplicates().await.unwrap()), (1, 1, 1));
    }
}

async fn mark_all(s: &Storage) {
    let felix: Vec<i64> = sqlx::query_scalar("SELECT id FROM books WHERE title = 'Felix Holt'")
        .fetch_all(s.pool())
        .await
        .unwrap();
    for (kind, rows) in [
        (DuplicateKind::Copies, ids(s, "copies").await),
        (DuplicateKind::Readings, ids(s, "readings").await),
        (DuplicateKind::Books, felix),
    ] {
        s.mark_not_duplicates(kind, &rows).await.unwrap();
    }
}

#[tokio::test]
async fn a_group_marked_on_one_device_leaves_the_listing_on_both_and_comes_back_when_unmarked() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    alike_on_two_devices((&ra, &a), (&rb, &b)).await;
    mark_all(&a).await;
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        assert!(s.possible_duplicates().await.unwrap().is_empty());
        assert_eq!(shape(&s.marked_not_duplicates().await.unwrap()), (1, 1, 1));
    }

    let copies = ids(&b, "copies").await;
    assert!(
        b.unmark_not_duplicates(DuplicateKind::Copies, &copies)
            .await
            .unwrap()
    );
    assert!(
        !b.unmark_not_duplicates(DuplicateKind::Copies, &copies)
            .await
            .unwrap(),
        "nothing left to take back"
    );
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        assert_eq!(shape(&s.possible_duplicates().await.unwrap()), (1, 0, 0));
        assert_eq!(shape(&s.marked_not_duplicates().await.unwrap()), (0, 1, 1));
    }
}

/// A row alike the marked ones, made on the other device, is in no mark: the whole group is listed
/// again on both, and the device it arrives on is told.
#[tokio::test]
async fn a_new_look_alike_brings_the_whole_group_back_on_both_devices() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    alike_on_two_devices((&ra, &a), (&rb, &b)).await;
    mark_all(&a).await;
    exchange((&ra, &a), (&rb, &b)).await;
    let romola: i64 = sqlx::query_scalar("SELECT id FROM books WHERE title = 'Romola'")
        .fetch_one(b.pool())
        .await
        .unwrap();
    borrowed(&b, romola).await;
    assert!(arrive((&rb, &b), (&ra, &a)).await);
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        let found = s.possible_duplicates().await.unwrap();
        assert_eq!(shape(&found), (1, 0, 0));
        assert_eq!(found.copies[0].copy_ids.len(), 3);
    }
}

/// A change to a row of a marked group that leaves it where it was is not news; nor is a row that
/// arrives with the marks that cover it, as when the reader marked it on the other device.
#[tokio::test]
async fn a_touch_inside_a_marked_group_or_a_row_arriving_already_marked_is_not_news() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    alike_on_two_devices((&ra, &a), (&rb, &b)).await;
    mark_all(&a).await;
    exchange((&ra, &a), (&rb, &b)).await;
    let copy = ids(&b, "copies").await[0];
    let mut touched = b.get_copy(copy).await.unwrap().unwrap();
    touched.note = Some("returned to the library".into());
    b.update_copy(&touched).await.unwrap();
    assert!(!arrive((&rb, &b), (&ra, &a)).await);

    let book = touched.book_id;
    borrowed(&b, book).await;
    b.mark_not_duplicates(DuplicateKind::Copies, &ids(&b, "copies").await)
        .await
        .unwrap();
    assert!(!arrive((&rb, &b), (&ra, &a)).await);
    assert!(a.possible_duplicates().await.unwrap().is_empty());
}

/// Both devices mark the same group before either hears of the other's mark: they end with one
/// mark of each pair, the group out of the listing on both.
#[tokio::test]
async fn two_devices_marking_one_group_at_once_keep_one_mark() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    alike_on_two_devices((&ra, &a), (&rb, &b)).await;
    mark_all(&a).await;
    mark_all(&b).await;
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        assert_eq!(count(s, "SELECT count(*) FROM not_duplicates").await, 3);
        assert!(s.possible_duplicates().await.unwrap().is_empty());
    }
}

/// A mark goes with either of its rows: a pair folded into one, or a row deleted, on one device,
/// leaves no mark on either.
#[tokio::test]
async fn a_mark_goes_when_its_rows_are_folded_or_deleted() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    alike_on_two_devices((&ra, &a), (&rb, &b)).await;
    mark_all(&a).await;
    exchange((&ra, &a), (&rb, &b)).await;
    let copies = ids(&b, "copies").await;
    b.merge_copies(copies[0], copies[1]).await.unwrap();
    let readings = ids(&a, "readings").await;
    sqlx::query("DELETE FROM readings WHERE id = ?")
        .bind(readings[1])
        .execute(a.pool())
        .await
        .unwrap();
    let felix: Vec<i64> = sqlx::query_scalar("SELECT id FROM books WHERE title = 'Felix Holt'")
        .fetch_all(a.pool())
        .await
        .unwrap();
    a.merge_books(felix[0], felix[1]).await.unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        assert_eq!(count(s, "SELECT count(*) FROM not_duplicates").await, 0);
        assert!(s.possible_duplicates().await.unwrap().is_empty());
        assert!(s.marked_not_duplicates().await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_mark_names_two_or_more_rows_that_exist_of_one_book() {
    let (_, (_, s)) = installed_pair().await;
    let romola = s
        .upsert_book(&eliot("Romola", Some("9780140434705")), None)
        .await
        .unwrap();
    let felix = s
        .upsert_book(&eliot("Felix Holt", None), None)
        .await
        .unwrap();
    let (one, two) = (borrowed(&s, romola).await, borrowed(&s, felix).await);
    let kind = DuplicateKind::Copies;
    for (ids, refused) in [
        (vec![one], "two"),
        (vec![one, one], "two"),
        (vec![one, 999], "not found: copies 999"),
        (vec![one, two], "different books"),
        ((1..=65).collect(), "at most"),
    ] {
        let err = s.mark_not_duplicates(kind, &ids).await.unwrap_err();
        assert!(err.to_string().contains(refused), "{ids:?}: {err}");
    }
    assert_eq!(count(&s, "SELECT count(*) FROM not_duplicates").await, 0);
    s.mark_not_duplicates(DuplicateKind::Books, &[romola, felix])
        .await
        .unwrap();
    s.mark_not_duplicates(DuplicateKind::Books, &[felix, romola])
        .await
        .unwrap();
    assert_eq!(count(&s, "SELECT count(*) FROM not_duplicates").await, 1);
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

/// Three rows `[a, b, c]` of `kind` made on the first device, alike, `a` the oldest when
/// `a_first` and otherwise `b`; the pairs `marks` names, by index, marked as not duplicates; all
/// synced.
async fn three_marked(
    x: Side<'_>,
    y: Side<'_>,
    kind: DuplicateKind,
    a_first: bool,
    marks: &[(usize, usize)],
) -> [i64; 3] {
    let s = x.1;
    let romola = s
        .upsert_book(&eliot("Romola", Some("9780140434705")), None)
        .await
        .unwrap();
    let mut rows = Vec::new();
    for _ in 0..3 {
        rows.push(match kind {
            DuplicateKind::Copies => borrowed(s, romola).await,
            DuplicateKind::Readings => s
                .record_reading(romola, None, Some(OCT_4 + 3_600), "finished", "manual")
                .await
                .unwrap(),
            DuplicateKind::Books => s
                .upsert_book(&eliot("Felix Holt", None), None)
                .await
                .unwrap(),
        });
    }
    let table = match kind {
        DuplicateKind::Copies => "copies",
        DuplicateKind::Readings => "readings",
        DuplicateKind::Books => "books",
    };
    let a_at = if a_first { 0 } else { 2 };
    for (id, at) in rows.iter().zip([a_at, 1, 3]) {
        sqlx::query(&format!("UPDATE {table} SET created_at = ? WHERE id = ?"))
            .bind(OCT_4 + at)
            .bind(id)
            .execute(s.pool())
            .await
            .unwrap();
    }
    for &(i, j) in marks {
        s.mark_not_duplicates(kind, &[rows[i], rows[j]])
            .await
            .unwrap();
    }
    exchange(x, y).await;
    [rows[0], rows[1], rows[2]]
}

fn groups(found: &PossibleDuplicates, kind: DuplicateKind) -> Vec<Vec<i64>> {
    match kind {
        DuplicateKind::Copies => found.copies.iter().map(|g| g.copy_ids.clone()).collect(),
        DuplicateKind::Readings => found
            .readings
            .iter()
            .map(|g| g.reading_ids.clone())
            .collect(),
        DuplicateKind::Books => found.books.iter().map(|g| g.book_ids.clone()).collect(),
    }
}

/// Rows A, B and C alike; A folded into B on one device, keeping B's details. The marks the row
/// removed had are carried to the row that remains, whichever of A and B it is, and a mark of
/// the two with each other goes: after the sync the two rows left are marked on both devices, by
/// one mark, and nothing is held. With every pair marked, and with only A with B and the row
/// removed with C, where nothing but the carried mark keeps the two left marked.
#[tokio::test]
async fn marks_are_carried_to_the_row_a_fold_keeps() {
    for kind in [
        DuplicateKind::Copies,
        DuplicateKind::Readings,
        DuplicateKind::Books,
    ] {
        for (a_first, every) in [(false, true), (true, true), (false, false), (true, false)] {
            let goes = if a_first { 1 } else { 0 };
            let marks: &[(usize, usize)] = if every {
                &[(0, 1), (0, 2), (1, 2)]
            } else {
                &[(0, 1), (goes, 2)]
            };
            let ((ra, a), (rb, b)) = installed_pair().await;
            let [one, two, three] = three_marked((&ra, &a), (&rb, &b), kind, a_first, marks).await;
            let remains = match kind {
                DuplicateKind::Copies => a.merge_copies(two, one).await.unwrap(),
                DuplicateKind::Readings => a.merge_readings(two, one).await.unwrap(),
                DuplicateKind::Books => a.merge_books(one, two).await.unwrap().remains,
            };
            assert_eq!(remains, if a_first { one } else { two }, "{kind:?}");
            exchange((&ra, &a), (&rb, &b)).await;
            for s in [&a, &b] {
                assert_eq!(
                    count(s, "SELECT count(*) FROM not_duplicates").await,
                    1,
                    "{kind:?} {a_first}"
                );
                assert!(
                    groups(&s.possible_duplicates().await.unwrap(), kind).is_empty(),
                    "{kind:?} {a_first}"
                );
                let marked = groups(&s.marked_not_duplicates().await.unwrap(), kind);
                assert_eq!(marked.len(), 1, "{kind:?} {a_first}");
                assert_eq!(marked[0].len(), 2, "{kind:?} {a_first}");
            }
            let mut left = groups(&a.marked_not_duplicates().await.unwrap(), kind)[0].clone();
            left.sort_unstable();
            let mut want = vec![remains, three];
            want.sort_unstable();
            assert_eq!(left, want, "{kind:?} {a_first}");
        }
    }
}

/// Three books alike on both devices. While one folds the first and the second into one, the
/// other, not yet synced, marks the book the fold removes and the third as two books, and the
/// first and the second too. On
/// both, the book left and the third are marked, so their group stays out of the listing, and
/// the mark of the two folded into one leaves nothing listed or marked.
#[tokio::test]
async fn marks_made_elsewhere_on_a_book_folded_away_name_the_book_kept() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let [one, two, three] =
        three_marked((&ra, &a), (&rb, &b), DuplicateKind::Books, true, &[]).await;
    let on_b: Vec<i64> = {
        let mut ids = Vec::new();
        for id in [one, two, three] {
            let gid = ra
                .gid_of(&mut a.pool().acquire().await.unwrap(), "books", id)
                .await
                .unwrap()
                .unwrap();
            let key = rb
                .key_for_gid(&mut b.pool().acquire().await.unwrap(), "books", gid)
                .await
                .unwrap()
                .unwrap();
            ids.push(serde_json::from_str::<Vec<i64>>(&key).unwrap()[0]);
        }
        ids
    };
    let remains = a.merge_books(one, two).await.unwrap().remains;
    let goes = if remains == one { on_b[1] } else { on_b[0] };
    b.mark_not_duplicates(DuplicateKind::Books, &[goes, on_b[2]])
        .await
        .unwrap();
    b.mark_not_duplicates(DuplicateKind::Books, &[on_b[0], on_b[1]])
        .await
        .unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        assert_eq!(
            count(s, "SELECT count(*) FROM books WHERE title = 'Felix Holt'").await,
            2
        );
        let found = s.possible_duplicates().await.unwrap();
        assert!(groups(&found, DuplicateKind::Books).is_empty(), "{found:?}");
        let marked = groups(
            &s.marked_not_duplicates().await.unwrap(),
            DuplicateKind::Books,
        );
        assert_eq!(marked.len(), 1, "{marked:?}");
        assert_eq!(marked[0].len(), 2, "{marked:?}");
    }
    let mut left = groups(
        &a.marked_not_duplicates().await.unwrap(),
        DuplicateKind::Books,
    )[0]
    .clone();
    left.sort_unstable();
    let mut want = vec![remains, three];
    want.sort_unstable();
    assert_eq!(left, want);
}

/// While one device folds two books, the other, not yet synced, marks the same two as two books.
/// Once both hear of both, the mark names one book twice, means nothing, and goes on both.
#[tokio::test]
async fn a_mark_of_a_pair_folded_elsewhere_goes() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    alike_on_two_devices((&ra, &a), (&rb, &b)).await;
    let felix = |s: &Storage| {
        let pool = s.pool().clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT id FROM books WHERE title = 'Felix Holt'")
                .fetch_all(&pool)
                .await
                .unwrap()
        }
    };
    let (on_a, on_b) = (felix(&a).await, felix(&b).await);
    a.merge_books(on_a[0], on_a[1]).await.unwrap();
    b.mark_not_duplicates(DuplicateKind::Books, &on_b)
        .await
        .unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        assert_eq!(felix(s).await.len(), 1);
        assert_eq!(
            count(
                s,
                "SELECT count(*) FROM not_duplicates WHERE book_a IS NOT NULL"
            )
            .await,
            0
        );
    }
}
