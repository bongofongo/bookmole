//! One Zotero library, kept in step by zotero.org, read on two devices of one library.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::engine_tests::{Device, converge, create, device, join, sync};
use super::test_server::TestServer;
use crate::zotero::{ZoteroOptions, ZoteroOutcome, ZoteroReport};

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

/// The reader merges, on one device, the books two devices' Zoteros made of one work, neither
/// signed in to zotero.org, so no book holds a name of the work: the merge reaches the other
/// device by sync and removes the book its Zotero placed the work on, and the work goes along,
/// so its later annotations are written on the book that remains. The row a merge keeps is the
/// same whichever way round the books are named, so the merge is made on the device whose book
/// it keeps.
#[tokio::test]
async fn a_merge_made_on_another_device_takes_the_work_along() {
    for keep_first in [true, false] {
        let server = TestServer::default();
        let (a, b) = pair(&server).await;
        let (on_a, a_zotero) = Zotero::start(0).await;
        let (on_b, b_zotero) = Zotero::start(0).await;
        read(&a, &on_a).await;
        read(&b, &on_b).await;
        converge(&[&a, &b], &server).await;
        let (a_book, b_book) = (
            placed_on(&a, "ARTICLE2").await,
            placed_on(&b, "ARTICLE2").await,
        );
        let (stays, _) = {
            let other = other_book(&a, a_book).await;
            let mut conn = a.engine.storage().pool().acquire().await.unwrap();
            crate::storage::survivor(&mut conn, "books", a_book, other)
                .await
                .unwrap()
        };
        let (merging, receiving, zotero, own) = if stays == a_book {
            (&a, &b, (&on_b, &b_zotero), a_book)
        } else {
            (&b, &a, (&on_a, &a_zotero), b_book)
        };
        let other = other_book(merging, own).await;
        let (src, dst) = if keep_first {
            (other, own)
        } else {
            (own, other)
        };
        let removed_there = placed_on(receiving, "ARTICLE2").await;
        merging.engine.merge_books(src, dst).await.unwrap();
        converge(&[&a, &b], &server).await;
        assert!(
            !receiving
                .engine
                .storage()
                .book_present(removed_there)
                .await
                .unwrap(),
            "{keep_first}: the merge kept book {removed_there} of the device receiving it"
        );

        zotero.1.put(edited(
            annotation("ANNOTAT2", "had that kind of beauty"),
            false,
        ));
        let r = read(receiving, zotero.0).await;
        assert!(r.works.is_empty(), "{keep_first}: {r:?}");
        assert_eq!(
            (r.highlights.inserted, r.annotations_waiting),
            (1, 0),
            "{keep_first}: {r:?}"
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
                "{keep_first}: {marks:?}"
            );
        }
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
