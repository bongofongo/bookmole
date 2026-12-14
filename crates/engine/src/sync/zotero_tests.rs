//! One Zotero library, kept in step by zotero.org, read on two devices of one library.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::engine_tests::{Device, converge, create, device, join, sync};
use super::test_server::TestServer;
use crate::zotero::{ZoteroMatch, ZoteroOptions, ZoteroOutcome, ZoteroReport};

/// A Zotero beside one device: the library zotero.org keeps for `user` (0 before it is signed
/// in), as its local API serves it.
#[derive(Clone)]
struct Zotero(Arc<Mutex<(u64, BTreeMap<String, Value>)>>);

impl Respond for Zotero {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let query: BTreeMap<String, String> = request.url.query_pairs().into_owned().collect();
        let (user, items) = &*self.0.lock().unwrap();
        let mut answer = ResponseTemplate::new(200).insert_header("Last-Modified-Version", "1");
        if *user != 0 {
            answer = answer.insert_header(
                "Link",
                format!("<https://www.zotero.org/users/{user}/items>; rel=\"alternate\""),
            );
        }
        let shown = |v: &Value| {
            let mut v = v.clone();
            v["library"] = json!({"type": "user", "id": user});
            v
        };
        let rest = request
            .url
            .path()
            .trim_start_matches("/api/users/0/items")
            .trim_start_matches('/');
        // As Zotero 9 and later: a request naming keys has the children of those named too.
        let named: Option<Vec<&str>> = query.get("itemKey").map(|k| k.split(',').collect());
        let keys: Vec<&String> = match rest {
            "" => items
                .iter()
                .filter(|(k, v)| {
                    named.as_ref().is_none_or(|named| {
                        named.contains(&k.as_str())
                            || v["data"]["parentItem"]
                                .as_str()
                                .is_some_and(|p| named.contains(&p))
                    })
                })
                .map(|(k, _)| k)
                .collect(),
            "trash" => Vec::new(),
            key => {
                return match items.get(key) {
                    Some(item) => answer.set_body_json(shown(item)),
                    None => ResponseTemplate::new(404),
                };
            }
        };
        answer = answer.insert_header("Total-Results", keys.len().to_string());
        if query.get("format").map(String::as_str) == Some("versions") {
            let listed: serde_json::Map<String, Value> = keys
                .into_iter()
                .map(|k| (k.clone(), items[k]["version"].clone()))
                .collect();
            return answer.set_body_json(listed);
        }
        let number =
            |name: &str, or: usize| query.get(name).and_then(|n| n.parse().ok()).unwrap_or(or);
        let page: Vec<Value> = keys
            .into_iter()
            .skip(number("start", 0))
            .take(number("limit", usize::MAX))
            .map(|k| shown(&items[k]))
            .collect();
        answer.set_body_json(page)
    }
}

impl Zotero {
    async fn start(user: u64) -> (MockServer, Zotero) {
        Zotero::of(
            user,
            [
                article(),
                pdf("PDFATTA3", "ARTICLE2"),
                annotation("ANNOTAT1", "Miss Brooke"),
            ],
        )
        .await
    }

    async fn of(user: u64, items: impl IntoIterator<Item = Value>) -> (MockServer, Zotero) {
        let server = MockServer::start().await;
        let zotero = Zotero(Arc::new(Mutex::new((user, BTreeMap::new()))));
        Mock::given(method("GET"))
            .and(path_regex(r"^/api/users/0/items(/[^/]+)?$"))
            .respond_with(zotero.clone())
            .mount(&server)
            .await;
        for i in items {
            zotero.put(i);
        }
        (server, zotero)
    }

    fn put(&self, item: Value) {
        let mut lib = self.0.lock().unwrap();
        let key = item["key"].as_str().unwrap().to_string();
        lib.1.insert(key, item);
    }

    fn sign_in(&self, user: u64) {
        self.0.lock().unwrap().0 = user;
    }
}

fn item(key: &str, data: Value) -> Value {
    let mut data = data;
    data["key"] = json!(key);
    json!({"key": key, "version": 1, "data": data})
}

fn article() -> Value {
    item(
        "ARTICLE2",
        json!({"itemType": "journalArticle", "title": "Provincial Life in Middlemarch",
               "creators": [{"creatorType": "author", "firstName": "Dorothea",
                             "lastName": "Brooke"}]}),
    )
}

fn annotation(key: &str, text: &str) -> Value {
    on(key, "PDFATTA3", text)
}

fn on(key: &str, pdf: &str, text: &str) -> Value {
    item(
        key,
        json!({"itemType": "annotation", "parentItem": pdf,
               "annotationType": "highlight", "annotationText": text,
               "annotationPosition": "{\"pageIndex\":1,\"rects\":[[72,700,300,712]]}"}),
    )
}

fn pdf(key: &str, work: &str) -> Value {
    item(
        key,
        json!({"itemType": "attachment", "parentItem": work, "contentType": "application/pdf"}),
    )
}

/// The article of `key`, naming a DOI.
fn article_with_doi(key: &str) -> Value {
    let mut a = article();
    a["key"] = json!(key);
    a["data"]["key"] = json!(key);
    a["data"]["DOI"] = json!("10.5555/own.1");
    a
}

/// `item` as Zotero has it after an edit: at a later version, and in Zotero's trash if `trashed`.
fn edited(mut item: Value, trashed: bool) -> Value {
    item["version"] = json!(2);
    if trashed {
        item["data"]["deleted"] = json!(1);
    }
    item
}

async fn read(d: &Device, zotero: &MockServer) -> ZoteroReport {
    d.engine
        .read_zotero(&ZoteroOptions {
            base: Some(format!("{}/api", zotero.uri())),
            new: false,
        })
        .await
        .unwrap()
}

/// Two devices in one library, `a` having made it.
async fn pair(server: &TestServer) -> (Device, Device) {
    let (a, b) = (device().await, device().await);
    let code = create(&a, server).await;
    join(&b, server, &code).await;
    converge(&[&a, &b], server).await;
    (a, b)
}

async fn live_books(d: &Device) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM books WHERE removed_at IS NULL")
        .fetch_one(d.engine.storage().pool())
        .await
        .unwrap()
}

/// The one book each device holds, and the passages of its highlights.
async fn one_book(d: &Device) -> (i64, Vec<String>) {
    let books: Vec<i64> = sqlx::query_scalar("SELECT id FROM books WHERE removed_at IS NULL")
        .fetch_all(d.engine.storage().pool())
        .await
        .unwrap();
    assert_eq!(books.len(), 1, "{books:?}");
    let mut marks: Vec<String> = d
        .engine
        .list_highlights(books[0])
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.text)
        .collect();
    marks.sort();
    (books[0], marks)
}

#[derive(Debug, Clone, Copy)]
enum Order {
    /// Both read, then make the library together.
    ReadThenJoin,
    /// Both in the library, both read before either syncs.
    JoinThenRead,
    /// `a` reads and syncs, and `b` reads what has arrived.
    ReadSyncRead,
}

/// Two devices reading one Zotero library signed in to zotero.org make one book of each work,
/// whether they read before or after making one library and whether or not the other's book
/// has arrived: two books made apart join at the next sync, and a book that has arrived is the
/// one read onto. Later reads land on it, and no highlight is there twice.
#[tokio::test]
async fn a_work_read_on_two_devices_is_one_book_whichever_reads_first() {
    for order in [
        Order::ReadThenJoin,
        Order::JoinThenRead,
        Order::ReadSyncRead,
    ] {
        let server = TestServer::default();
        let (zotero, library_of) = Zotero::start(475_425).await;
        let (a, b) = match order {
            Order::ReadThenJoin => {
                let (a, b) = (device().await, device().await);
                read(&a, &zotero).await;
                read(&b, &zotero).await;
                let code = create(&a, &server).await;
                join(&b, &server, &code).await;
                (a, b)
            }
            Order::JoinThenRead => {
                let (a, b) = pair(&server).await;
                read(&a, &zotero).await;
                read(&b, &zotero).await;
                (a, b)
            }
            Order::ReadSyncRead => {
                let (a, b) = pair(&server).await;
                read(&a, &zotero).await;
                sync(&a, &server).await;
                sync(&b, &server).await;
                let on_b = read(&b, &zotero).await;
                assert!(
                    matches!(
                        on_b.works[0].outcome,
                        ZoteroOutcome::Matched {
                            by: crate::zotero::ZoteroMatch::Identifier,
                            ..
                        }
                    ),
                    "{on_b:?}"
                );
                (a, b)
            }
        };
        converge(&[&a, &b], &server).await;
        for d in [&a, &b] {
            assert_eq!(one_book(d).await.1, ["Miss Brooke"], "{order:?}");
        }

        library_of.put(annotation("ANNOTAT2", "had that kind of beauty"));
        read(&b, &zotero).await;
        read(&a, &zotero).await;
        converge(&[&a, &b], &server).await;
        for d in [&a, &b] {
            assert_eq!(
                one_book(d).await.1,
                ["Miss Brooke", "had that kind of beauty"],
                "{order:?}"
            );
        }
    }
}

/// A device whose Zotero was read before it was signed in to zotero.org holds its works by a
/// name no other device shares, so two books stand; signed in, its next read names its own book
/// as the other device does, and the two join, with each highlight once.
#[tokio::test]
async fn a_zotero_signed_in_later_joins_its_book_with_the_other_device_s() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (a, b) = (&a, &b);
    let (signed_in, _) = Zotero::start(475_425).await;
    let (not_yet, b_zotero) = Zotero::start(0).await;
    read(a, &signed_in).await;
    let first = read(b, &not_yet).await;
    assert!(
        matches!(first.works[0].outcome, ZoteroOutcome::Created { .. }),
        "{first:?}"
    );
    converge(&[a, b], &server).await;
    assert_eq!(
        live_books(b).await,
        2,
        "a name of this device alone joins nothing"
    );

    b_zotero.sign_in(475_425);
    let later = read(b, &not_yet).await;
    let [
        crate::zotero::ZoteroWork {
            outcome:
                ZoteroOutcome::Matched {
                    book_id: joined,
                    by: crate::zotero::ZoteroMatch::Identifier,
                },
            ..
        },
    ] = later.works.as_slice()
    else {
        panic!("{later:?}");
    };
    assert_eq!(live_books(b).await, 1, "joined as it was read");
    converge(&[a, b], &server).await;
    assert_eq!(one_book(b).await.0, *joined);
    let (on_a, on_b) = (one_book(a).await, one_book(b).await);
    assert_eq!(on_a.1, ["Miss Brooke"]);
    assert_eq!(on_b.1, ["Miss Brooke"]);
    let mut names = sqlx::query_scalar::<_, String>(
        "SELECT value FROM item_identifiers WHERE scheme = 'zotero' ORDER BY value",
    )
    .fetch_all(b.engine.storage().pool())
    .await
    .unwrap();
    names.dedup();
    assert_eq!(
        names,
        ["library/items/ARTICLE2", "users/475425/items/ARTICLE2"]
    );
}

/// The scoped Zotero names on each live book, by the zotero.org library they name.
async fn libraries_on_books(d: &Device) -> BTreeMap<i64, Vec<String>> {
    let names: Vec<(i64, String)> = sqlx::query_as(
        "SELECT book_id, value FROM item_identifiers
          WHERE scheme = 'zotero' AND value NOT LIKE 'library/%'
            AND book_id IN (SELECT id FROM books WHERE removed_at IS NULL)
          ORDER BY book_id, value",
    )
    .fetch_all(d.engine.storage().pool())
    .await
    .unwrap();
    let mut on: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    for (book, name) in names {
        let library = name.split("/items/").next().unwrap().to_string();
        let libraries = on.entry(book).or_default();
        if !libraries.contains(&library) {
            libraries.push(library);
        }
    }
    on
}

/// Two devices whose Zoteros are signed in to two zotero.org libraries holding an item of the
/// same key and title: each is a book of its own, and no book holds items of both libraries.
#[tokio::test]
async fn items_of_two_zotero_org_libraries_are_never_one_book() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (of_42, _) = Zotero::start(42).await;
    let (of_77, _) = Zotero::start(77).await;
    read(&a, &of_42).await;
    sync(&a, &server).await;
    sync(&b, &server).await;
    let on_b = read(&b, &of_77).await;
    assert!(
        matches!(on_b.works[0].outcome, ZoteroOutcome::Created { .. }),
        "{on_b:?}"
    );
    converge(&[&a, &b], &server).await;
    for d in [&a, &b] {
        let on = libraries_on_books(d).await;
        assert_eq!(on.len(), 2, "{on:?}");
        assert!(on.values().all(|l| l.len() == 1), "{on:?}");
        assert_eq!(live_books(d).await, 2);
    }
}

/// Two Zoteros never signed in name their items only for themselves: an item of one is never
/// found by the key of an item of the other.
#[tokio::test]
async fn zoteros_never_signed_in_find_nothing_by_each_other_s_keys() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, _) = Zotero::start(0).await;
    let (on_b, b_zotero) = Zotero::start(0).await;
    b_zotero.put(item(
        "ARTICLE2",
        json!({"itemType": "journalArticle", "title": "Sketches of Rome for a Gentleman's Journal",
               "creators": [{"creatorType": "author", "firstName": "Will",
                             "lastName": "Ladislaw"}]}),
    ));
    b_zotero.put(annotation("ANNOTAT1", "the Lowick sketches"));
    read(&a, &on_a).await;
    sync(&a, &server).await;
    sync(&b, &server).await;
    let first = read(&b, &on_b).await;
    assert!(
        matches!(first.works[0].outcome, ZoteroOutcome::Created { .. }),
        "{first:?}"
    );
    converge(&[&a, &b], &server).await;
    for d in [&a, &b] {
        assert_eq!(live_books(d).await, 2);
        let marks: Vec<(i64, String)> =
            sqlx::query_as("SELECT book_id, text FROM highlights ORDER BY text")
                .fetch_all(d.engine.storage().pool())
                .await
                .unwrap();
        assert_eq!(marks.len(), 2, "{marks:?}");
        assert_ne!(
            marks[0].0, marks[1].0,
            "one passage on each book: {marks:?}"
        );
    }
}

/// Every highlight's passage on a device, sorted.
async fn passages(d: &Device) -> Vec<String> {
    let mut all: Vec<String> = sqlx::query_scalar("SELECT text FROM highlights")
        .fetch_all(d.engine.storage().pool())
        .await
        .unwrap();
    all.sort();
    all
}

/// Devices whose Zoteros are signed in to two zotero.org libraries holding an item of the same
/// key: an annotation one library puts in Zotero's trash removes its own highlight only.
#[tokio::test]
async fn a_trash_in_one_zotero_org_library_leaves_the_other_s_highlight() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (of_42, _) = Zotero::start(42).await;
    let (of_77, library_77) = Zotero::start(77).await;
    read(&a, &of_42).await;
    sync(&a, &server).await;
    sync(&b, &server).await;
    read(&b, &of_77).await;
    converge(&[&a, &b], &server).await;
    assert_eq!(passages(&a).await, ["Miss Brooke", "Miss Brooke"]);

    library_77.put(edited(annotation("ANNOTAT1", "Miss Brooke"), true));
    assert_eq!(read(&b, &of_77).await.removed, 1);
    converge(&[&a, &b], &server).await;
    assert_eq!(read(&a, &of_42).await.highlights.inserted, 0);
    converge(&[&a, &b], &server).await;
    for d in [&a, &b] {
        let left: Vec<String> = sqlx::query_scalar(
            "SELECT i.value FROM highlights h JOIN item_identifiers i ON i.book_id = h.book_id
              WHERE i.scheme = 'zotero' AND i.value LIKE 'users/%'",
        )
        .fetch_all(d.engine.storage().pool())
        .await
        .unwrap();
        assert_eq!(left, ["users/42/items/ARTICLE2"]);
    }
}

/// One Zotero library, signed in on one device and not yet on the other; its work names a DOI,
/// so the two devices' books are joined. The device not signed in keeps its work on the book
/// joined, whichever device read first, and writes its later annotations there; signed in, it
/// names each highlight as the other device does, and none is there twice.
#[tokio::test]
async fn a_work_joined_by_its_doi_with_another_device_s_stays_on_that_book() {
    for b_first in [false, true] {
        let server = TestServer::default();
        let (a, b) = pair(&server).await;
        let items = || {
            [
                article_with_doi("ARTICLE2"),
                pdf("PDFATTA3", "ARTICLE2"),
                annotation("ANNOTAT1", "Miss Brooke"),
            ]
        };
        let (signed_in, _) = Zotero::of(475_425, items()).await;
        let (not_yet, b_zotero) = Zotero::of(0, items()).await;
        let (first, then, first_zotero, then_zotero) = match b_first {
            false => (&a, &b, &signed_in, &not_yet),
            true => (&b, &a, &not_yet, &signed_in),
        };
        read(first, first_zotero).await;
        sync(first, &server).await;
        sync(then, &server).await;
        read(then, then_zotero).await;
        converge(&[&a, &b], &server).await;
        for d in [&a, &b] {
            assert_eq!(live_books(d).await, 1, "{b_first}");
        }
        let again = read(&b, &not_yet).await;
        assert!(again.works.is_empty(), "{b_first}: {again:?}");
        assert_eq!(again.highlights.inserted, 0, "{b_first}");

        b_zotero.put(edited(
            annotation("ANNOTAT2", "had that kind of beauty"),
            false,
        ));
        let later = read(&b, &not_yet).await;
        assert_eq!(
            (later.highlights.inserted, later.annotations_waiting),
            (1, 0),
            "{b_first}: {later:?}"
        );
        b_zotero.sign_in(475_425);
        read(&b, &not_yet).await;
        converge(&[&a, &b], &server).await;
        for d in [&a, &b] {
            assert_eq!(
                one_book(d).await.1,
                ["Miss Brooke", "had that kind of beauty"],
                "{b_first}"
            );
        }
    }
}

/// The book this device's Zotero placed the work `key` on.
async fn placed_on(d: &Device, key: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT json_extract(data, '$.bookmole.book') FROM zotero_items WHERE key = ?",
    )
    .bind(key)
    .fetch_one(d.engine.storage().pool())
    .await
    .unwrap()
}

/// The other book this device holds than `id`.
async fn other_book(d: &Device, id: i64) -> i64 {
    sqlx::query_scalar("SELECT id FROM books WHERE removed_at IS NULL AND id <> ?")
        .bind(id)
        .fetch_one(d.engine.storage().pool())
        .await
        .unwrap()
}

/// The id in sync of the book a device's Zotero placed `key` on.
async fn placed_gid(d: &Device, key: &str) -> fongo_sync_sqlite::core::Gid {
    let book = placed_on(d, key).await;
    let mut conn = d.engine.storage().pool().acquire().await.unwrap();
    let gid = crate::sync::book_gid(&mut conn, book)
        .await
        .unwrap()
        .unwrap();
    fongo_sync_sqlite::core::Gid::from_hex(&gid).unwrap()
}

/// Two devices whose Zoteros each placed one work on a book of their own, as
/// `(merging, receiving)`: a device that hears of a merge by sync keeps the row of the books'
/// smallest id in sync, so the receiving device is the one whose book has the larger, and loses
/// it to the merge.
async fn by_sync_id<'a, T>(a: (&'a Device, T), b: (&'a Device, T)) -> [(&'a Device, T); 2] {
    if placed_gid(a.0, "ARTICLE2").await < placed_gid(b.0, "ARTICLE2").await {
        [a, b]
    } else {
        [b, a]
    }
}

/// The reader merges, on one device, the books two devices' Zoteros made of one work. Neither
/// Zotero is signed in to zotero.org, so only each device's record of the work leads to its
/// book, and the record's trail of folds is off. The merge reaches the other device by sync and
/// removes the book its Zotero placed the work on, and the repair takes the work along: its
/// later annotation is written on the book that remains, and the work is not placed again.
#[tokio::test]
async fn a_merge_made_on_another_device_takes_the_work_along() {
    let _off = Off::trail();
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, a_zotero) = Zotero::start(0).await;
    let (on_b, b_zotero) = Zotero::start(0).await;
    read(&a, &on_a).await;
    read(&b, &on_b).await;
    converge(&[&a, &b], &server).await;
    let [(merging, _), (receiving, (its_server, its_zotero))] =
        by_sync_id((&a, (&on_a, &a_zotero)), (&b, (&on_b, &b_zotero))).await;
    let mine = placed_on(merging, "ARTICLE2").await;
    let theirs = placed_on(receiving, "ARTICLE2").await;
    let theirs_here = other_book(merging, mine).await;
    merging.engine.merge_books(theirs_here, mine).await.unwrap();
    converge(&[&a, &b], &server).await;
    assert!(
        !receiving
            .engine
            .storage()
            .book_present(theirs)
            .await
            .unwrap()
    );

    its_zotero.put(edited(
        annotation("ANNOTAT2", "had that kind of beauty"),
        false,
    ));
    let r = read(receiving, its_server).await;
    assert!(r.works.is_empty(), "{r:?}");
    assert_eq!(
        (r.highlights.inserted, r.annotations_waiting),
        (1, 0),
        "{r:?}"
    );
    converge(&[&a, &b], &server).await;
    for d in [&a, &b] {
        let (_, marks) = one_book(d).await;
        assert_eq!(
            marks
                .iter()
                .filter(|m| *m == "had that kind of beauty")
                .count(),
            1,
            "{marks:?}"
        );
    }
}

/// Turns one way a work follows its book's folds off for the test that holds it.
struct Off(&'static std::thread::LocalKey<std::cell::Cell<bool>>);

impl Off {
    /// The repair's following of folds.
    fn follow() -> Off {
        Off::set(&crate::storage::synced::FOLLOW_FOLDS)
    }

    /// The fold trail: the id in sync written into a record once its book has one.
    fn trail() -> Off {
        Off::set(&crate::storage::zotero::FILL_SYNCS)
    }

    fn set(switch: &'static std::thread::LocalKey<std::cell::Cell<bool>>) -> Off {
        switch.with(|on| on.set(false));
        Off(switch)
    }
}

impl Drop for Off {
    fn drop(&mut self) {
        self.0.with(|on| on.set(true));
    }
}

/// Neither Zotero is signed in, so only the receiving device's record of the work leads to its
/// book, and the repair does not move it. That book was made by a read, before it had an id in
/// sync; the device wrote the id into the record once sync gave it one. The other device merges
/// the two books, then the one remaining into a shelf of the reader's: the folds reach the
/// receiving device by sync, and the trail of folds from the recorded id leads its next read to
/// the book that remains, where its new annotation is written once and nothing waits.
#[tokio::test]
async fn the_fold_trail_leads_a_work_through_two_folds() {
    let _off = Off::follow();
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    a.engine
        .save_book(&crate::Book {
            title: Some("A shelf of fevers".into()),
            authors: vec!["Tertius Lydgate".into()],
            ..Default::default()
        })
        .await
        .unwrap();
    converge(&[&a, &b], &server).await;
    let (on_a, a_zotero) = Zotero::start(0).await;
    let (on_b, b_zotero) = Zotero::start(0).await;
    read(&a, &on_a).await;
    read(&b, &on_b).await;
    converge(&[&a, &b], &server).await;
    let [(merging, _), (receiving, (its_server, its_zotero))] =
        by_sync_id((&a, (&on_a, &a_zotero)), (&b, (&on_b, &b_zotero))).await;
    let mine = placed_on(merging, "ARTICLE2").await;
    let theirs = placed_on(receiving, "ARTICLE2").await;
    let theirs_here: i64 = sqlx::query_scalar(
        "SELECT id FROM books WHERE id <> ? AND title = 'Provincial Life in Middlemarch'",
    )
    .bind(mine)
    .fetch_one(merging.engine.storage().pool())
    .await
    .unwrap();
    let fevers: i64 = sqlx::query_scalar("SELECT id FROM books WHERE title = 'A shelf of fevers'")
        .fetch_one(merging.engine.storage().pool())
        .await
        .unwrap();
    let first = merging
        .engine
        .merge_books(theirs_here, mine)
        .await
        .unwrap()
        .remains;
    merging.engine.merge_books(first, fevers).await.unwrap();
    converge(&[&a, &b], &server).await;
    assert!(
        !receiving
            .engine
            .storage()
            .book_present(theirs)
            .await
            .unwrap()
    );
    assert_eq!(
        placed_on(receiving, "ARTICLE2").await,
        theirs,
        "the repair followed the folds"
    );

    its_zotero.put(edited(
        annotation("ANNOTAT2", "had that kind of beauty"),
        false,
    ));
    let r = read(receiving, its_server).await;
    let (remains, _) = one_book(receiving).await;
    // Matched by its identifier: by the record, through the trail, not by its title.
    assert_eq!(
        r.works.iter().map(|w| &w.outcome).collect::<Vec<_>>(),
        [&ZoteroOutcome::Matched {
            book_id: remains,
            by: ZoteroMatch::Identifier
        }],
        "{r:?}"
    );
    assert_eq!(
        (r.highlights.inserted, r.annotations_waiting),
        (1, 0),
        "{r:?}"
    );
    converge(&[&a, &b], &server).await;
    for d in [&a, &b] {
        let (_, marks) = one_book(d).await;
        assert_eq!(
            marks
                .iter()
                .filter(|m| *m == "had that kind of beauty")
                .count(),
            1,
            "{marks:?}"
        );
    }
}

/// Each highlight a device holds, as `(text, name, Zotero's note, the reader's note)`.
async fn named(d: &Device) -> Vec<(String, Option<String>, Option<String>, Option<String>)> {
    sqlx::query_as("SELECT text, origin_id, origin_note, annotation FROM highlights ORDER BY id")
        .fetch_all(d.engine.storage().pool())
        .await
        .unwrap()
}

/// Two devices read one zotero.org library, and the reader writes a note on its highlight; then
/// B's Zotero signs out. B's reads keep the highlight's zotero.org name, so A, still signed in,
/// finds it: A's edit of the annotation is written on the one highlight, the note kept, on both
/// devices; and so after B's Zotero signs in again.
#[tokio::test]
async fn a_zotero_signing_out_takes_no_highlight_s_name_away() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let items = [
        article_with_doi("ARTICLE2"),
        pdf("PDFATTA3", "ARTICLE2"),
        annotation("ANNOTAT1", "Miss Brooke"),
    ];
    let (on_a, a_zotero) = Zotero::of(42, items.clone()).await;
    let (on_b, b_zotero) = Zotero::of(42, items).await;
    read(&a, &on_a).await;
    converge(&[&a, &b], &server).await;
    read(&b, &on_b).await;
    converge(&[&a, &b], &server).await;
    let h: i64 = sqlx::query_scalar("SELECT id FROM highlights WHERE text = 'Miss Brooke'")
        .fetch_one(b.engine.storage().pool())
        .await
        .unwrap();
    b.engine
        .set_annotation(h, Some("the reader's own thought"))
        .await
        .unwrap();
    converge(&[&a, &b], &server).await;
    let one = |zotero_note: Option<&str>| {
        vec![(
            "Miss Brooke".to_string(),
            Some("users/42/items/ANNOTAT1".to_string()),
            zotero_note.map(str::to_string),
            Some("the reader's own thought".to_string()),
        )]
    };

    b_zotero.sign_in(0);
    read(&b, &on_b).await;
    converge(&[&a, &b], &server).await;
    read(&a, &on_a).await;
    converge(&[&a, &b], &server).await;
    for d in [&a, &b] {
        assert_eq!(named(d).await, one(None), "signed out");
    }

    let mut edit = edited(annotation("ANNOTAT1", "Miss Brooke"), false);
    edit["data"]["annotationComment"] = json!("edited in Zotero on A");
    a_zotero.put(edit.clone());
    let r = read(&a, &on_a).await;
    assert_eq!(
        (r.highlights.inserted, r.highlights.updated),
        (0, 1),
        "{r:?}"
    );
    converge(&[&a, &b], &server).await;
    for d in [&a, &b] {
        assert_eq!(named(d).await, one(Some("edited in Zotero on A")), "edited");
    }

    b_zotero.put(edit);
    b_zotero.sign_in(42);
    let r = read(&b, &on_b).await;
    assert_eq!(r.highlights.inserted, 0, "{r:?}");
    converge(&[&a, &b], &server).await;
    read(&a, &on_a).await;
    converge(&[&a, &b], &server).await;
    for d in [&a, &b] {
        assert_eq!(
            named(d).await,
            one(Some("edited in Zotero on A")),
            "signed in again"
        );
    }
}

/// Each highlight a device holds, as `(book, text, name, Zotero's note, the reader's note)`.
async fn placed_highlights(
    d: &Device,
) -> Vec<(i64, String, Option<String>, Option<String>, Option<String>)> {
    sqlx::query_as(
        "SELECT book_id, text, origin_id, origin_note, annotation FROM highlights ORDER BY id",
    )
    .fetch_all(d.engine.storage().pool())
    .await
    .unwrap()
}

/// Two devices read one zotero.org library, and the reader writes a note on its highlight. A's
/// Zotero moves to another zotero.org account, keeping its keys, and signs out before A reads; B's
/// moves to that account and reads, which takes the work and its highlight to the new library's
/// book. An edit of the annotation in A's Zotero is then written on that one highlight, the note
/// kept, and an annotation A's Zotero adds later lands beside it.
#[tokio::test]
async fn a_signed_out_zotero_follows_its_highlight_to_another_account() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let items = [
        article_with_doi("ARTICLE2"),
        pdf("PDFATTA3", "ARTICLE2"),
        annotation("ANNOTAT1", "Miss Brooke"),
    ];
    let (on_a, a_zotero) = Zotero::of(42, items.clone()).await;
    let (on_b, b_zotero) = Zotero::of(42, items).await;
    read(&a, &on_a).await;
    converge(&[&a, &b], &server).await;
    read(&b, &on_b).await;
    converge(&[&a, &b], &server).await;
    let h: i64 = sqlx::query_scalar("SELECT id FROM highlights WHERE text = 'Miss Brooke'")
        .fetch_one(b.engine.storage().pool())
        .await
        .unwrap();
    b.engine
        .set_annotation(h, Some("the reader's own thought"))
        .await
        .unwrap();
    converge(&[&a, &b], &server).await;

    a_zotero.sign_in(43);
    a_zotero.sign_in(0);
    b_zotero.sign_in(43);
    read(&a, &on_a).await;
    converge(&[&a, &b], &server).await;
    read(&b, &on_b).await;
    converge(&[&a, &b], &server).await;

    let mut edit = edited(annotation("ANNOTAT1", "Miss Brooke"), false);
    edit["data"]["annotationComment"] = json!("edited in Zotero on A");
    a_zotero.put(edit);
    let r = read(&a, &on_a).await;
    assert_eq!(
        (r.highlights.inserted, r.highlights.updated),
        (0, 1),
        "{r:?}"
    );
    converge(&[&a, &b], &server).await;
    // On each device, on the book its Zotero's work is on: the new library's.
    for d in [&a, &b] {
        assert_eq!(
            placed_highlights(d).await,
            [(
                placed_on(d, "ARTICLE2").await,
                "Miss Brooke".to_string(),
                Some("users/43/items/ANNOTAT1".to_string()),
                Some("edited in Zotero on A".to_string()),
                Some("the reader's own thought".to_string()),
            )],
        );
    }

    a_zotero.put(edited(
        annotation("ANNOTAT2", "had that kind of beauty"),
        false,
    ));
    let r = read(&a, &on_a).await;
    assert_eq!(r.highlights.inserted, 1, "{r:?}");
    converge(&[&a, &b], &server).await;
    for d in [&a, &b] {
        let held = placed_highlights(d).await;
        assert_eq!(held.len(), 2, "{held:?}");
        assert_eq!(held[0].0, held[1].0, "{held:?}");
    }
}

/// Two Zoteros never signed in, each holding one paper under keys of its own and naming one DOI:
/// the two books join in sync, and each device's later annotations are written on the book
/// that remains, each once, wherever the books were joined.
#[tokio::test]
async fn two_zoteros_holding_one_paper_by_one_doi_keep_to_the_book_joined_in_sync() {
    for b_reads_after_sync in [false, true] {
        let server = TestServer::default();
        let (a, b) = pair(&server).await;
        let (on_a, a_zotero) = Zotero::of(
            0,
            [
                article_with_doi("ARTICLEA"),
                pdf("PDFATTAA", "ARTICLEA"),
                on("ANNOTAA1", "PDFATTAA", "Miss Brooke"),
            ],
        )
        .await;
        let (on_b, b_zotero) = Zotero::of(
            0,
            [
                article_with_doi("ARTICLEB"),
                pdf("PDFATTBB", "ARTICLEB"),
                on("ANNOTBB1", "PDFATTBB", "Miss Brooke"),
            ],
        )
        .await;
        read(&a, &on_a).await;
        if b_reads_after_sync {
            converge(&[&a, &b], &server).await;
        }
        read(&b, &on_b).await;
        converge(&[&a, &b], &server).await;
        for d in [&a, &b] {
            assert_eq!(live_books(d).await, 1, "{b_reads_after_sync}");
        }

        a_zotero.put(edited(on("ANNOTAA2", "PDFATTAA", "a's new passage"), false));
        b_zotero.put(edited(on("ANNOTBB2", "PDFATTBB", "b's new passage"), false));
        for round in 0..2 {
            let (ra, rb) = (read(&a, &on_a).await, read(&b, &on_b).await);
            converge(&[&a, &b], &server).await;
            let new = usize::from(round == 0);
            for r in [&ra, &rb] {
                assert_eq!(
                    (r.highlights.inserted, r.annotations_waiting, r.works.len()),
                    (new, 0, 0),
                    "{b_reads_after_sync} {round}: {r:?}"
                );
            }
        }
        for d in [&a, &b] {
            assert_eq!(
                one_book(d).await.1,
                [
                    "Miss Brooke",
                    "Miss Brooke",
                    "a's new passage",
                    "b's new passage"
                ],
                "{b_reads_after_sync}"
            );
        }
    }
}

/// `annotation` at `version`, with Zotero's comment `comment`.
fn annotation_with(key: &str, text: &str, comment: &str, version: u64) -> Value {
    let mut a = annotation(key, text);
    a["version"] = json!(version);
    a["data"]["annotationComment"] = json!(comment);
    a
}

/// The highlight a device holds by the name `name`, as `(text, Zotero's note)`.
async fn known_as(d: &Device, name: &str) -> Vec<(String, Option<String>)> {
    sqlx::query_as("SELECT text, origin_note FROM highlights WHERE origin_id = ? ORDER BY id")
        .bind(name)
        .fetch_all(d.engine.storage().pool())
        .await
        .unwrap()
}

/// users/42 copied into users/43, keys kept, the copy's annotation edited apart: each library
/// has a highlight of ANNOTAT1. A's Zotero, on users/42, signs out; its trash and its edits of
/// ANNOTAT1 then reach only the highlight A wrote, never the copy's, whose key is the same: with
/// two devices, A trashes the annotation and restores it edited; with three, C (still on
/// users/42) trashes it and A edits it.
#[tokio::test]
async fn a_signed_out_zotero_never_takes_a_copied_library_s_highlight_by_its_key() {
    let original = [
        article_with_doi("ARTICLE2"),
        pdf("PDFATTA3", "ARTICLE2"),
        annotation("ANNOTAT1", "Miss Brooke"),
    ];
    let mut copy = original.clone();
    copy[2] = annotation_with(
        "ANNOTAT1",
        "a passage only the copy holds",
        "written in the copy",
        1,
    );
    let the_copy = || {
        vec![(
            "a passage only the copy holds".to_string(),
            Some("written in the copy".to_string()),
        )]
    };
    let ours = |comment: &str| vec![("Miss Brooke".to_string(), Some(comment.to_string()))];

    for three in [false, true] {
        let server = TestServer::default();
        let (a, b, c) = (device().await, device().await, device().await);
        let code = create(&a, &server).await;
        join(&b, &server, &code).await;
        join(&c, &server, &code).await;
        let all = [&a, &b, &c];
        converge(&all, &server).await;
        let (on_a, a_zotero) = Zotero::of(42, original.clone()).await;
        let (on_b, _) = Zotero::of(43, copy.clone()).await;
        let (on_c, c_zotero) = Zotero::of(42, original.clone()).await;
        read(&a, &on_a).await;
        converge(&all, &server).await;
        if three {
            read(&c, &on_c).await;
            converge(&all, &server).await;
        }
        read(&b, &on_b).await;
        converge(&all, &server).await;
        a_zotero.sign_in(0);
        read(&a, &on_a).await;
        converge(&all, &server).await;

        let trashing = edited(annotation("ANNOTAT1", "Miss Brooke"), true);
        if three {
            c_zotero.put(trashing);
            read(&c, &on_c).await;
        } else {
            a_zotero.put(trashing);
            read(&a, &on_a).await;
        }
        converge(&all, &server).await;
        for d in all {
            assert!(
                known_as(d, "users/42/items/ANNOTAT1").await.is_empty(),
                "{three}"
            );
            assert_eq!(
                known_as(d, "users/43/items/ANNOTAT1").await,
                the_copy(),
                "{three}"
            );
        }

        a_zotero.put(annotation_with("ANNOTAT1", "Miss Brooke", "edited on A", 3));
        let r = read(&a, &on_a).await;
        assert_eq!(r.highlights.inserted, 1, "{three}: {r:?}");
        converge(&all, &server).await;
        for d in all {
            assert_eq!(
                known_as(d, "users/43/items/ANNOTAT1").await,
                the_copy(),
                "{three}"
            );
            assert_eq!(
                known_as(d, "users/42/items/ANNOTAT1").await,
                ours("edited on A"),
                "{three}"
            );
        }
    }
}

/// This device's record of the annotation `key`: the highlight's id and its id in sync.
async fn record_of(d: &Device, key: &str) -> (i64, Option<String>) {
    sqlx::query_as(
        "SELECT json_extract(data, '$.bookmole.id'), json_extract(data, '$.bookmole.gid')
           FROM zotero_items WHERE key = ?",
    )
    .bind(key)
    .fetch_one(d.engine.storage().pool())
    .await
    .unwrap()
}

/// Two devices whose Zoteros name their library alike, as copies of one database would, each
/// write a highlight of ANNOTAT1 of one name on a book of their own (no book of a library no
/// number names joins another), and each record takes its highlight's id in sync; both devices
/// then hold both. Both Zoteros sign in to one zotero.org library and are read: each device
/// names its own book and highlight in it, and sync joins the two books, which folds the two
/// highlights into one. An edit of the annotation in either Zotero then lands on that one,
/// whichever device's highlight was folded away.
#[tokio::test]
async fn an_edit_after_two_highlights_were_folded_into_one_lands_on_it() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, a_zotero) = Zotero::start(0).await;
    let (on_b, b_zotero) = Zotero::start(0).await;
    for d in [&a, &b] {
        sqlx::query(
            "INSERT INTO zotero_libraries (library, name, version, read_at)
             VALUES ('library', '{\"here\":\"0a1b2c3d4e5f6071\"}', 0, 0)",
        )
        .execute(d.engine.storage().pool())
        .await
        .unwrap();
    }
    read(&a, &on_a).await;
    read(&b, &on_b).await;
    converge(&[&a, &b], &server).await;
    assert_eq!(live_books(&a).await, 2);
    for d in [&a, &b] {
        assert!(record_of(d, "ANNOTAT1").await.1.is_some());
    }
    a_zotero.sign_in(475_425);
    b_zotero.sign_in(475_425);
    read(&a, &on_a).await;
    read(&b, &on_b).await;
    converge(&[&a, &b], &server).await;
    for d in [&a, &b] {
        assert_eq!(one_book(d).await.1, ["Miss Brooke"]);
    }

    for (version, (d, zotero, served)) in [(&a, &a_zotero, &on_a), (&b, &b_zotero, &on_b)]
        .into_iter()
        .enumerate()
    {
        let comment = format!("edited in Zotero, {version}");
        let version = 2 + u64::try_from(version).unwrap();
        zotero.put(annotation_with(
            "ANNOTAT1",
            "Miss Brooke",
            &comment,
            version,
        ));
        let r = read(d, served).await;
        assert_eq!(
            (r.highlights.inserted, r.highlights.updated),
            (0, 1),
            "{r:?}"
        );
        converge(&[&a, &b], &server).await;
        for d in [&a, &b] {
            let held = placed_highlights(d).await;
            assert_eq!(held.len(), 1, "{held:?}");
            assert_eq!(held[0].3.as_deref(), Some(comment.as_str()));
        }
        let here: i64 = sqlx::query_scalar("SELECT id FROM highlights")
            .fetch_one(d.engine.storage().pool())
            .await
            .unwrap();
        assert_eq!(record_of(d, "ANNOTAT1").await.0, here);
    }
}

/// Every highlight a device holds, as `(id, created_at, name, text, Zotero's note)`.
async fn highlight_rows(d: &Device) -> Vec<(i64, i64, Option<String>, String, Option<String>)> {
    sqlx::query_as(
        "SELECT id, created_at, origin_id, text, origin_note FROM highlights ORDER BY id",
    )
    .fetch_all(d.engine.storage().pool())
    .await
    .unwrap()
}

/// This device's record of the annotation `key`: the highlight's id and its `created_at`.
async fn recorded_at(d: &Device, key: &str) -> (i64, i64) {
    sqlx::query_as(
        "SELECT json_extract(data, '$.bookmole.id'), json_extract(data, '$.bookmole.at')
           FROM zotero_items WHERE key = ?",
    )
    .bind(key)
    .fetch_one(d.engine.storage().pool())
    .await
    .unwrap()
}

async fn forget_gone(d: &Device) {
    sqlx::query("DELETE FROM zotero_highlights_gone")
        .execute(d.engine.storage().pool())
        .await
        .unwrap();
}

/// users/42 copied into users/43, keys kept, the copy's ANNOTAT1 edited apart. A reads users/42
/// and B the copy, the copy's highlight made in the second A's was. A's Zotero signs out and
/// trashes ANNOTAT1, so A's highlight goes; the copy's then reaches A and takes its id. A's
/// Zotero restoring ANNOTAT1 edited, or editing it in the trash, never reaches the copy's.
/// Cases: A's record without its id in sync; with it; with it, the delete made before this
/// device kept the ids of deleted highlights, so only the id in sync tells the rows apart.
#[tokio::test]
async fn a_highlight_given_a_trashed_one_s_id_in_its_second_is_never_taken_for_it() {
    let original = [
        article_with_doi("ARTICLE2"),
        pdf("PDFATTA3", "ARTICLE2"),
        annotation("ANNOTAT1", "Miss Brooke"),
    ];
    let mut copy = original.clone();
    copy[2] = annotation_with(
        "ANNOTAT1",
        "a passage only the copy holds",
        "written in the copy",
        1,
    );
    let the_copy = || {
        vec![(
            "a passage only the copy holds".to_string(),
            Some("written in the copy".to_string()),
        )]
    };
    for case in ["no gid", "gid", "gid, gone forgotten"] {
        for restore in [true, false] {
            let at = format!("{case}, restore {restore}");
            let server = TestServer::default();
            let (a, b) = pair(&server).await;
            let (on_a, a_zotero) = Zotero::of(42, original.clone()).await;
            let (on_b, _) = Zotero::of(43, copy.clone()).await;
            read(&a, &on_a).await;
            if case != "no gid" {
                converge(&[&a, &b], &server).await;
                assert!(record_of(&a, "ANNOTAT1").await.1.is_some(), "{at}");
            }
            let (id, created) = recorded_at(&a, "ANNOTAT1").await;
            read(&b, &on_b).await;
            sqlx::query("UPDATE highlights SET created_at = ? WHERE origin_id = ?")
                .bind(created)
                .bind("users/43/items/ANNOTAT1")
                .execute(b.engine.storage().pool())
                .await
                .unwrap();
            a_zotero.sign_in(0);
            read(&a, &on_a).await;
            a_zotero.put(edited(annotation("ANNOTAT1", "Miss Brooke"), true));
            assert_eq!(read(&a, &on_a).await.removed, 1, "{at}");
            if case.ends_with("forgotten") {
                forget_gone(&a).await;
            }
            converge(&[&a, &b], &server).await;
            let reused = highlight_rows(&a).await;
            assert!(
                reused.iter().any(|h| h.0 == id
                    && h.1 == created
                    && h.2.as_deref() == Some("users/43/items/ANNOTAT1")),
                "{at}: the copy's highlight did not take id {id} of second {created}: {reused:?}"
            );

            let r = if restore {
                a_zotero.put(annotation_with("ANNOTAT1", "Miss Brooke", "edited on A", 3));
                read(&a, &on_a).await
            } else {
                let mut t = edited(
                    annotation_with("ANNOTAT1", "Miss Brooke", "edited in the trash", 3),
                    true,
                );
                t["version"] = json!(3);
                a_zotero.put(t);
                read(&a, &on_a).await
            };
            assert_eq!((r.highlights.updated, r.removed), (0, 0), "{at}: {r:?}");
            converge(&[&a, &b], &server).await;
            for d in [&a, &b] {
                assert_eq!(
                    known_as(d, "users/43/items/ANNOTAT1").await,
                    the_copy(),
                    "{at}"
                );
            }
        }
    }
}

/// A's highlight of ANNOTAT1 is trashed, and the delete made before this device kept the ids of
/// deleted highlights. The highlight of another annotation, ANNOTAT2, then takes its id in its
/// second. Zotero restoring ANNOTAT1 edited, or editing it in the trash, leaves ANNOTAT2's.
#[tokio::test]
async fn a_trashed_highlight_s_id_taken_by_another_annotation_s_is_left_to_it() {
    for restore in [true, false] {
        let a = device().await;
        let (on_a, a_zotero) = Zotero::of(
            42,
            [
                article_with_doi("ARTICLE2"),
                pdf("PDFATTA3", "ARTICLE2"),
                annotation("ANNOTAT1", "Miss Brooke"),
            ],
        )
        .await;
        read(&a, &on_a).await;
        let (id, created) = recorded_at(&a, "ANNOTAT1").await;
        a_zotero.put(edited(annotation("ANNOTAT1", "Miss Brooke"), true));
        assert_eq!(read(&a, &on_a).await.removed, 1, "{restore}");
        forget_gone(&a).await;
        let mut other = on("ANNOTAT2", "PDFATTA3", "her finest touch");
        other["version"] = json!(2);
        a_zotero.put(other);
        assert_eq!(read(&a, &on_a).await.highlights.inserted, 1, "{restore}");
        sqlx::query("UPDATE highlights SET created_at = ? WHERE id = ?")
            .bind(created)
            .bind(id)
            .execute(a.engine.storage().pool())
            .await
            .unwrap();
        let before = highlight_rows(&a).await;
        assert_eq!(
            before
                .iter()
                .map(|h| (h.0, h.2.as_deref()))
                .collect::<Vec<_>>(),
            vec![(id, Some("users/42/items/ANNOTAT2"))],
            "{restore}"
        );

        if restore {
            a_zotero.put(annotation_with("ANNOTAT1", "Miss Brooke", "edited", 3));
        } else {
            let mut t = edited(
                annotation_with("ANNOTAT1", "Miss Brooke", "edited", 3),
                true,
            );
            t["version"] = json!(3);
            a_zotero.put(t);
        }
        let r = read(&a, &on_a).await;
        assert_eq!(
            (r.highlights.updated, r.removed),
            (0, 0),
            "{restore}: {r:?}"
        );
        let after = highlight_rows(&a).await;
        assert_eq!(after[0], before[0], "{restore}");
    }
}
