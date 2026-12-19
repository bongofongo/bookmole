//! A reference names the same thing on every device, through every way two rows become one: a
//! merge of books here or on another device, declared to sync or refused, a highlight folded into
//! its twin by that merge or by the identity rehash, two or three devices marking the same
//! passage, adding the same ISBN or writing the same note file. Lists are never folded.

use super::engine_tests::{converge, create, device, join};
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
