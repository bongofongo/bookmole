//! Items' identifiers and details between two devices.

use fongo_sync_client::Apply;
use sqlx::Connection;

use super::Receiver;
use super::tests::{Side, exchange, installed_pair, outbox};
use crate::book::Book;
use crate::storage::{Source, Storage};

async fn book(s: &Storage, title: &str, isbn_13: Option<&str>) -> i64 {
    s.upsert_book(
        &Book {
            title: Some(title.into()),
            isbn_13: isbn_13.map(Into::into),
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap()
}

async fn detail(s: &Storage) -> (String, String) {
    let id: i64 = sqlx::query_scalar("SELECT id FROM books")
        .fetch_one(s.pool())
        .await
        .unwrap();
    let f = s.item_field(id, "volume").await.unwrap().unwrap();
    (f.value, f.source)
}

/// One device writes a detail's value and the other, later, only who gave it: each device ends
/// with one write's value and source together, never a provider's value marked as the user's.
#[tokio::test]
async fn a_detail_travels_with_who_gave_it() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let on_a = book(&a, "Middlemarch", None).await;
    a.set_item_field(on_a, "volume", "1", Source::OpenLibrary)
        .await
        .unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    let on_b: i64 = sqlx::query_scalar("SELECT id FROM books")
        .fetch_one(b.pool())
        .await
        .unwrap();

    a.set_item_field(on_a, "volume", "2", Source::OpenLibrary)
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    b.set_item_field(on_b, "volume", "1", Source::User)
        .await
        .unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    let (on_a, on_b) = (detail(&a).await, detail(&b).await);
    assert_eq!(on_a, on_b);
    assert!(
        on_a == ("1".into(), "user".into()) || on_a == ("2".into(), "openlibrary".into()),
        "{on_a:?}"
    );
}

/// Applies what `from` wrote on `to` as a sync does, its pull read whole, and says whether it
/// brought in something that may now be held twice.
async fn arrive(from: Side<'_>, to: Side<'_>) -> bool {
    let out = outbox(from).await;
    let mut receiver = Receiver::default();
    let mut conn = to.1.pool().acquire().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    receiver.apply(&mut tx, to.0, &out.changes).await.unwrap();
    receiver.caught_up(&mut tx, to.0).await.unwrap();
    tx.commit().await.unwrap();
    drop(conn);
    let mut conn = from.1.pool().acquire().await.unwrap();
    from.0.acknowledge(&mut conn, out.through).await.unwrap();
    to.1.duplicates_arrived(&receiver.arrived).await.unwrap()
}

/// Books given one DOI elsewhere that are not made one, since their ISBNs name different
/// books, are told of as duplicates arriving, once; a pair arriving that is made one is not.
#[tokio::test]
async fn an_unjoined_pair_sharing_an_identifier_is_told_of_as_arriving() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let middlemarch = book(&a, "Middlemarch", Some("9780141439549")).await;
    let romola = book(&a, "Romola", Some("9780140434705")).await;
    assert!(!arrive((&ra, &a), (&rb, &b)).await);

    for id in [middlemarch, romola] {
        a.link_item_identifier(id, "doi", "10.5555/same", Source::User)
            .await
            .unwrap();
    }
    assert!(
        arrive((&ra, &a), (&rb, &b)).await,
        "a pair newly sharing one"
    );
    a.link_item_identifier(middlemarch, "arxiv", "2401.00001", Source::User)
        .await
        .unwrap();
    assert!(
        !arrive((&ra, &a), (&rb, &b)).await,
        "an identifier no other book has; the pair was already told of"
    );

    let felix = book(&a, "Felix Holt", None).await;
    let study = book(&a, "Felix Holt, a study", None).await;
    assert!(!arrive((&ra, &a), (&rb, &b)).await);
    for id in [felix, study] {
        a.link_item_identifier(id, "doi", "10.5555/felix", Source::User)
            .await
            .unwrap();
    }
    assert!(
        !arrive((&ra, &a), (&rb, &b)).await,
        "made one as it arrived, so not a duplicate"
    );
    let books: i64 = sqlx::query_scalar("SELECT count(*) FROM books")
        .fetch_one(b.pool())
        .await
        .unwrap();
    assert_eq!(books, 3);
}

/// An offer the reader dismissed on the book folded away stays dismissed on the one that
/// remains.
#[tokio::test]
async fn a_dismissed_offer_stays_dismissed_through_a_join() {
    let ((_, a), _) = installed_pair().await;
    let first = book(&a, "Middlemarch", None).await;
    let second = book(&a, "Middlemarch, again", None).await;
    let offer = a
        .suggest_for_item(second, "crossref", "10.5555/same", "{}")
        .await
        .unwrap();
    assert!(a.dismiss_item_suggestion(offer).await.unwrap());
    a.link_item_identifier(first, "doi", "10.5555/same", Source::User)
        .await
        .unwrap();
    a.link_and_join(second, "doi", "10.5555/same", Source::User)
        .await
        .unwrap();
    let remains: i64 = sqlx::query_scalar("SELECT id FROM books")
        .fetch_one(a.pool())
        .await
        .unwrap();
    assert!(a.item_suggestions(remains).await.unwrap().is_empty());
    assert_eq!(
        a.suggest_for_item(remains, "crossref", "10.5555/same", "{}")
            .await
            .unwrap(),
        offer,
        "the same offer, still dismissed"
    );
    assert!(a.item_suggestions(remains).await.unwrap().is_empty());
}

async fn is_removed(s: &Storage, id: i64) -> bool {
    s.is_removed(id).await.unwrap()
}

/// A device removes a book before hearing that another folded a second book into it. The fold
/// keeps the book in the library: the removal is undone once a pull has read the whole log, even
/// where the sync that brought the fold stopped before then, and the undoing reaches the device
/// that folded. A removal made knowing of the fold stands.
#[tokio::test]
async fn a_removal_not_knowing_of_a_fold_is_undone_and_one_knowing_of_it_stands() {
    use super::{receive, settle_clashes};

    let ((ra, a), (rb, b)) = installed_pair().await;
    let k = book(&a, "Middlemarch", None).await;
    exchange((&ra, &a), (&rb, &b)).await;
    let k_on_b: i64 = sqlx::query_scalar("SELECT id FROM books")
        .fetch_one(b.pool())
        .await
        .unwrap();
    let g = book(&b, "Middlemarch, notes", None).await;
    b.merge_books(g, k_on_b).await.unwrap();
    a.remove_book(k, a.removal_now()).await.unwrap();

    let out = outbox((&rb, &b)).await;
    receive(&a, &ra, &out.changes).await.unwrap();
    let mut conn = b.pool().acquire().await.unwrap();
    rb.acknowledge(&mut conn, out.through).await.unwrap();
    drop(conn);
    let on_a: i64 = sqlx::query_scalar("SELECT id FROM books")
        .fetch_one(a.pool())
        .await
        .unwrap();
    assert!(
        is_removed(&a, on_a).await,
        "the pull has not read the whole log yet"
    );
    settle_clashes(&a, &ra).await.unwrap();
    assert!(!is_removed(&a, on_a).await, "undone once it has");
    exchange((&ra, &a), (&rb, &b)).await;
    let on_b: i64 = sqlx::query_scalar("SELECT id FROM books")
        .fetch_one(b.pool())
        .await
        .unwrap();
    assert!(!is_removed(&b, on_b).await);

    a.remove_book(on_a, a.removal_now()).await.unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    for side in [(&ra, &a), (&rb, &b)] {
        settle_clashes(side.1, side.0).await.unwrap();
    }
    exchange((&ra, &a), (&rb, &b)).await;
    assert!(is_removed(&a, on_a).await, "removed knowing of the fold");
    assert!(is_removed(&b, on_b).await);
}

/// Covers a join made in a sync leaves no book naming are removed once the sync is done.
#[tokio::test]
async fn a_join_made_in_a_sync_removes_the_cover_it_leaves_unused() {
    use super::removed_for_good_tests::{library, sync};

    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let on_a = a
        .engine
        .save_book(&Book {
            title: Some("Middlemarch".into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap();
    sync(a, &server).await;
    sync(b, &server).await;
    let k_on_b: i64 = sqlx::query_scalar("SELECT id FROM books")
        .fetch_one(b.engine.storage().pool())
        .await
        .unwrap();
    let other = b
        .engine
        .save_book(&Book {
            title: Some("Middlemarch, preprint".into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap();
    let images = b.root.join("database/images");
    std::fs::create_dir_all(&images).unwrap();
    let mut files = Vec::new();
    for (id, name) in [(k_on_b, "kept.jpg"), (other, "left.jpg")] {
        let path = images.join(name);
        std::fs::write(&path, b"cover").unwrap();
        let cover = crate::images::CoverFile {
            path: path.clone(),
            thumb_path: None,
            metrics: None,
        };
        b.engine
            .storage()
            .set_cover(id, &cover, None)
            .await
            .unwrap();
        files.push(path);
    }
    a.engine
        .link_item_identifier(on_a, "doi", "10.5555/middlemarch")
        .await
        .unwrap();
    sync(a, &server).await;
    b.engine
        .link_item_identifier(other, "doi", "10.5555/middlemarch")
        .await
        .unwrap();
    sync(b, &server).await;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM books")
        .fetch_one(b.engine.storage().pool())
        .await
        .unwrap();
    assert_eq!(left, 1, "joined in the sync");
    let kept: Option<String> = sqlx::query_scalar("SELECT cover_path FROM books")
        .fetch_one(b.engine.storage().pool())
        .await
        .unwrap();
    let kept = std::path::PathBuf::from(kept.unwrap());
    for path in &files {
        assert_eq!(path.exists(), *path == kept, "{path:?}");
    }
}
