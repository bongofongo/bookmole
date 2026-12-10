//! Parts and wholes between two devices, one of which may be a build from before the table.

use fongo_sync_sqlite::Replica;
use fongo_sync_sqlite::core::Change;

use super::tests::{exchange, installed_pair, send};
use super::{receive, settle_clashes};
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
          ORDER BY p.title, w.title, r.source",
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
    a.set_part_of(chapter, volume, Some(6), Some("98-118"), Source::User)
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

/// One device has the reader's tie, the other a provider's tie of the two the other way round,
/// each written before the other arrived. On both, both rows are kept and the reader's is the one
/// shown.
#[tokio::test]
async fn a_providers_tie_against_the_readers_arrives_kept_and_not_shown() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let (volume, chapter) = (item(&a, VOLUME).await, item(&a, CHAPTER).await);
    exchange((&ra, &a), (&rb, &b)).await;
    a.set_part_of(chapter, volume, None, Some("98-118"), Source::User)
        .await
        .unwrap();
    b.set_part_of(
        id_of(&b, VOLUME).await,
        id_of(&b, CHAPTER).await,
        None,
        None,
        Source::Crossref,
    )
    .await
    .unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        assert_eq!(ties(s).await.len(), 2);
        let volume = id_of(s, VOLUME).await;
        let chapter = id_of(s, CHAPTER).await;
        let parts = s.parts_of(volume).await.unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(
            (parts[0].book_id, parts[0].source.as_str()),
            (chapter, "user")
        );
        assert!(s.parts_of(chapter).await.unwrap().is_empty());
        assert!(s.wholes_of(volume).await.unwrap().is_empty());
    }
}

/// One device has Zotero's statement of a pair, the other Crossref's; each arrives where the
/// other was first, and Zotero's shows on both.
#[tokio::test]
async fn zotero_s_tie_shows_over_crossref_s_whichever_arrives_second() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let (chapter, volume) = (item(&a, CHAPTER).await, item(&a, VOLUME).await);
    exchange((&ra, &a), (&rb, &b)).await;
    sqlx::query(
        "INSERT INTO item_relations (book_id, relation, other_id, locator, source, created_at)
         VALUES (?, 'part-of', ?, '98-118', 'zotero', 0)",
    )
    .bind(chapter)
    .bind(volume)
    .execute(a.pool())
    .await
    .unwrap();
    b.set_part_of(
        id_of(&b, CHAPTER).await,
        id_of(&b, VOLUME).await,
        None,
        Some("99"),
        Source::Crossref,
    )
    .await
    .unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        assert_eq!(ties(s).await.len(), 2);
        let parts = s.parts_of(id_of(s, VOLUME).await).await.unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(
            (parts[0].source.as_str(), parts[0].locator.as_deref()),
            ("zotero", Some("98-118"))
        );
    }
}

/// A fold moves the ties of the item that goes to the one that stays, on the device that folds
/// before anything is exchanged, and on the device the fold arrives at. A tie between the two
/// is dropped on both, and what each source said of a third item stays that source's.
#[tokio::test]
async fn a_fold_carries_ties_to_the_other_device() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let volume = item(&a, VOLUME).await;
    let chapter = item(&a, CHAPTER).await;
    let again = item(&a, "Eliot and Science").await;
    a.set_part_of(again, volume, None, Some("98-118"), Source::User)
        .await
        .unwrap();
    a.set_part_of(chapter, volume, Some(6), Some("99"), Source::Crossref)
        .await
        .unwrap();
    a.set_part_of(again, chapter, None, None, Source::Crossref)
        .await
        .unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    assert_eq!(ties(&b).await.len(), 3);

    let report = a.merge_books(again, chapter).await.unwrap();
    let stays: String = sqlx::query_scalar("SELECT title FROM books WHERE id = ?")
        .bind(report.remains)
        .fetch_one(a.pool())
        .await
        .unwrap();
    let moved = [
        (
            stays.clone(),
            VOLUME.to_owned(),
            Some(6),
            Some("99".to_owned()),
            "crossref".to_owned(),
        ),
        (
            stays.clone(),
            VOLUME.to_owned(),
            None,
            Some("98-118".to_owned()),
            "user".to_owned(),
        ),
    ];
    assert_eq!(ties(&a).await, moved, "on the device that folded");
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        assert_eq!(ties(s).await, moved);
        let shown = s.parts_of(id_of(s, VOLUME).await).await.unwrap();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].source, "user");
        assert_eq!(s.count_books(&Default::default()).await.unwrap(), 2);
    }
}

type Device = (Replica, Storage);

async fn device() -> Device {
    let s = crate::Storage::open("sqlite::memory:").await.unwrap();
    let replica = updated(&s).await;
    (replica, s)
}

async fn take(d: &Device) -> Vec<Change> {
    let mut conn = d.1.pool().acquire().await.unwrap();
    d.0.collect(&mut conn).await.unwrap();
    let out = d.0.outbox(&mut conn, 1_000_000).await.unwrap();
    d.0.acknowledge(&mut conn, out.through).await.unwrap();
    out.changes
}

async fn give(d: &Device, changes: &[Change]) {
    receive(&d.1, &d.0, changes).await.unwrap();
    let settled = settle_clashes(&d.1, &d.0).await.unwrap();
    assert!(
        settled.applied.held.is_empty(),
        "{:?}",
        settled.applied.held
    );
}

/// Every device gives every other what it has, until none has anything to give.
async fn mesh(devices: &[&Device]) {
    for _ in 0..12 {
        let mut quiet = true;
        for (i, from) in devices.iter().enumerate() {
            let changes = take(from).await;
            if changes.is_empty() {
                continue;
            }
            quiet = false;
            for (j, to) in devices.iter().enumerate() {
                if i != j {
                    give(to, &changes).await;
                }
            }
        }
        if quiet {
            return;
        }
    }
    panic!("the devices never went quiet");
}

/// Every row of the table by titles, whatever its relation.
async fn rows(s: &Storage) -> Vec<(String, String, String, Option<String>, String)> {
    sqlx::query_as(
        "SELECT p.title, r.relation, w.title, r.locator, r.source
           FROM item_relations r
           JOIN books p ON p.id = r.book_id
           JOIN books w ON w.id = r.other_id
          ORDER BY 1, 2, 3, 5",
    )
    .fetch_all(s.pool())
    .await
    .unwrap()
}

/// The parts shown of the book titled `whole`: (title, locator, source).
async fn shown(s: &Storage, whole: &str) -> Vec<(String, Option<String>, String)> {
    let mut out = Vec::new();
    for part in s.parts_of(id_of(s, whole).await).await.unwrap() {
        let title: String = sqlx::query_scalar("SELECT title FROM books WHERE id = ?")
            .bind(part.book_id)
            .fetch_one(s.pool())
            .await
            .unwrap();
        out.push((title, part.locator, part.source));
    }
    out
}

async fn tie(s: &Storage, part: &str, whole: &str, locator: &str, source: Source) {
    s.set_part_of(
        id_of(s, part).await,
        id_of(s, whole).await,
        None,
        Some(locator),
        source,
    )
    .await
    .unwrap();
}

/// A tie the reader made and then removed on one device, which no provider had stated, stays
/// removed on both when a provider states it on the other.
#[tokio::test]
async fn a_tie_the_reader_removed_is_not_brought_back_by_a_provider_elsewhere() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    item(&a, VOLUME).await;
    item(&a, CHAPTER).await;
    exchange((&ra, &a), (&rb, &b)).await;
    tie(&a, CHAPTER, VOLUME, "98-118", Source::User).await;
    assert!(
        a.remove_part_of(id_of(&a, CHAPTER).await, id_of(&a, VOLUME).await)
            .await
            .unwrap()
    );
    exchange((&ra, &a), (&rb, &b)).await;
    tie(&b, CHAPTER, VOLUME, "99", Source::Crossref).await;
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        assert!(shown(s, VOLUME).await.is_empty());
        assert_eq!(
            rows(s)
                .await
                .iter()
                .map(|r| (r.1.as_str(), r.3.as_deref(), r.4.as_str()))
                .collect::<Vec<_>>(),
            [
                ("not-part-of", None, "user"),
                ("part-of", Some("99"), "crossref")
            ]
        );
    }
}

/// A provider's tie written on one device and the reader's written on another are two rows on
/// both, whichever was written last, and the reader's is the one shown. Taken back by the
/// reader, the tie stays hidden on every device however the provider's row changes after.
#[tokio::test]
async fn a_providers_tie_made_elsewhere_never_replaces_the_readers() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    item(&a, VOLUME).await;
    item(&a, CHAPTER).await;
    exchange((&ra, &a), (&rb, &b)).await;
    tie(&a, CHAPTER, VOLUME, "98-118", Source::User).await;
    std::thread::sleep(std::time::Duration::from_millis(5));
    tie(&b, CHAPTER, VOLUME, "99", Source::Crossref).await;
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        assert_eq!(ties(s).await.len(), 2);
        assert_eq!(
            shown(s, VOLUME).await,
            [(
                CHAPTER.to_owned(),
                Some("98-118".to_owned()),
                "user".to_owned()
            )]
        );
    }

    assert!(
        a.remove_part_of(id_of(&a, CHAPTER).await, id_of(&a, VOLUME).await)
            .await
            .unwrap()
    );
    exchange((&ra, &a), (&rb, &b)).await;
    tie(&b, CHAPTER, VOLUME, "100", Source::Crossref).await;
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        assert!(shown(s, VOLUME).await.is_empty());
        assert_eq!(
            rows(s)
                .await
                .iter()
                .map(|r| (r.1.as_str(), r.3.as_deref(), r.4.as_str()))
                .collect::<Vec<_>>(),
            [
                ("not-part-of", None, "user"),
                ("part-of", Some("100"), "crossref")
            ]
        );
    }
}

/// The reader ties one item on one device, a provider ties its double on another, and a third
/// device that saw neither folds the two. Both statements end on the item that stays, on all
/// three, and the reader's is shown. The same where two devices fold the pair opposite ways.
#[tokio::test]
async fn a_fold_elsewhere_keeps_the_readers_tie_beside_a_providers() {
    for both_fold in [false, true] {
        let (a, b, c) = (device().await, device().await, device().await);
        for title in [CHAPTER, "Eliot and Science", VOLUME] {
            item(&a.1, title).await;
        }
        mesh(&[&a, &b, &c]).await;
        tie(&a.1, CHAPTER, VOLUME, "98-118", Source::User).await;
        tie(&b.1, "Eliot and Science", VOLUME, "99", Source::Crossref).await;
        if both_fold {
            mesh(&[&a, &b, &c]).await;
        }
        let fold = async |d: &Device, goes: &str, stays: &str| {
            d.1.merge_books(id_of(&d.1, goes).await, id_of(&d.1, stays).await)
                .await
                .unwrap();
        };
        fold(&c, CHAPTER, "Eliot and Science").await;
        if both_fold {
            fold(&b, "Eliot and Science", CHAPTER).await;
        }
        mesh(&[&a, &b, &c]).await;
        let first = rows(&a.1).await;
        assert_eq!(first.len(), 2, "{first:?}");
        for d in [&a, &b, &c] {
            assert_eq!(rows(&d.1).await, first);
            let parts = shown(&d.1, VOLUME).await;
            assert_eq!(parts.len(), 1, "{parts:?}");
            assert_eq!(
                (parts[0].1.as_deref(), parts[0].2.as_str()),
                (Some("98-118"), "user")
            );
        }
    }
}

/// One device folds two items while another, not having seen the fold, says or changes a tie
/// between them. Wherever the two meet, no item is left tied to itself: not on the device the
/// fold arrives at, nor on the one the tie arrives at. Either item of the fold may be the part.
#[tokio::test]
async fn a_tie_between_two_items_folded_elsewhere_leaves_none_of_an_item_to_itself() {
    let (one, other) = ("Eliot and Science", CHAPTER);
    for (tied_before, part_goes) in [(false, true), (true, true), (false, false), (true, false)] {
        let (a, b) = (device().await, device().await);
        for title in [CHAPTER, "Eliot and Science", VOLUME] {
            item(&a.1, title).await;
        }
        let (part, whole) = if part_goes {
            (one, other)
        } else {
            (other, one)
        };
        if tied_before {
            tie(&a.1, part, whole, "1", Source::User).await;
        }
        mesh(&[&a, &b]).await;
        b.1.merge_books(id_of(&b.1, one).await, id_of(&b.1, other).await)
            .await
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        tie(&a.1, part, whole, "9", Source::User).await;
        mesh(&[&a, &b]).await;
        for d in [&a, &b] {
            let left: i64 = sqlx::query_scalar("SELECT count(*) FROM item_relations")
                .fetch_one(d.1.pool())
                .await
                .unwrap();
            assert_eq!(
                left, 0,
                "tied before the fold: {tied_before}, the part goes: {part_goes}"
            );
            assert_eq!(d.1.count_books(&Default::default()).await.unwrap(), 2);
        }
    }
}

/// Parts that position, locator and title do not tell apart are listed in the same order on
/// two devices that number their books differently.
#[tokio::test]
async fn parts_are_listed_in_one_order_on_every_device() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    // Books made on `b` first, so the two devices' local ids run in different orders.
    for n in 0..3 {
        item(&b, &format!("Filler {n}")).await;
    }
    let volume = item(&a, VOLUME).await;
    let mut parts = Vec::new();
    for (n, locator) in [
        None,
        None,
        None,
        Some("xi"),
        Some("ix"),
        Some("e12"),
        Some("7"),
    ]
    .into_iter()
    .enumerate()
    {
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO books (title, isbn_13, created_at, last_modified)
             VALUES ('Song', ?, 0, 0) RETURNING id",
        )
        .bind(format!("97800000000{n:02}"))
        .fetch_one(a.pool())
        .await
        .unwrap();
        a.set_part_of(id, volume, None, locator, Source::User)
            .await
            .unwrap();
        parts.push(id);
    }
    sqlx::query("UPDATE item_relations SET created_at = 0")
        .execute(a.pool())
        .await
        .unwrap();
    exchange((&rb, &b), (&ra, &a)).await;
    exchange((&ra, &a), (&rb, &b)).await;

    let listed = async |s: &Storage| {
        let mut out = Vec::new();
        for part in s.parts_of(id_of(s, VOLUME).await).await.unwrap() {
            let isbn: String = sqlx::query_scalar("SELECT isbn_13 FROM books WHERE id = ?")
                .bind(part.book_id)
                .fetch_one(s.pool())
                .await
                .unwrap();
            out.push((isbn, part.locator));
        }
        out
    };
    let on_a = listed(&a).await;
    assert_eq!(on_a.len(), 7);
    assert_eq!(listed(&b).await, on_a);
    let locators: Vec<Option<&str>> = on_a.iter().map(|p| p.1.as_deref()).collect();
    assert_eq!(
        locators,
        [
            Some("ix"),
            Some("xi"),
            Some("7"),
            Some("e12"),
            None,
            None,
            None
        ]
    );
}

/// Saying again what a source already says of a tie sends nothing.
#[tokio::test]
async fn saying_a_tie_again_sends_nothing() {
    let a = device().await;
    item(&a.1, VOLUME).await;
    item(&a.1, CHAPTER).await;
    tie(&a.1, CHAPTER, VOLUME, "98-118", Source::Crossref).await;
    assert!(!take(&a).await.is_empty());
    std::thread::sleep(std::time::Duration::from_millis(1100));
    tie(&a.1, CHAPTER, VOLUME, "98-118", Source::Crossref).await;
    assert_eq!(take(&a).await.len(), 0);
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

/// A device on a build from before the table folds two items, the reader's tie on one and a
/// provider's on the other naming one whole. The device that reads ties keeps both statements on
/// the item that stays and shows the reader's; the two statements one source made of another
/// whole become one. Both devices hold the same once the older one is updated.
#[tokio::test]
async fn a_fold_by_an_older_build_keeps_the_readers_tie_over_a_providers() {
    let a = crate::Storage::open("sqlite::memory:").await.unwrap();
    let b = crate::Storage::open("sqlite::memory:").await.unwrap();
    let ra = updated(&a).await;
    let older = older_replica(&b).await;
    let volume = item(&a, VOLUME).await;
    let anthology = item(&a, "Victorian Science and Literature").await;
    let chapter = item(&a, CHAPTER).await;
    let again = item(&a, "Eliot and Science").await;
    a.set_part_of(chapter, volume, Some(6), Some("98-118"), Source::User)
        .await
        .unwrap();
    a.set_part_of(again, volume, Some(7), Some("99"), Source::Crossref)
        .await
        .unwrap();
    a.set_part_of(chapter, anthology, None, Some("12-30"), Source::User)
        .await
        .unwrap();
    a.set_part_of(again, anthology, None, Some("12-31"), Source::User)
        .await
        .unwrap();
    send((&ra, &a), (&older, &b)).await;
    b.merge_books(
        id_of(&b, "Eliot and Science").await,
        id_of(&b, CHAPTER).await,
    )
    .await
    .unwrap();
    send((&older, &b), (&ra, &a)).await;

    let rb = updated(&b).await;
    exchange((&ra, &a), (&rb, &b)).await;
    assert_eq!(ties(&b).await, ties(&a).await);
    let left = ties(&a).await;
    assert_eq!(
        left.iter()
            .map(|t| (t.1.as_str(), t.4.as_str()))
            .collect::<Vec<_>>(),
        [
            ("The Cambridge Companion to George Eliot", "crossref"),
            ("The Cambridge Companion to George Eliot", "user"),
            ("Victorian Science and Literature", "user"),
        ],
        "{left:?}"
    );
    for s in [&a, &b] {
        let shown = s.parts_of(id_of(s, VOLUME).await).await.unwrap();
        assert_eq!(shown.len(), 1);
        assert_eq!(
            (shown[0].source.as_str(), shown[0].locator.as_deref()),
            ("user", Some("98-118"))
        );
    }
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
