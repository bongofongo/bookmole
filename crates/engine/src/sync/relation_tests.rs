//! Parts and wholes between two devices, one of which may be a build from before the table.

use fongo_sync_sqlite::Replica;

use super::tests::{exchange, installed_pair, send};
use crate::book::Book;
use crate::storage::{Source, Storage};

async fn item(s: &Storage, title: &str) -> i64 {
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

async fn id_of(s: &Storage, title: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM books WHERE title = ?")
        .bind(title)
        .fetch_one(s.pool())
        .await
        .unwrap()
}

/// Every tie as (part's title, whole's title, position, locator, source).
async fn ties(s: &Storage) -> Vec<(String, String, Option<i64>, Option<String>, String)> {
    sqlx::query_as(
        "SELECT p.title, w.title, r.position, r.locator, r.source
           FROM item_relations r
           JOIN books p ON p.id = r.book_id
           JOIN books w ON w.id = r.other_id
          WHERE r.relation = 'part-of'
          ORDER BY p.title, w.title",
    )
    .fetch_all(s.pool())
    .await
    .unwrap()
}

/// A build from before the table: its registry does not declare the collection.
async fn older_replica(s: &Storage) -> Replica {
    let collections = super::registry()
        .unwrap()
        .collections()
        .iter()
        .filter(|c| c.name != "item_relations")
        .cloned()
        .collect();
    let mut conn = s.pool().acquire().await.unwrap();
    let older = super::replica_of_columns(&mut conn, collections).await;
    older.install(&mut conn).await.unwrap();
    older
}

async fn updated(s: &Storage) -> Replica {
    let replica = super::replica().unwrap();
    replica
        .install(&mut s.pool().acquire().await.unwrap())
        .await
        .unwrap();
    replica
}

const VOLUME: &str = "The Cambridge Companion to George Eliot";
const CHAPTER: &str = "George Eliot and Science";

#[tokio::test]
async fn a_part_arrives_with_its_place_and_a_later_edit_follows() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let volume = item(&a, VOLUME).await;
    let chapter = item(&a, CHAPTER).await;
    a.set_part_of(chapter, volume, Some(6), Some("98-118"), Source::Crossref)
        .await
        .unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    assert_eq!(ties(&b).await, ties(&a).await);
    let on_b = b.parts_of(id_of(&b, VOLUME).await).await.unwrap();
    assert_eq!(on_b.len(), 1);
    assert_eq!(on_b[0].book_id, id_of(&b, CHAPTER).await);

    b.set_part_of(
        id_of(&b, CHAPTER).await,
        id_of(&b, VOLUME).await,
        None,
        Some("98-119"),
        Source::User,
    )
    .await
    .unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    assert_eq!(
        ties(&a).await,
        [(
            CHAPTER.to_owned(),
            VOLUME.to_owned(),
            None,
            Some("98-119".to_owned()),
            "user".to_owned()
        )]
    );

    assert!(
        b.remove_part_of(id_of(&b, CHAPTER).await, id_of(&b, VOLUME).await)
            .await
            .unwrap()
    );
    exchange((&ra, &a), (&rb, &b)).await;
    assert!(ties(&a).await.is_empty());
    assert_eq!(a.count_books(&Default::default()).await.unwrap(), 2);
}

/// Each device says one of two items is a part of the other before seeing what the other said.
/// Both ties arrive on both; each list still ends, and neither device adds to the ring.
#[tokio::test]
async fn a_ring_written_on_two_devices_is_kept_and_never_followed_round() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let (x, y) = (
        item(&a, "Scenes of Clerical Life").await,
        item(&a, "Janet's Repentance").await,
    );
    exchange((&ra, &a), (&rb, &b)).await;
    a.set_part_of(y, x, None, None, Source::User).await.unwrap();
    b.set_part_of(
        id_of(&b, "Scenes of Clerical Life").await,
        id_of(&b, "Janet's Repentance").await,
        None,
        None,
        Source::User,
    )
    .await
    .unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        assert_eq!(ties(s).await.len(), 2);
        let x = id_of(s, "Scenes of Clerical Life").await;
        let y = id_of(s, "Janet's Repentance").await;
        assert_eq!(s.parts_of(x).await.unwrap().len(), 1);
        assert_eq!(s.wholes_of(x).await.unwrap().len(), 1);
        let z = item(s, "Chapter 1").await;
        s.set_part_of(z, y, None, None, Source::User).await.unwrap();
        assert!(s.set_part_of(x, z, None, None, Source::User).await.is_err());
    }
}

/// A fold made on one device carries the ties of the item that went to the one that stayed, on
/// the device the fold arrives at too.
#[tokio::test]
async fn a_fold_carries_ties_to_the_other_device() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let volume = item(&a, VOLUME).await;
    let chapter = item(&a, CHAPTER).await;
    let again = item(&a, "Eliot and Science").await;
    a.set_part_of(again, volume, None, Some("98-118"), Source::User)
        .await
        .unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    a.merge_books(again, chapter).await.unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        let ties = ties(s).await;
        assert_eq!(ties.len(), 1, "{ties:?}");
        assert_eq!(ties[0].1, VOLUME);
        assert_eq!(ties[0].3.as_deref(), Some("98-118"));
        assert_eq!(s.count_books(&Default::default()).await.unwrap(), 2);
    }
}

/// A device on a build from before the table takes the items and shows no tie; what it writes
/// to the items meanwhile arrives as before. Updated, it shows the tie it was sent.
#[tokio::test]
async fn a_build_from_before_the_table_keeps_a_tie_for_the_build_that_reads_it() {
    let a = crate::Storage::open("sqlite::memory:").await.unwrap();
    let b = crate::Storage::open("sqlite::memory:").await.unwrap();
    let ra = updated(&a).await;
    let older = older_replica(&b).await;
    let volume = item(&a, VOLUME).await;
    let chapter = item(&a, CHAPTER).await;
    a.set_part_of(chapter, volume, Some(6), Some("98-118"), Source::User)
        .await
        .unwrap();
    send((&ra, &a), (&older, &b)).await;
    assert_eq!(b.count_books(&Default::default()).await.unwrap(), 2);
    assert!(ties(&b).await.is_empty());

    b.set_item_field(id_of(&b, CHAPTER).await, "volume", "1", Source::User)
        .await
        .unwrap();
    send((&older, &b), (&ra, &a)).await;
    assert_eq!(
        a.item_field(chapter, "volume")
            .await
            .unwrap()
            .unwrap()
            .value,
        "1"
    );
    assert_eq!(
        ties(&a).await.len(),
        1,
        "the older build's sync took nothing away"
    );

    let rb = updated(&b).await;
    assert_eq!(ties(&b).await, ties(&a).await);
    exchange((&ra, &a), (&rb, &b)).await;
    assert_eq!(ties(&b).await, ties(&a).await);
    assert_eq!(ties(&a).await.len(), 1);
}

/// A device on a build from before the table removes the whole for good. The tie goes with it
/// on the build that reads ties, and the part stays.
#[tokio::test]
async fn a_whole_removed_for_good_by_an_older_build_takes_the_tie_everywhere() {
    let a = crate::Storage::open("sqlite::memory:").await.unwrap();
    let b = crate::Storage::open("sqlite::memory:").await.unwrap();
    let ra = updated(&a).await;
    let older = older_replica(&b).await;
    let volume = item(&a, VOLUME).await;
    let chapter = item(&a, CHAPTER).await;
    a.set_part_of(chapter, volume, None, None, Source::User)
        .await
        .unwrap();
    send((&ra, &a), (&older, &b)).await;

    b.delete_book(id_of(&b, VOLUME).await).await.unwrap();
    send((&older, &b), (&ra, &a)).await;
    assert!(ties(&a).await.is_empty());
    let raw: i64 = sqlx::query_scalar("SELECT count(*) FROM item_relations")
        .fetch_one(a.pool())
        .await
        .unwrap();
    assert_eq!(raw, 0);
    assert_eq!(a.count_books(&Default::default()).await.unwrap(), 1);
    assert!(a.wholes_of(chapter).await.unwrap().is_empty());

    let rb = updated(&b).await;
    exchange((&ra, &a), (&rb, &b)).await;
    assert!(ties(&b).await.is_empty());
    assert_eq!(b.count_books(&Default::default()).await.unwrap(), 1);
}

/// A device on a build from before the table folds the part into another item. That build
/// moves no tie, and the device that reads ties moves them when the fold arrives: the item that
/// stays holds the ties of both. Nothing is tied to an item that is not there, and the older
/// device shows the same once updated.
#[tokio::test]
async fn a_fold_by_an_older_build_still_carries_ties_where_they_are_read() {
    let a = crate::Storage::open("sqlite::memory:").await.unwrap();
    let b = crate::Storage::open("sqlite::memory:").await.unwrap();
    let ra = updated(&a).await;
    let older = older_replica(&b).await;
    let volume = item(&a, VOLUME).await;
    let anthology = item(&a, "Victorian Science and Literature").await;
    let chapter = item(&a, CHAPTER).await;
    let again = item(&a, "Eliot and Science").await;
    a.set_part_of(chapter, volume, None, Some("98-118"), Source::User)
        .await
        .unwrap();
    a.set_part_of(again, anthology, None, Some("12-30"), Source::User)
        .await
        .unwrap();
    send((&ra, &a), (&older, &b)).await;

    let report = b
        .merge_books(
            id_of(&b, "Eliot and Science").await,
            id_of(&b, CHAPTER).await,
        )
        .await
        .unwrap();
    let stays: String = sqlx::query_scalar("SELECT title FROM books WHERE id = ?")
        .bind(report.remains)
        .fetch_one(b.pool())
        .await
        .unwrap();
    send((&older, &b), (&ra, &a)).await;

    assert_eq!(a.count_books(&Default::default()).await.unwrap(), 3);
    let left = ties(&a).await;
    let dangling: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM item_relations r
          WHERE NOT EXISTS (SELECT 1 FROM books b WHERE b.id = r.book_id)
             OR NOT EXISTS (SELECT 1 FROM books b WHERE b.id = r.other_id)",
    )
    .fetch_one(a.pool())
    .await
    .unwrap();
    assert_eq!(dangling, 0);
    assert_eq!(
        left.iter()
            .map(|t| (t.0.as_str(), t.1.as_str(), t.3.as_deref()))
            .collect::<Vec<_>>(),
        [
            (stays.as_str(), VOLUME, Some("98-118")),
            (
                stays.as_str(),
                "Victorian Science and Literature",
                Some("12-30")
            ),
        ]
    );

    let rb = updated(&b).await;
    exchange((&ra, &a), (&rb, &b)).await;
    assert_eq!(ties(&b).await, ties(&a).await);
    assert_eq!(ties(&a).await.len(), 2);
}
