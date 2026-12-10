//! One Zotero library, kept in step by zotero.org, read on two devices of one library.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use wiremock::matchers::{method, path};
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
        let body = if query.get("format").map(String::as_str) == Some("versions") {
            items
                .iter()
                .map(|(k, v)| (k.clone(), v["version"].clone()))
                .collect::<serde_json::Map<_, _>>()
                .into()
        } else {
            let asked: Option<Vec<&str>> = query.get("itemKey").map(|k| k.split(',').collect());
            let shown: Vec<Value> = items
                .iter()
                .filter(|(k, _)| asked.as_ref().is_none_or(|a| a.contains(&k.as_str())))
                .map(|(_, v)| {
                    let mut v = v.clone();
                    v["library"] = json!({"type": "user", "id": user});
                    v
                })
                .collect();
            Value::Array(shown)
        };
        ResponseTemplate::new(200)
            .insert_header("Last-Modified-Version", "1")
            .set_body_json(body)
    }
}

impl Zotero {
    async fn start(user: u64) -> (MockServer, Zotero) {
        let server = MockServer::start().await;
        let zotero = Zotero(Arc::new(Mutex::new((user, BTreeMap::new()))));
        Mock::given(method("GET"))
            .and(path("/api/users/0/items"))
            .respond_with(zotero.clone())
            .mount(&server)
            .await;
        zotero.put(article());
        zotero.put(item(
            "PDFATTA3",
            json!({"itemType": "attachment", "parentItem": "ARTICLE2",
                   "contentType": "application/pdf"}),
        ));
        zotero.put(annotation("ANNOTAT1", "Miss Brooke"));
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
    item(
        key,
        json!({"itemType": "annotation", "parentItem": "PDFATTA3",
               "annotationType": "highlight", "annotationText": text,
               "annotationPosition": "{\"pageIndex\":1,\"rects\":[[72,700,300,712]]}"}),
    )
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
