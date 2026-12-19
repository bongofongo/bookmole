//! A reference names the same thing on every device, through every way two rows become one: a
//! merge of books here or on another device, declared to sync or refused, a highlight folded into
//! its twin by that merge or by the identity rehash, two or three devices marking the same
//! passage, adding the same ISBN or writing the same note file. Lists are never folded.

use super::Receiver;
use super::engine_tests::{Device, converge, create, device, join, sync, sync_with};
use super::test_server::TestServer;
use super::tests::{Side, exchange, installed_pair, settle};
use crate::book::Book;
use crate::refs::{Ref, RefKind};
use crate::storage::{NewHighlight, NewNoteMeta, Storage};

const PASSAGE: &str = "Who can quit young lives after being long in company with them?";

fn book(title: &str) -> Book {
    Book {
        title: Some(title.into()),
        authors: vec!["George Eliot".into()],
        ..Default::default()
    }
}

fn passage(text: &str) -> NewHighlight {
    NewHighlight {
        text: text.into(),
        chapter: Some("Finale".into()),
        page: Some(838),
        pos0: None,
        pos1: None,
        ko_datetime: None,
        ko_datetime_updated: None,
        color: None,
        note: None,
        source: "koreader".into(),
    }
}

async fn mark(s: &Storage, book: i64, text: &str) -> i64 {
    s.insert_highlight(book, &passage(text))
        .await
        .unwrap()
        .unwrap()
}

/// `id` on `from`, as `to` numbers the same row.
async fn there(from: Side<'_>, to: Side<'_>, table: &str, id: i64) -> i64 {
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

async fn resolves(s: &Storage, kind: RefKind, r: Ref) -> Option<i64> {
    s.resolve_ref(Some(kind), r)
        .await
        .unwrap()
        .map(|(_, id)| id)
}

async fn sound(s: &Storage) {
    let broken: Vec<(String,)> = sqlx::query_as("SELECT \"table\" FROM pragma_foreign_key_check")
        .fetch_all(s.pool())
        .await
        .unwrap();
    assert!(broken.is_empty(), "{broken:?}");
}

/// Two devices asking for a reference to one synced row make the same one: its sync id.
#[tokio::test]
async fn two_devices_minting_for_one_synced_row_agree() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let one = a.upsert_book(&book("Middlemarch"), None).await.unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    let one_b = there((&ra, &a), (&rb, &b), "books", one).await;
    let on_a = a.ensure_ref(RefKind::Item, one).await.unwrap();
    let on_b = b.ensure_ref(RefKind::Item, one_b).await.unwrap();
    assert_eq!(on_a, on_b);
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM item_refs")
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert_eq!(n, 1);
    }
}

/// A merge of two books here moves the folded book's references to the one that remains, and the
/// other device, applying the fold, does the same; so do the ones made there for either book
/// before it heard of the fold.
#[tokio::test]
async fn item_references_follow_a_merge_of_books_on_every_device() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let one = a.upsert_book(&book("Middlemarch"), None).await.unwrap();
    let two = a
        .upsert_book(&book("Middlemarch, a study"), None)
        .await
        .unwrap();
    // Before sync has named the row: a random reference.
    let three = a
        .upsert_book(&book("Middlemarch, the first part"), None)
        .await
        .unwrap();
    let early = a.ensure_ref(RefKind::Item, three).await.unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    let (one_b, two_b) = (
        there((&ra, &a), (&rb, &b), "books", one).await,
        there((&ra, &a), (&rb, &b), "books", two).await,
    );
    let of_two = a.ensure_ref(RefKind::Item, two).await.unwrap();

    let report = a.merge_books(two, one).await.unwrap();
    let remains = a.merge_books(three, report.remains).await.unwrap().remains;
    // The other device names both books before it hears of the fold.
    let on_b = [
        b.ensure_ref(RefKind::Item, one_b).await.unwrap(),
        b.ensure_ref(RefKind::Item, two_b).await.unwrap(),
    ];
    assert!(on_b.contains(&of_two), "made from the same sync id");
    exchange((&ra, &a), (&rb, &b)).await;

    let remains_b = there((&ra, &a), (&rb, &b), "books", remains).await;
    for (s, remains) in [(&a, remains), (&b, remains_b)] {
        for r in [early, of_two, on_b[0], on_b[1]] {
            assert_eq!(resolves(s, RefKind::Item, r).await, Some(remains), "{r}");
        }
        sound(s).await;
    }
    let shown_a = a.ref_of(RefKind::Item, remains).await.unwrap();
    let shown_b = b.ref_of(RefKind::Item, remains_b).await.unwrap();
    assert_eq!(shown_a, shown_b, "every device shows the smallest");
}

/// The same passage marked in both books: the merge folds the two highlights, and the folded
/// one's references, note and card name the one kept, here and on the other device, whichever
/// of the two rows sync keeps.
#[tokio::test]
async fn passage_references_follow_a_highlight_folded_in_a_merge() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let one = a.upsert_book(&book("Middlemarch"), None).await.unwrap();
    let two = a
        .upsert_book(&book("Middlemarch, a study"), None)
        .await
        .unwrap();
    let h1 = mark(&a, one, PASSAGE).await;
    let h2 = mark(&a, two, PASSAGE).await;
    let r1 = a.ensure_ref(RefKind::Passage, h1).await.unwrap();
    let r2 = a.ensure_ref(RefKind::Passage, h2).await.unwrap();
    let note = write_note(&a, "notes/dorothea.md").await;
    sqlx::query("UPDATE notes SET highlight_id = ? WHERE id = ?")
        .bind(h2)
        .bind(note)
        .execute(a.pool())
        .await
        .unwrap();
    a.insert_flashcard(one, Some(h1), "ardent", None)
        .await
        .unwrap();
    exchange((&ra, &a), (&rb, &b)).await;

    let report = a.merge_books(two, one).await.unwrap();
    assert_eq!(report.highlights_dropped, 1);
    exchange((&ra, &a), (&rb, &b)).await;

    for s in [&a, &b] {
        let kept: Vec<i64> = sqlx::query_scalar("SELECT id FROM highlights")
            .fetch_all(s.pool())
            .await
            .unwrap();
        assert_eq!(kept.len(), 1);
        for r in [r1, r2] {
            assert_eq!(resolves(s, RefKind::Passage, r).await, Some(kept[0]), "{r}");
        }
        let anchored: Vec<Option<i64>> = sqlx::query_scalar(
            "SELECT highlight_id FROM notes UNION ALL SELECT highlight_id FROM flashcards",
        )
        .fetch_all(s.pool())
        .await
        .unwrap();
        assert_eq!(anchored, [Some(kept[0]), Some(kept[0])]);
        sound(s).await;
    }
}

/// Two devices mark the same passage of one book before either hears of the other's, and each
/// asks for a reference: sync makes the two highlights one, and both references name it.
#[tokio::test]
async fn passage_references_follow_two_devices_marking_the_same_passage() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let one = a.upsert_book(&book("Middlemarch"), None).await.unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    let one_b = there((&ra, &a), (&rb, &b), "books", one).await;
    let on_a = mark(&a, one, PASSAGE).await;
    let on_b = mark(&b, one_b, PASSAGE).await;
    let ra_ref = a.ensure_ref(RefKind::Passage, on_a).await.unwrap();
    let rb_ref = b.ensure_ref(RefKind::Passage, on_b).await.unwrap();
    assert_ne!(ra_ref, rb_ref);
    exchange((&ra, &a), (&rb, &b)).await;

    let mut shown = Vec::new();
    for s in [&a, &b] {
        let kept: Vec<i64> = sqlx::query_scalar("SELECT id FROM highlights")
            .fetch_all(s.pool())
            .await
            .unwrap();
        assert_eq!(kept.len(), 1);
        for r in [ra_ref, rb_ref] {
            assert_eq!(resolves(s, RefKind::Passage, r).await, Some(kept[0]), "{r}");
        }
        shown.push(s.ensure_ref(RefKind::Passage, kept[0]).await.unwrap());
        sound(s).await;
    }
    assert_eq!(shown[0], shown[1]);
    assert_eq!(shown[0], ra_ref.min(rb_ref));
}

/// The test the design names: a passage reference made on one device, once before it ever
/// synced and once after its highlight has a sync id, opens the same passage on another.
#[tokio::test]
async fn a_passage_reference_made_on_one_device_opens_the_same_passage_on_another() {
    let server = TestServer::default();
    let (a, b) = (device().await, device().await);
    let s = a.engine.storage();
    let book = s.upsert_book(&book("Middlemarch"), None).await.unwrap();
    let first = mark(s, book, PASSAGE).await;
    let before = a.engine.ensure_ref(RefKind::Passage, first).await.unwrap();

    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    let later = mark(s, book, "the growing good of the world").await;
    converge(&[&a, &b], &server).await;
    let gid = crate::sync::replica()
        .unwrap()
        .gid_of(&mut s.pool().acquire().await.unwrap(), "highlights", later)
        .await
        .unwrap()
        .expect("collected by the sync");
    let after = a.engine.ensure_ref(RefKind::Passage, later).await.unwrap();
    assert_eq!(after, Ref(gid.0), "a synced row's reference is its sync id");
    converge(&[&a, &b], &server).await;

    for (r, text) in [(before, PASSAGE), (after, "the growing good of the world")] {
        let uri = crate::refs::EntityUri::new(RefKind::Passage, r).to_string();
        for asked in [r.to_string(), uri] {
            let found = b.engine.passage_by_ref(&asked).await.unwrap();
            assert_eq!(found.text, text);
            assert_eq!(found.reference, Some(r));
            let resolved = b.engine.resolve_ref(&asked).await.unwrap();
            assert_eq!(resolved.id, Some(found.id));
        }
    }
}

/// The same passage marked in two books, both synced; one device merges the books, and the other
/// names both passages before it hears of it. After the exchange both references name the one
/// passage kept, on both devices.
#[tokio::test]
async fn passage_references_made_elsewhere_before_hearing_of_a_merge_follow_it() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let one = a.upsert_book(&book("Middlemarch"), None).await.unwrap();
    let two = a
        .upsert_book(&book("Middlemarch, a study"), None)
        .await
        .unwrap();
    let h1 = mark(&a, one, PASSAGE).await;
    let h2 = mark(&a, two, PASSAGE).await;
    exchange((&ra, &a), (&rb, &b)).await;
    let h1_b = there((&ra, &a), (&rb, &b), "highlights", h1).await;
    let h2_b = there((&ra, &a), (&rb, &b), "highlights", h2).await;

    let report = a.merge_books(two, one).await.unwrap();
    assert_eq!(report.highlights_dropped, 1);
    let r1 = b.ensure_ref(RefKind::Passage, h1_b).await.unwrap();
    let r2 = b.ensure_ref(RefKind::Passage, h2_b).await.unwrap();
    exchange((&ra, &a), (&rb, &b)).await;

    for s in [&a, &b] {
        let kept: Vec<i64> = sqlx::query_scalar("SELECT id FROM highlights")
            .fetch_all(s.pool())
            .await
            .unwrap();
        assert_eq!(kept.len(), 1);
        for r in [r1, r2] {
            assert_eq!(resolves(s, RefKind::Passage, r).await, Some(kept[0]), "{r}");
        }
        sound(s).await;
    }
}

/// A reference another device makes for a synced passage names the same passage here.
#[tokio::test]
async fn a_passage_reference_made_elsewhere_names_the_same_passage() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let one = a.upsert_book(&book("Middlemarch"), None).await.unwrap();
    let h = mark(&a, one, PASSAGE).await;
    exchange((&ra, &a), (&rb, &b)).await;
    let h_b = there((&ra, &a), (&rb, &b), "highlights", h).await;
    let r = b.ensure_ref(RefKind::Passage, h_b).await.unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    for (s, id) in [(&a, h), (&b, h_b)] {
        assert_eq!(resolves(s, RefKind::Passage, r).await, Some(id));
    }
}

/// Two devices add the same ISBN as two books and each names its own: sync finds them one book,
/// and both references name it on both.
#[tokio::test]
async fn item_references_follow_two_devices_adding_the_same_isbn() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let with_isbn = Book {
        isbn_13: Some("9780141439549".into()),
        ..book("Middlemarch")
    };
    let on_a = a.upsert_book(&with_isbn, None).await.unwrap();
    let on_b = b.upsert_book(&with_isbn, None).await.unwrap();
    let ra_ref = a.ensure_ref(RefKind::Item, on_a).await.unwrap();
    let rb_ref = b.ensure_ref(RefKind::Item, on_b).await.unwrap();
    exchange((&ra, &a), (&rb, &b)).await;

    for s in [&a, &b] {
        let kept: Vec<i64> = sqlx::query_scalar("SELECT id FROM books")
            .fetch_all(s.pool())
            .await
            .unwrap();
        assert_eq!(kept.len(), 1);
        for r in [ra_ref, rb_ref] {
            assert_eq!(resolves(s, RefKind::Item, r).await, Some(kept[0]), "{r}");
        }
        sound(s).await;
    }
}

async fn write_note(s: &Storage, path: &str) -> i64 {
    s.insert_note(
        NewNoteMeta {
            book_id: None,
            reading_id: None,
            highlight_id: None,
            page: None,
            location: None,
            file_path: path,
            title: "On Dorothea",
            kind: "note",
        },
        "She was not a saint.",
        &[],
    )
    .await
    .unwrap()
}

/// Two devices write a note at the same path and each names its own: sync finds them one note,
/// and both references name it on both.
#[tokio::test]
async fn note_references_follow_two_devices_writing_the_same_file() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let on_a = write_note(&a, "Middlemarch/Dorothea.md").await;
    let on_b = write_note(&b, "Middlemarch/Dorothea.md").await;
    let ra_ref = a.ensure_ref(RefKind::Note, on_a).await.unwrap();
    let rb_ref = b.ensure_ref(RefKind::Note, on_b).await.unwrap();
    exchange((&ra, &a), (&rb, &b)).await;

    for s in [&a, &b] {
        let kept: Vec<i64> = sqlx::query_scalar("SELECT id FROM notes")
            .fetch_all(s.pool())
            .await
            .unwrap();
        assert_eq!(kept.len(), 1);
        for r in [ra_ref, rb_ref] {
            assert_eq!(resolves(s, RefKind::Note, r).await, Some(kept[0]), "{r}");
        }
        sound(s).await;
    }
}

/// Requests for one row's reference made at once make one reference, not one each.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn references_asked_for_at_once_are_one() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("app.db").display());
    let s = Storage::connect(&url).await.unwrap();
    let book = s.upsert_book(&book("Middlemarch"), None).await.unwrap();
    for n in 0..20 {
        let h = mark(&s, book, &format!("{PASSAGE} ({n})")).await;
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let s = s.clone();
            tasks.push(tokio::spawn(async move {
                s.ensure_ref(RefKind::Passage, h).await.unwrap()
            }));
        }
        let mut got = Vec::new();
        for t in tasks {
            got.push(t.await.unwrap());
        }
        got.dedup();
        assert_eq!(got.len(), 1, "{got:?}");
        let rows: i64 =
            sqlx::query_scalar("SELECT count(*) FROM passage_refs WHERE highlight_id = ?")
                .bind(h)
                .fetch_one(s.pool())
                .await
                .unwrap();
        assert_eq!(rows, 1);
    }
}

/// Two editions with different ISBNs merged by hand: sync refuses to make the books one, so the
/// merge removes the folded book and its passage. References made to them on the other device
/// before it heard of the merge, and on this one before the merge, name the ones kept.
#[tokio::test]
async fn references_follow_a_merge_sync_refused_to_declare() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let edition = |title: &str, isbn: &str| Book {
        isbn_13: Some(isbn.into()),
        ..book(title)
    };
    let one = a
        .upsert_book(&edition("Middlemarch", "9780141439549"), None)
        .await
        .unwrap();
    let two = a
        .upsert_book(&edition("Middlemarch, a study", "9780199536757"), None)
        .await
        .unwrap();
    let h1 = mark(&a, one, PASSAGE).await;
    let h2 = mark(&a, two, PASSAGE).await;
    let made_here = [
        a.ensure_ref(RefKind::Passage, h1).await.unwrap(),
        a.ensure_ref(RefKind::Passage, h2).await.unwrap(),
    ];
    exchange((&ra, &a), (&rb, &b)).await;
    let (h1_b, h2_b) = (
        there((&ra, &a), (&rb, &b), "highlights", h1).await,
        there((&ra, &a), (&rb, &b), "highlights", h2).await,
    );
    let two_b = there((&ra, &a), (&rb, &b), "books", two).await;

    let remains = a.merge_books(two, one).await.unwrap().remains;
    let made_there = [
        b.ensure_ref(RefKind::Passage, h1_b).await.unwrap(),
        b.ensure_ref(RefKind::Passage, h2_b).await.unwrap(),
    ];
    let item_there = b.ensure_ref(RefKind::Item, two_b).await.unwrap();
    let held = settle((&ra, &a), (&rb, &b)).await;
    assert!(held.is_empty(), "{held:?}");

    let remains_b = there((&ra, &a), (&rb, &b), "books", remains).await;
    for (s, remains) in [(&a, remains), (&b, remains_b)] {
        let kept: Vec<i64> = sqlx::query_scalar("SELECT id FROM highlights")
            .fetch_all(s.pool())
            .await
            .unwrap();
        assert_eq!(kept.len(), 1);
        for r in made_here.into_iter().chain(made_there) {
            assert_eq!(resolves(s, RefKind::Passage, r).await, Some(kept[0]), "{r}");
        }
        assert_eq!(resolves(s, RefKind::Item, item_there).await, Some(remains));
        sound(s).await;
    }
}

/// A highlight on the earlier identity formula folded into its twin when a synced library opens:
/// a reference the other device made to it names the one kept, there and here.
#[tokio::test]
async fn a_reference_follows_a_highlight_the_rehash_folds_in_a_synced_library() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let one = a.upsert_book(&book("Middlemarch"), None).await.unwrap();
    let kept = mark(&a, one, PASSAGE).await;
    let twin: i64 = sqlx::query_scalar(
        "INSERT INTO highlights (book_id, text, page, pos0, ko_datetime, source, origin,
                                 identity_hash, created_at)
         SELECT book_id, text, page, pos0, ko_datetime, source, origin, printf('%064x', 1), 1
           FROM highlights WHERE id = ? RETURNING id",
    )
    .bind(kept)
    .fetch_one(a.pool())
    .await
    .unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    let twin_b = there((&ra, &a), (&rb, &b), "highlights", twin).await;
    let r = b.ensure_ref(RefKind::Passage, twin_b).await.unwrap();

    let mut conn = a.pool().acquire().await.unwrap();
    let folded = crate::storage::highlights::rehash_old_identities(&mut conn, 500)
        .await
        .unwrap();
    assert_eq!(folded, 1);
    drop(conn);
    let held = settle((&ra, &a), (&rb, &b)).await;
    assert!(held.is_empty(), "{held:?}");
    for s in [&a, &b] {
        let left: Vec<i64> = sqlx::query_scalar("SELECT id FROM highlights")
            .fetch_all(s.pool())
            .await
            .unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(resolves(s, RefKind::Passage, r).await, Some(left[0]));
    }
}

/// Three devices through a server: A merges two books holding one passage while B and C, not yet
/// told, name both passages and C hangs a card off the one folded away. C syncs first, then B,
/// then A; every reference and the card name the passage kept on all three.
#[tokio::test]
async fn references_and_a_card_follow_a_merge_on_three_devices() {
    let server = TestServer::default();
    let (a, b, c) = (device().await, device().await, device().await);
    let sa = a.engine.storage();
    let one = sa.upsert_book(&book("Middlemarch"), None).await.unwrap();
    let two = sa
        .upsert_book(&book("Middlemarch, a study"), None)
        .await
        .unwrap();
    mark(sa, one, PASSAGE).await;
    mark(sa, two, PASSAGE).await;
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    join(&c, &server, &code).await;
    converge(&[&a, &b, &c], &server).await;
    let passage_in = async |d: &super::engine_tests::Device, title: &str| -> i64 {
        sqlx::query_scalar(
            "SELECT h.id FROM highlights h JOIN books b ON b.id = h.book_id WHERE b.title = ?",
        )
        .bind(title)
        .fetch_one(d.engine.storage().pool())
        .await
        .unwrap()
    };
    let mut refs = Vec::new();
    for d in [&b, &c] {
        for title in ["Middlemarch", "Middlemarch, a study"] {
            let id = passage_in(d, title).await;
            refs.push(
                d.engine
                    .storage()
                    .ensure_ref(RefKind::Passage, id)
                    .await
                    .unwrap(),
            );
        }
    }
    let twin_c = passage_in(&c, "Middlemarch, a study").await;
    let book_c: i64 = sqlx::query_scalar("SELECT book_id FROM highlights WHERE id = ?")
        .bind(twin_c)
        .fetch_one(c.engine.storage().pool())
        .await
        .unwrap();
    c.engine
        .storage()
        .insert_flashcard(book_c, Some(twin_c), "ardent", None)
        .await
        .unwrap();
    sa.merge_books(two, one).await.unwrap();
    converge(&[&c, &b, &a], &server).await;

    for d in [&a, &b, &c] {
        let s = d.engine.storage();
        let kept: Vec<i64> = sqlx::query_scalar("SELECT id FROM highlights")
            .fetch_all(s.pool())
            .await
            .unwrap();
        assert_eq!(kept.len(), 1);
        for r in &refs {
            assert_eq!(
                resolves(s, RefKind::Passage, *r).await,
                Some(kept[0]),
                "{r}"
            );
        }
        let cards: Vec<i64> = sqlx::query_scalar("SELECT highlight_id FROM flashcards")
            .fetch_all(s.pool())
            .await
            .unwrap();
        assert_eq!(cards, kept);
        sound(s).await;
    }
}

/// Three devices through a server write one note file, each naming its own: every reference names
/// the one note on all three, and all three show the same one.
#[tokio::test]
async fn note_references_follow_three_devices_writing_the_same_file() {
    let server = TestServer::default();
    let (a, b, c) = (device().await, device().await, device().await);
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    join(&c, &server, &code).await;
    converge(&[&a, &b, &c], &server).await;
    let mut refs = Vec::new();
    for d in [&a, &b, &c] {
        let s = d.engine.storage();
        let id = write_note(s, "Middlemarch/Dorothea.md").await;
        refs.push(s.ensure_ref(RefKind::Note, id).await.unwrap());
    }
    converge(&[&c, &b, &a], &server).await;
    let mut shown = Vec::new();
    for d in [&a, &b, &c] {
        let s = d.engine.storage();
        let kept: Vec<i64> = sqlx::query_scalar("SELECT id FROM notes")
            .fetch_all(s.pool())
            .await
            .unwrap();
        assert_eq!(kept.len(), 1);
        for r in &refs {
            assert_eq!(resolves(s, RefKind::Note, *r).await, Some(kept[0]), "{r}");
        }
        shown.push(s.ref_of(RefKind::Note, kept[0]).await.unwrap());
    }
    assert!(shown.windows(2).all(|w| w[0] == w[1]), "{shown:?}");
}

fn edition(title: &str, isbn: &str) -> Book {
    Book {
        isbn_13: Some(isbn.into()),
        ..book(title)
    }
}

async fn book_in(d: &Device, title: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM books WHERE title = ?")
        .bind(title)
        .fetch_one(d.engine.storage().pool())
        .await
        .unwrap()
}

async fn passage_of(d: &Device, title: &str) -> Option<i64> {
    sqlx::query_scalar(
        "SELECT h.id FROM highlights h JOIN books b ON b.id = h.book_id WHERE b.title = ?",
    )
    .bind(title)
    .fetch_optional(d.engine.storage().pool())
    .await
    .unwrap()
}

/// The title of the book a reference names on `d`, through its passage for a passage.
async fn named_title(d: &Device, kind: RefKind, r: Ref) -> Option<String> {
    let s = d.engine.storage();
    let id = resolves(s, kind, r).await?;
    let sql = match kind {
        RefKind::Passage => {
            "SELECT b.title FROM highlights h JOIN books b ON b.id = h.book_id WHERE h.id = ?"
        }
        _ => "SELECT title FROM books WHERE id = ?",
    };
    sqlx::query_scalar(sql)
        .bind(id)
        .fetch_optional(s.pool())
        .await
        .unwrap()
}

/// Dates the books `titles` names in that order, so a merge of two keeps the earlier's row.
async fn older_first(s: &Storage, titles: &[&str]) {
    for (at, title) in (1..).zip(titles) {
        sqlx::query("UPDATE books SET created_at = ? WHERE title = ?")
            .bind(at)
            .bind(title)
            .execute(s.pool())
            .await
            .unwrap();
    }
}

async fn sync_id(d: &Device, table: &str, id: i64) -> Option<Ref> {
    super::replica()
        .unwrap()
        .gid_of(
            &mut d.engine.storage().pool().acquire().await.unwrap(),
            table,
            id,
        )
        .await
        .unwrap()
        .map(|g| Ref(g.0))
}

/// Two devices mark one passage, so sync holds it under two sync ids, and a third names it by
/// the one it heard of first. The passage is then folded by a merge sync refuses, before that
/// reference reaches the device that folds it: the reference names the passage kept, whichever
/// of the two sync ids the group is known by.
#[tokio::test]
async fn a_reference_by_any_sync_id_of_a_passage_follows_a_merge_sync_refused() {
    for _ in 0..20 {
        let server = TestServer::default();
        let (a, b, c) = (device().await, device().await, device().await);
        let sa = a.engine.storage();
        let kept = sa
            .upsert_book(&edition("Middlemarch, a study", "9780199536757"), None)
            .await
            .unwrap();
        let folded = sa
            .upsert_book(&edition("Middlemarch", "9780141439549"), None)
            .await
            .unwrap();
        mark(sa, kept, PASSAGE).await;
        older_first(sa, &["Middlemarch, a study", "Middlemarch"]).await;
        let code = create(&a, &server).await;
        join(&b, &server, &code).await;
        join(&c, &server, &code).await;
        converge(&[&a, &b, &c], &server).await;
        let marked_a = mark(sa, folded, PASSAGE).await;
        sync(&a, &server).await;
        sync(&c, &server).await;
        let in_c = passage_of(&c, "Middlemarch").await.unwrap();
        let r = c
            .engine
            .storage()
            .ensure_ref(RefKind::Passage, in_c)
            .await
            .unwrap();
        assert_eq!(Some(r), sync_id(&a, "highlights", marked_a).await);
        mark(
            b.engine.storage(),
            book_in(&b, "Middlemarch").await,
            PASSAGE,
        )
        .await;
        sync(&b, &server).await;
        sync(&a, &server).await;
        let in_a = passage_of(&a, "Middlemarch").await.unwrap();
        if sync_id(&a, "highlights", in_a).await == Some(r) {
            // The group is known by the id C named it by; try again for the other.
            continue;
        }
        sa.merge_books(folded, kept).await.unwrap();
        converge(&[&a, &b, &c], &server).await;
        for d in [&a, &b, &c] {
            assert_eq!(
                named_title(d, RefKind::Passage, r).await.as_deref(),
                Some("Middlemarch, a study")
            );
        }
        return;
    }
    panic!("the group was known by the id C named it by every time");
}

/// A reference made before the library synced is random. A folds its book G into S while B,
/// not yet told, folds S into T, both merges refused by sync: the reference G handed S loses its
/// move to B's removal of S, and S's own goes with S. Both of G's references name T on both.
#[tokio::test]
async fn a_reference_made_before_sync_follows_two_folds_on_two_devices() {
    let server = TestServer::default();
    let (a, b) = (device().await, device().await);
    let sa = a.engine.storage();
    let g = sa
        .upsert_book(&edition("G", "9780141439549"), None)
        .await
        .unwrap();
    for (title, isbn) in [("S", "9780199536757"), ("T", "9780375760877")] {
        sa.upsert_book(&edition(title, isbn), None).await.unwrap();
    }
    older_first(sa, &["T", "S", "G"]).await;
    let made_before = sa.ensure_ref(RefKind::Item, g).await.unwrap();
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    converge(&[&a, &b], &server).await;
    let by_sync_id = sync_id(&a, "books", g).await.unwrap();
    assert_ne!(by_sync_id, made_before);

    sa.merge_books(book_in(&a, "G").await, book_in(&a, "S").await)
        .await
        .unwrap();
    b.engine
        .storage()
        .merge_books(book_in(&b, "S").await, book_in(&b, "T").await)
        .await
        .unwrap();
    converge(&[&a, &b], &server).await;
    for d in [&a, &b] {
        for r in [made_before, by_sync_id] {
            assert_eq!(
                named_title(d, RefKind::Item, r).await.as_deref(),
                Some("T"),
                "{r}"
            );
        }
        sound(d.engine.storage()).await;
    }
}

/// A and B fold the same book into different ones, and one into the other both ways, all
/// refused by sync, while C names them before hearing: every device resolves every reference
/// alike, and none fails.
#[tokio::test]
async fn references_resolve_alike_after_folds_that_disagree() {
    let server = TestServer::default();
    let (a, b, c) = (device().await, device().await, device().await);
    let sa = a.engine.storage();
    for (title, isbn) in [
        ("One", "9780141439549"),
        ("Two", "9780199536757"),
        ("Three", "9780375760877"),
    ] {
        let id = sa.upsert_book(&edition(title, isbn), None).await.unwrap();
        mark(sa, id, PASSAGE).await;
    }
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    join(&c, &server, &code).await;
    converge(&[&a, &b, &c], &server).await;
    let sb = b.engine.storage();
    sa.merge_books(book_in(&a, "Two").await, book_in(&a, "One").await)
        .await
        .unwrap();
    sb.merge_books(book_in(&b, "Two").await, book_in(&b, "Three").await)
        .await
        .unwrap();
    sb.merge_books(book_in(&b, "One").await, book_in(&b, "Three").await)
        .await
        .unwrap();
    sa.merge_books(book_in(&a, "Three").await, book_in(&a, "One").await)
        .await
        .unwrap();
    let sc = c.engine.storage();
    let mut refs = Vec::new();
    for title in ["One", "Two", "Three"] {
        refs.push((
            RefKind::Item,
            sc.ensure_ref(RefKind::Item, book_in(&c, title).await)
                .await
                .unwrap(),
        ));
        let p = passage_of(&c, title).await.unwrap();
        refs.push((
            RefKind::Passage,
            sc.ensure_ref(RefKind::Passage, p).await.unwrap(),
        ));
    }
    converge(&[&a, &b, &c], &server).await;
    let mut seen = Vec::new();
    for d in [&a, &b, &c] {
        let mut got = Vec::new();
        for (kind, r) in &refs {
            got.push(named_title(d, *kind, *r).await);
        }
        seen.push(got);
    }
    assert!(seen.windows(2).all(|w| w[0] == w[1]), "{seen:?}");
}

/// A valid ISBN-13 of its own for each `n`, so no two books are one to sync.
fn isbn(n: u64) -> String {
    let body = format!("978{:09}", n);
    let sum: u32 = body
        .bytes()
        .enumerate()
        .map(|(i, b)| u32::from(b - b'0') * if i % 2 == 0 { 1 } else { 3 })
        .sum();
    format!("{body}{}", (10 - sum % 10) % 10)
}

/// Every book the fold `edges` (gone, kept) lead to from `title`, `title` among them.
fn reach(title: &str, edges: &[(String, String)]) -> Vec<String> {
    let mut seen = vec![title.to_string()];
    let mut i = 0;
    while i < seen.len() {
        for (from, to) in edges {
            if *from == seen[i] && !seen.contains(to) {
                seen.push(to.clone());
            }
        }
        i += 1;
    }
    seen
}

async fn titles(d: &Device, sql: &str) -> Vec<String> {
    sqlx::query_scalar(sql)
        .fetch_all(d.engine.storage().pool())
        .await
        .unwrap()
}

/// A reference to a copy of `title`'s passage written on an earlier build's identity formula,
/// made after a sync if `synced`, before the library's rehash folds the two together.
async fn rehashed_twin(d: &Device, server: &TestServer, title: &str, synced: bool) -> Option<Ref> {
    let s = d.engine.storage();
    let twin = twin_on_the_earlier_identity(s, passage_of(d, title).await?).await;
    if synced {
        sync(d, server).await;
    }
    let r = s.ensure_ref(RefKind::Passage, twin).await.unwrap();
    let mut conn = s.pool().acquire().await.unwrap();
    crate::storage::highlights::rehash_old_identities(&mut conn, 500)
        .await
        .unwrap();
    Some(r)
}

/// A copy of passage `p` on the identity formula of an earlier build, as such a build wrote it:
/// the library's next rehash folds it into `p` or `p` into it.
async fn twin_on_the_earlier_identity(s: &Storage, p: i64) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO highlights (book_id, text, chapter, page, pos0, ko_datetime, source, origin,
                                 identity_hash, created_at)
         SELECT book_id, text, chapter, page, pos0, ko_datetime, source, origin,
                lower(hex(randomblob(32))), created_at
           FROM highlights WHERE id = ? RETURNING id",
    )
    .bind(p)
    .fetch_one(s.pool())
    .await
    .unwrap()
}

/// Book `n`, dated `n` so a merge keeps the older's row as well as its title.
async fn added(s: &Storage, n: u64) -> i64 {
    let id = s
        .upsert_book(&edition(&format!("B{n}"), &isbn(n)), None)
        .await
        .unwrap();
    sqlx::query("UPDATE books SET created_at = ? WHERE id = ?")
        .bind(i64::try_from(n).unwrap() + 1)
        .bind(id)
        .execute(s.pool())
        .await
        .unwrap();
    id
}

/// What each reference names on `d`, checked against the folds and removals made: a row of a
/// book it reaches, or none only where every such book left was removed for good at some point
/// (sync can bring a removed book back as a new one).
async fn named_after_folds(
    d: &Device,
    seed: u64,
    refs: &[(RefKind, String, Ref)],
    edges: &[(String, String)],
    removed: &[String],
) -> Vec<Option<String>> {
    let books = titles(d, "SELECT title FROM books").await;
    let marked = titles(
        d,
        "SELECT b.title FROM highlights h JOIN books b ON b.id = h.book_id",
    )
    .await;
    let mut named = Vec::new();
    for (kind, from, r) in refs {
        let left = if *kind == RefKind::Item {
            &books
        } else {
            &marked
        };
        let reached = reach(from, edges);
        let reachable: Vec<&String> = reached.iter().filter(|t| left.contains(t)).collect();
        let got = named_title(d, *kind, *r).await;
        let lost_for_good = reached.iter().any(|t| removed.contains(t));
        let why = format!(
            "seed {seed}: {kind} {r} made for {from} names {got:?}; left of what it reaches \
             {reachable:?}; folds {edges:?}; removed {removed:?}"
        );
        match &got {
            Some(t) => assert!(reachable.contains(&t), "{why}"),
            // A book removed for good is gone as an entity, even where one of its title is left.
            None => assert!(
                lost_for_good && reachable.iter().all(|t| removed.contains(t)),
                "{why}"
            ),
        }
        named.push(got);
    }
    sound(d.engine.storage()).await;
    named
}

/// Three devices, each at random:
/// - merging two books sync refuses to make one (the older kept, so its title stays);
/// - removing a book for good, or else leaving the library and joining it again;
/// - adding a book and naming it before sync has collected it, or naming a book and its passage;
/// - marking a second passage on one of the first books, which other devices mark too, so sync
///   holds it under several ids;
/// - writing a passage again on an earlier build's identity formula and rehashing;
/// - syncing, or syncing with the connection lost partway and again.
///
/// Once they converge, every reference names a row alike on every device: a row of one of the
/// books its own was folded into on some device, or none only where one was removed for good
/// and so was every such book left, at some point.
#[tokio::test]
async fn references_follow_random_concurrent_folds_on_three_devices() {
    for seed in 1..=10_u64 {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut next = move |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };
        let server = TestServer::default();
        let devices = [device().await, device().await, device().await];
        let mut made = 0;
        let sa = devices[0].engine.storage();
        for _ in 0..4 {
            let id = added(sa, made).await;
            mark(sa, id, PASSAGE).await;
            made += 1;
        }
        let code = create(&devices[0], &server).await;
        for d in &devices[1..] {
            join(d, &server, &code).await;
        }
        converge(&devices.iter().collect::<Vec<_>>(), &server).await;

        let mut edges = Vec::new();
        let mut removed = Vec::new();
        let mut refs = Vec::new();
        // A device that rejoins adopts its rows afresh, which brings back a book removed for good
        // elsewhere without the references that went with it: the two are not mixed.
        let rejoins = seed % 2 == 0;
        for _ in 0..30 {
            let d = &devices[next(3)];
            let s = d.engine.storage();
            let books: Vec<(i64, String)> =
                sqlx::query_as("SELECT id, title FROM books ORDER BY created_at, id")
                    .fetch_all(s.pool())
                    .await
                    .unwrap();
            match next(16) {
                0..=2 => {
                    sync(d, &server).await;
                }
                9 => {
                    server.drop_at("read", 1);
                    _ = sync_with(d, &server, Receiver::default()).await;
                    sync(d, &server).await;
                }
                10 if !books.is_empty() => {
                    let (_, title) = &books[next(books.len())];
                    if let Some(r) = rehashed_twin(d, &server, title, next(2) == 0).await {
                        refs.push((RefKind::Passage, title.clone(), r));
                    }
                }
                11 if !books.is_empty() => {
                    let (id, title) = &books[next(books.len().min(3))];
                    let again = passage("A second passage, marked on several devices");
                    // None where this device marked it on this book already.
                    if let Some(p) = s.insert_highlight(*id, &again).await.unwrap() {
                        refs.push((
                            RefKind::Passage,
                            title.clone(),
                            s.ensure_ref(RefKind::Passage, p).await.unwrap(),
                        ));
                    }
                }
                12 if rejoins && !std::ptr::eq(d, &devices[0]) => {
                    d.engine.leave_sync_library().await.unwrap();
                    join(d, &server, &code).await;
                }
                13 if !rejoins && books.len() > 1 => {
                    let (id, title) = &books[next(books.len())];
                    s.delete_book(*id).await.unwrap();
                    removed.push(title.clone());
                }
                3..=5 if books.len() > 1 => {
                    let (i, j) = (next(books.len()), next(books.len()));
                    let (kept, gone) = (&books[i.min(j)], &books[i.max(j)]);
                    if i != j {
                        s.merge_books(gone.0, kept.0).await.unwrap();
                        edges.push((gone.1.clone(), kept.1.clone()));
                    }
                }
                6..=7 if !books.is_empty() => {
                    let (id, title) = &books[next(books.len())];
                    refs.push((
                        RefKind::Item,
                        title.clone(),
                        s.ensure_ref(RefKind::Item, *id).await.unwrap(),
                    ));
                    if let Some(p) = passage_of(d, title).await {
                        refs.push((
                            RefKind::Passage,
                            title.clone(),
                            s.ensure_ref(RefKind::Passage, p).await.unwrap(),
                        ));
                    }
                }
                _ => {
                    let title = format!("B{made}");
                    let id = added(s, made).await;
                    made += 1;
                    let p = mark(s, id, PASSAGE).await;
                    refs.push((
                        RefKind::Item,
                        title.clone(),
                        s.ensure_ref(RefKind::Item, id).await.unwrap(),
                    ));
                    refs.push((
                        RefKind::Passage,
                        title,
                        s.ensure_ref(RefKind::Passage, p).await.unwrap(),
                    ));
                }
            }
        }
        converge(&devices.iter().collect::<Vec<_>>(), &server).await;

        let mut seen = Vec::new();
        for d in &devices {
            seen.push(named_after_folds(d, seed, &refs, &edges, &removed).await);
        }
        assert!(
            seen.windows(2).all(|w| w[0] == w[1]),
            "seed {seed}: {seen:?}"
        );
    }
}

/// Three books, each with its passage, named on C once synced. A folds Two into One while B folds
/// it into Three, both refused by sync: every device names a book and a passage that are left,
/// and the same ones.
#[tokio::test]
async fn references_made_before_two_devices_fold_one_book_two_ways_resolve_alike() {
    let server = TestServer::default();
    let (a, b, c) = (device().await, device().await, device().await);
    let sa = a.engine.storage();
    for (title, isbn) in [
        ("One", "9780141439549"),
        ("Two", "9780199536757"),
        ("Three", "9780375760877"),
    ] {
        let id = sa.upsert_book(&edition(title, isbn), None).await.unwrap();
        mark(sa, id, PASSAGE).await;
    }
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    join(&c, &server, &code).await;
    converge(&[&a, &b, &c], &server).await;
    let sc = c.engine.storage();
    let passage = sc
        .ensure_ref(RefKind::Passage, passage_of(&c, "Two").await.unwrap())
        .await
        .unwrap();
    let item = sc
        .ensure_ref(RefKind::Item, book_in(&c, "Two").await)
        .await
        .unwrap();
    converge(&[&a, &b, &c], &server).await;
    sa.merge_books(book_in(&a, "Two").await, book_in(&a, "One").await)
        .await
        .unwrap();
    b.engine
        .storage()
        .merge_books(book_in(&b, "Two").await, book_in(&b, "Three").await)
        .await
        .unwrap();
    converge(&[&a, &b, &c], &server).await;
    let mut seen = Vec::new();
    for d in [&a, &b, &c] {
        let named = (
            named_title(d, RefKind::Passage, passage).await,
            named_title(d, RefKind::Item, item).await,
        );
        assert!(named.0.is_some() && named.1.is_some(), "{named:?}");
        seen.push(named);
        sound(d.engine.storage()).await;
    }
    assert!(seen.windows(2).all(|w| w[0] == w[1]), "{seen:?}");
}

/// A folds X into Y while B folds Y into X, both refused by sync, and C names both books and
/// their passages before hearing: every device names the same book left, and fails nothing.
#[tokio::test]
async fn references_follow_two_devices_folding_two_books_into_each_other() {
    let server = TestServer::default();
    let (a, b, c) = (device().await, device().await, device().await);
    let sa = a.engine.storage();
    for (title, isbn) in [("X", "9780141439549"), ("Y", "9780199536757")] {
        let id = sa.upsert_book(&edition(title, isbn), None).await.unwrap();
        mark(sa, id, PASSAGE).await;
    }
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    join(&c, &server, &code).await;
    converge(&[&a, &b, &c], &server).await;
    sa.merge_books(book_in(&a, "X").await, book_in(&a, "Y").await)
        .await
        .unwrap();
    b.engine
        .storage()
        .merge_books(book_in(&b, "Y").await, book_in(&b, "X").await)
        .await
        .unwrap();
    let sc = c.engine.storage();
    let mut refs = Vec::new();
    for title in ["X", "Y"] {
        let p = passage_of(&c, title).await.unwrap();
        refs.push((
            RefKind::Item,
            sc.ensure_ref(RefKind::Item, book_in(&c, title).await)
                .await
                .unwrap(),
        ));
        refs.push((
            RefKind::Passage,
            sc.ensure_ref(RefKind::Passage, p).await.unwrap(),
        ));
    }
    converge(&[&a, &b, &c], &server).await;
    let mut seen = Vec::new();
    for d in [&a, &b, &c] {
        let left = titles(d, "SELECT title FROM books").await;
        let mut named = Vec::new();
        for (kind, r) in &refs {
            let got = named_title(d, *kind, *r).await;
            assert!(
                got.as_ref().is_some_and(|t| left.contains(t)),
                "{got:?} of {left:?}"
            );
            let uri = format!("bookmole://{kind}/{r}");
            assert!(
                d.engine.resolve_ref(&uri).await.unwrap().id.is_some(),
                "{uri}"
            );
            named.push(got);
        }
        seen.push(named);
        sound(d.engine.storage()).await;
    }
    assert!(seen.windows(2).all(|w| w[0] == w[1]), "{seen:?}");
}

/// References made, and a merge done, before the library ever synced: once it does, every
/// device names the book and the passage kept.
#[tokio::test]
async fn references_follow_a_fold_made_before_the_library_first_synced() {
    let server = TestServer::default();
    let (a, b) = (device().await, device().await);
    let sa = a.engine.storage();
    let kept = sa.upsert_book(&book("Middlemarch"), None).await.unwrap();
    let gone = sa
        .upsert_book(&book("Middlemarch, a study"), None)
        .await
        .unwrap();
    let h_kept = mark(sa, kept, PASSAGE).await;
    let h_gone = mark(sa, gone, PASSAGE).await;
    let refs = [
        (
            RefKind::Passage,
            sa.ensure_ref(RefKind::Passage, h_kept).await.unwrap(),
        ),
        (
            RefKind::Passage,
            sa.ensure_ref(RefKind::Passage, h_gone).await.unwrap(),
        ),
        (
            RefKind::Item,
            sa.ensure_ref(RefKind::Item, gone).await.unwrap(),
        ),
    ];
    sa.merge_books(gone, kept).await.unwrap();
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    converge(&[&a, &b], &server).await;
    for d in [&a, &b] {
        for (kind, r) in refs {
            assert_eq!(
                named_title(d, kind, r).await.as_deref(),
                Some("Middlemarch"),
                "{kind} {r}"
            );
        }
    }
}

/// A book written on the local id a merge has just freed, as SQLite may give it again, before sync collects it, is not named by
/// the sync id of the book that had that id: a reference to either names its own on both devices.
#[tokio::test]
async fn a_book_on_the_local_id_of_one_merged_away_gets_a_reference_of_its_own() {
    let server = TestServer::default();
    let (a, b) = (device().await, device().await);
    let sa = a.engine.storage();
    let kept = sa
        .upsert_book(&edition("Middlemarch", "9780141439549"), None)
        .await
        .unwrap();
    let gone = sa
        .upsert_book(&edition("Middlemarch, a study", "9780199536757"), None)
        .await
        .unwrap();
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    converge(&[&a, &b], &server).await;
    let sb = b.engine.storage();
    let mut before = Vec::new();
    for title in ["Middlemarch", "Middlemarch, a study"] {
        before.push(
            sb.ensure_ref(RefKind::Item, book_in(&b, title).await)
                .await
                .unwrap(),
        );
    }

    let remains = sa.merge_books(gone, kept).await.unwrap().remains;
    let freed = if remains == kept { gone } else { kept };
    let new: i64 = sqlx::query_scalar(
        "INSERT INTO books (id, title, created_at, last_modified) VALUES (?, 'Daniel Deronda', 3, 3) RETURNING id",
    )
    .bind(freed)
    .fetch_one(sa.pool())
    .await
    .unwrap();
    let to_new = sa.ensure_ref(RefKind::Item, new).await.unwrap();
    assert!(!before.contains(&to_new), "{to_new} is a removed book's");
    converge(&[&a, &b], &server).await;
    for d in [&a, &b] {
        for r in &before {
            assert_eq!(
                named_title(d, RefKind::Item, *r).await.as_deref(),
                Some("Middlemarch")
            );
        }
        assert_eq!(
            named_title(d, RefKind::Item, to_new).await.as_deref(),
            Some("Daniel Deronda")
        );
    }
}

/// A folds G into S, so S holds G's reference from before sync, then H into S. B, not yet told,
/// folds G into W and S into T, and its record of where G's reference went is the later one. A
/// reference to H follows H's fold to S's own sync id, and so to T, never through G's reference
/// to W, which H was never folded into.
#[tokio::test]
async fn a_fold_points_at_the_kept_rows_own_sync_id_not_a_reference_it_inherited() {
    let server = TestServer::default();
    let (a, b) = (device().await, device().await);
    let sa = a.engine.storage();
    let mut ids = Vec::new();
    for (n, title) in ["T", "W", "S", "G", "H"].into_iter().enumerate() {
        ids.push(
            sa.upsert_book(&edition(title, &isbn(n as u64)), None)
                .await
                .unwrap(),
        );
    }
    older_first(sa, &["T", "W", "S", "G", "H"]).await;
    // The smallest reference there is, so S holds nothing that sorts before it.
    sqlx::query("INSERT INTO item_refs (ref, book_id, created_at) VALUES (?, ?, 0)")
        .bind(Ref([0; 16]).to_string())
        .bind(ids[3])
        .execute(sa.pool())
        .await
        .unwrap();
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    converge(&[&a, &b], &server).await;
    let to_h = sync_id(&a, "books", ids[4]).await.unwrap();

    sa.merge_books(book_in(&a, "G").await, book_in(&a, "S").await)
        .await
        .unwrap();
    sa.merge_books(book_in(&a, "H").await, book_in(&a, "S").await)
        .await
        .unwrap();
    let sb = b.engine.storage();
    sb.merge_books(book_in(&b, "G").await, book_in(&b, "W").await)
        .await
        .unwrap();
    sb.merge_books(book_in(&b, "S").await, book_in(&b, "T").await)
        .await
        .unwrap();
    converge(&[&a, &b], &server).await;
    for d in [&a, &b] {
        assert_eq!(
            named_title(d, RefKind::Item, to_h).await.as_deref(),
            Some("T")
        );
        let g = named_title(d, RefKind::Item, Ref([0; 16])).await;
        assert!(matches!(g.as_deref(), Some("W" | "T")), "{g:?}");
        sound(d.engine.storage()).await;
    }
}

/// A folds X into S while B folds it into W, both refused by sync, after C named X. Both folds
/// are kept, so once W is removed for good the reference still names S, on every device.
#[tokio::test]
async fn a_reference_folded_two_ways_names_the_other_book_when_one_is_removed() {
    let server = TestServer::default();
    let (a, b, c) = (device().await, device().await, device().await);
    let sa = a.engine.storage();
    for (n, title) in ["S", "W", "X"].into_iter().enumerate() {
        sa.upsert_book(&edition(title, &isbn(n as u64)), None)
            .await
            .unwrap();
    }
    older_first(sa, &["S", "W", "X"]).await;
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    join(&c, &server, &code).await;
    converge(&[&a, &b, &c], &server).await;
    let to_x = c
        .engine
        .storage()
        .ensure_ref(RefKind::Item, book_in(&c, "X").await)
        .await
        .unwrap();
    converge(&[&a, &b, &c], &server).await;

    sa.merge_books(book_in(&a, "X").await, book_in(&a, "S").await)
        .await
        .unwrap();
    let sb = b.engine.storage();
    sb.merge_books(book_in(&b, "X").await, book_in(&b, "W").await)
        .await
        .unwrap();
    converge(&[&a, &b, &c], &server).await;
    for d in [&a, &b, &c] {
        let named = named_title(d, RefKind::Item, to_x).await;
        assert!(matches!(named.as_deref(), Some("S" | "W")), "{named:?}");
    }
    sb.delete_book(book_in(&b, "W").await).await.unwrap();
    converge(&[&a, &b, &c], &server).await;
    for d in [&a, &b, &c] {
        assert_eq!(
            named_title(d, RefKind::Item, to_x).await.as_deref(),
            Some("S")
        );
        sound(d.engine.storage()).await;
    }
}

/// A library of `books` books with three passages each, in which the second book's passages are
/// the first's, so a merge of the two also folds three passages.
async fn large_library(books: i64, synced: bool) -> Storage {
    let s = Storage::connect("sqlite::memory:").await.unwrap();
    sqlx::query(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
         INSERT INTO books (id, title, isbn_13, created_at, last_modified)
         SELECT i, 'Book ' || i, printf('978%010d', i), i, i FROM n",
    )
    .bind(books)
    .execute(s.pool())
    .await
    .unwrap();
    sqlx::query(
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < ?1 * 3 - 1)
         INSERT INTO highlights (book_id, text, source, identity_hash, created_at)
         SELECT i / 3 + 1, 'Passage ' || (i % 3),  'koreader',
                printf('%064x', CASE WHEN i < 6 THEN i % 3 ELSE i END), i FROM n",
    )
    .bind(books)
    .execute(s.pool())
    .await
    .unwrap();
    if synced {
        collected(&s).await;
    }
    s
}

/// Installs sync on `s` and collects every row, so each has a sync id.
async fn collected(s: &Storage) {
    let replica = super::replica().unwrap();
    let mut conn = s.pool().acquire().await.unwrap();
    replica.install(&mut conn).await.unwrap();
    replica.collect(&mut conn).await.unwrap();
}

/// What a merge costs in a library of 3,000 books and 9,000 passages that syncs, against the same
/// merge where it does not. A fold looks up the removed rows' sync ids one entity at a time, not
/// by reading the whole replica, so the two stay within a small factor. Run by hand: it prints
/// the times.
#[tokio::test]
#[ignore = "a measurement; run with --ignored"]
async fn a_merge_in_a_large_synced_library_costs_about_what_it_does_unsynced() {
    let mut times = Vec::new();
    for synced in [false, true] {
        let s = large_library(3_000, synced).await;
        let started = std::time::Instant::now();
        let report = s.merge_books(2, 1).await.unwrap();
        times.push(started.elapsed());
        assert_eq!(report.highlights_dropped, 3);
    }
    eprintln!("merge: {:?} unsynced, {:?} synced", times[0], times[1]);
    assert!(times[1] < times[0] * 20, "{times:?}");
}

/// Two synced books holding the same `twins` passages, and the time merging them takes.
async fn merge_of_twin_books(twins: i64) -> std::time::Duration {
    let s = Storage::connect("sqlite::memory:").await.unwrap();
    sqlx::query(
        "INSERT INTO books (id, title, isbn_13, created_at, last_modified)
         VALUES (1, 'Middlemarch', '9780141439549', 1, 1), (2, 'Middlemarch', '9780199536757', 2, 2)",
    )
    .execute(s.pool())
    .await
    .unwrap();
    sqlx::query(
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < ?1 * 2 - 1)
         INSERT INTO highlights (book_id, text, source, identity_hash, created_at)
         SELECT i % 2 + 1, 'Passage ' || (i / 2), 'koreader', printf('%064x', i / 2), i FROM n",
    )
    .bind(twins)
    .execute(s.pool())
    .await
    .unwrap();
    collected(&s).await;
    let started = std::time::Instant::now();
    let report = s.merge_books(2, 1).await.unwrap();
    let took = started.elapsed();
    assert_eq!(report.highlights_dropped, usize::try_from(twins).unwrap());
    took
}

/// A merge of two synced books sharing many passages grows in step with them: each passage's
/// group is found without reading every passage of the book.
#[tokio::test]
#[ignore = "a measurement; run by hand"]
async fn a_merge_of_books_sharing_many_passages_grows_in_step_with_them() {
    let (small, large) = (
        merge_of_twin_books(500).await,
        merge_of_twin_books(2_000).await,
    );
    eprintln!("merge: {small:?} at 500 shared passages, {large:?} at 2,000");
    assert!(large < small * 8, "{small:?} {large:?}");
}

/// Three devices mark one passage before they sync, so sync holds it under three ids, each
/// device's reference being its own. A merge sync refuses then folds it into the same passage of
/// the book kept: all three references name that passage, on every device.
#[tokio::test]
async fn references_by_each_of_three_sync_ids_of_a_passage_follow_its_fold() {
    let server = TestServer::default();
    let devices = [device().await, device().await, device().await];
    let sa = devices[0].engine.storage();
    let kept = sa
        .upsert_book(&edition("Middlemarch, a study", &isbn(1)), None)
        .await
        .unwrap();
    sa.upsert_book(&edition("Middlemarch", &isbn(2)), None)
        .await
        .unwrap();
    mark(sa, kept, PASSAGE).await;
    older_first(sa, &["Middlemarch, a study", "Middlemarch"]).await;
    let code = create(&devices[0], &server).await;
    for d in &devices[1..] {
        join(d, &server, &code).await;
    }
    let all: Vec<&Device> = devices.iter().collect();
    converge(&all, &server).await;
    let mut refs = Vec::new();
    for d in &devices {
        let s = d.engine.storage();
        let marked = mark(s, book_in(d, "Middlemarch").await, PASSAGE).await;
        sync(d, &server).await;
        refs.push(s.ensure_ref(RefKind::Passage, marked).await.unwrap());
    }
    converge(&all, &server).await;
    let held = passage_of(&devices[0], "Middlemarch").await.unwrap();
    let mut conn = sa.pool().acquire().await.unwrap();
    let ids = crate::sync::ids::gids_of(&mut conn, "highlights", held)
        .await
        .unwrap();
    drop(conn);
    assert_eq!(ids.len(), 3, "{ids:?}");
    for r in &refs {
        assert!(ids.iter().any(|g| Ref(g.0) == *r), "{r}");
    }

    sa.merge_books(book_in(&devices[0], "Middlemarch").await, kept)
        .await
        .unwrap();
    converge(&all, &server).await;
    for d in &devices {
        for r in &refs {
            assert_eq!(
                named_title(d, RefKind::Passage, *r).await.as_deref(),
                Some("Middlemarch, a study"),
                "{r}"
            );
        }
    }
}
