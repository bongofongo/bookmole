//! Queries run against a small library whose every row is known: a test per documented field,
//! the default exclusions, hostile values, and paging that partitions every sort.

use std::collections::HashSet;

use super::{
    QueryErrorKind, QueryInput, QueryPage, QueryRequest, QueryRows, QuerySort, Scope, field_names,
};
use crate::error::EngineError;
use crate::notes::{NewNoteInput, NoteKind};
use crate::{Engine, EngineConfig};

/// Unix seconds at midnight UTC of a `YYYY-MM-DD` day, plus `hour` hours.
fn at(day: &str, hour: i64) -> i64 {
    crate::storage::parse_local_date(day)
        .unwrap()
        .midnight()
        .assume_utc()
        .unix_timestamp()
        + hour * 3600
}

pub(super) async fn engine() -> (tempfile::TempDir, Engine) {
    let tmp = tempfile::tempdir().unwrap();
    let engine = Engine::open(EngineConfig::in_memory(tmp.path()))
        .await
        .unwrap();
    (tmp, engine)
}

pub(super) async fn exec(e: &Engine, sql: &str) {
    sqlx::query(sql)
        .execute(e.storage().pool())
        .await
        .unwrap_or_else(|err| panic!("{err}: {sql}"));
}

struct B<'a> {
    id: i64,
    title: &'a str,
    authors: &'a [&'a str],
    publish_year: Option<i64>,
    first_published: Option<i64>,
    language: Option<&'a str>,
    series: Option<&'a str>,
    publisher: Option<&'a str>,
    kind: Option<&'a str>,
    created: i64,
    removed: Option<i64>,
}

async fn book(e: &Engine, b: B<'_>) {
    let authors: Vec<String> = b.authors.iter().map(|s| s.to_string()).collect();
    sqlx::query(
        "INSERT INTO books (id, title, sort_title, sort_author, authors, publish_year,
                            first_published, language, series, publisher, kind, page_count,
                            created_at, last_modified, removed_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 200, ?, ?, ?)",
    )
    .bind(b.id)
    .bind(b.title)
    .bind(crate::sort::sort_title(b.title))
    .bind(crate::sort::author_key(&authors))
    .bind(serde_json::to_string(&authors).unwrap())
    .bind(b.publish_year)
    .bind(b.first_published)
    .bind(b.language)
    .bind(b.series)
    .bind(b.publisher)
    .bind(b.kind)
    .bind(b.created)
    .bind(b.id * 100)
    .bind(b.removed)
    .execute(e.storage().pool())
    .await
    .unwrap();
}

async fn note(e: &Engine, book: Option<i64>, title: &str, body: &str) -> i64 {
    e.create_note(NewNoteInput {
        book_id: book,
        reading_id: None,
        highlight_id: None,
        page: None,
        location: None,
        kind: NoteKind::Note,
        title: Some(title.into()),
        body: body.into(),
    })
    .await
    .unwrap()
    .id
}

/// The references the fixture gives its second passage and first item, which "Loose ends" links to.
const PASSAGE_TWO: &str = "22222222222222222222222222";
const ITEM_ONE: &str = "11111111111111111111111111";

/// The library every field test reads. Ids are fixed so each test names what it expects.
pub(super) struct Lib {
    _tmp: tempfile::TempDir,
    pub e: Engine,
    /// Notes, by title: egoism, vocation, casaubon, loose.
    pub n: [i64; 4],
}

#[expect(clippy::too_many_lines)]
async fn library() -> Lib {
    let (tmp, e) = engine().await;
    let eliot: &[&str] = &["George Eliot"];
    for b in [
        B {
            id: 1,
            title: "Middlemarch",
            authors: eliot,
            publish_year: Some(1994),
            first_published: Some(1871),
            language: Some("en-GB"),
            series: None,
            publisher: Some("Penguin Classics"),
            kind: Some("book"),
            created: at("2024-01-01", 0),
            removed: None,
        },
        B {
            id: 2,
            title: "Silas Marner",
            authors: eliot,
            publish_year: Some(1996),
            first_published: Some(1861),
            language: Some("en"),
            series: Some("Eliot novels"),
            publisher: Some("Penguin"),
            kind: Some("book"),
            created: at("2025-05-01", 0),
            removed: None,
        },
        B {
            id: 3,
            title: "Attention Is All You Need",
            authors: &["Ashish Vaswani", "Noam Shazeer"],
            publish_year: Some(2017),
            first_published: None,
            language: Some("en"),
            series: None,
            publisher: None,
            kind: Some("paper"),
            created: at("2026-11-30", 0),
            removed: None,
        },
        B {
            id: 4,
            title: "The Mill on the Floss",
            authors: eliot,
            publish_year: Some(1860),
            first_published: None,
            language: Some("en"),
            series: None,
            publisher: None,
            kind: Some("book"),
            created: at("2023-01-01", 0),
            removed: Some(at("2026-11-20", 0)),
        },
        B {
            id: 5,
            title: "Daniel Deronda",
            authors: eliot,
            publish_year: Some(1876),
            first_published: None,
            language: Some("fr"),
            series: None,
            publisher: None,
            kind: None,
            created: at("2023-02-01", 0),
            removed: None,
        },
        B {
            id: 6,
            title: "Ozymandias",
            authors: &["Percy Bysshe Shelley"],
            publish_year: Some(1818),
            first_published: None,
            language: None,
            series: None,
            publisher: None,
            kind: Some("poem"),
            created: at("2023-03-01", 0),
            removed: None,
        },
        B {
            id: 7,
            title: "100% Pure_Fun",
            authors: &[],
            publish_year: None,
            first_published: None,
            language: None,
            series: None,
            publisher: None,
            kind: None,
            created: at("2023-04-01", 0),
            removed: None,
        },
    ] {
        book(&e, b).await;
    }
    let doi = crate::identifiers::normalise_doi("10.48550/arXiv.1706.03762").unwrap();
    let t = |d: &str| at(d, 0);
    for sql in [
        "UPDATE books SET isbn_13 = '9780141439549', isbn_10 = '0141439548', \
         cover_path = 'covers/1.jpg' WHERE id = 1"
            .to_string(),
        format!(
            "INSERT INTO readings (id, book_id, status, started_at, finished_at, current_page,
                                   created_at, last_modified) VALUES
             (1, 1, 'finished', {}, {}, NULL, 1, 1),
             (2, 2, 'reading', {}, NULL, 50, 1, 1),
             (3, 5, 'abandoned', {}, NULL, NULL, 1, 1),
             (4, 1, 'abandoned', {}, {}, NULL, 1, 1)",
            t("2024-01-10"),
            t("2024-03-05"),
            t("2026-11-01"),
            t("2025-01-01"),
            t("2020-01-01"),
            t("2020-02-01"),
        ),
        "INSERT INTO book_tags (book_id, tag, source) VALUES
         (1, 'classic', 'goodreads'), (2, 'Classic', 'calibre'), (3, 'attention', 'user')"
            .into(),
        "INSERT INTO book_lists (id, name, created_at, updated_at) VALUES
         (1, 'Victorian', 0, 0), (2, 'To read', 0, 0)"
            .into(),
        "INSERT INTO book_list_entries (list_id, book_id, position, added_at) VALUES
         (1, 1, 0, 0), (1, 2, 1, 0), (2, 3, 0, 0)"
            .into(),
        format!(
            "INSERT INTO item_identifiers (book_id, scheme, value, source, created_at) VALUES
             (3, 'doi', '{doi}', 'user', 0), (3, 'arxiv', '1706.03762', 'user', 0),
             (2, 'zotero', 'users/42/items/ABCD2345', 'zotero', 0)"
        ),
        // The reader's kind over the sources': Daniel Deronda a poem, Ozymandias none.
        "INSERT INTO item_reader_values (book_id, field, value, set_at) VALUES
         (5, 'kind', 'poem', 1), (6, 'kind', '', 1), (1, 'citation-key', 'Eliot1871', 1)"
            .into(),
        "INSERT INTO item_fields (book_id, field, value, source, fetched_at) VALUES
         (2, 'citation-key', 'eliot1861', 'crossref', 0),
         (1, 'citation-key', 'middlemarch', 'crossref', 0)"
            .into(),
        // Silas Marner a part of Middlemarch by the reader; 100% Pure_Fun by a provider the
        // reader took back.
        "INSERT INTO item_relations (book_id, relation, other_id, position, source, created_at)
         VALUES (2, 'part-of', 1, 1, 'user', 0), (7, 'part-of', 1, 2, 'crossref', 0),
                (7, 'not-part-of', 1, NULL, 'user', 0)"
            .into(),
        "INSERT INTO copies (book_id, form, tenure, have_now, learned_from, created_at,
                             updated_at) VALUES
         (1, 'print', 'own', NULL, 'user', 0, 0), (2, 'file', 'own', 1, 'user', 0, 0),
         (5, 'app', 'subscription', 0, 'user', 0, 0)"
            .into(),
        "INSERT INTO book_files (sha256, book_id, format, size, added_at)
         VALUES ('aa', 1, 'epub', 1, 0)"
            .into(),
        format!(
            "INSERT INTO highlights (id, book_id, text, page, color, origin, source, ko_datetime,
                                     origin_note, annotation, identity_hash, created_at) VALUES
             (1, 1, 'born in moral stupidity', 211, 'yellow', 'koreader', 'koreader',
              '2024-02-01 10:00:00', NULL, 'egoism', 'h1', {}),
             (2, 1, 'the growing good of the world', 896, 'red', 'apple_books', 'apple_books',
              NULL, 'ending', NULL, 'h2', {}),
             (3, 2, 'gold', 10, NULL, 'user', 'user', NULL, NULL, '  ', 'h3', {}),
             (4, 4, 'the river', 1, 'yellow', 'koreader', 'koreader', NULL, NULL, NULL, 'h4', {}),
             (5, 3, 'attention weights', 3, NULL, NULL, 'preview', NULL, NULL, NULL, 'h5', {}),
             (6, 1, '100% of_it', NULL, NULL, NULL, 'weird', NULL, '', NULL, 'h6', {})",
            t("2024-02-02"),
            t("2024-03-04"),
            t("2025-06-01"),
            t("2026-11-01"),
            t("2026-12-03"),
            t("2023-01-01"),
        ),
        "UPDATE highlights SET page_label = 'xiv', mark = 'underline' WHERE id = 1".into(),
        "UPDATE highlights SET mark = 'highlight' WHERE id = 2".into(),
    ] {
        exec(&e, &sql).await;
    }
    let casaubon = note(&e, None, "Casaubon", "The key to all mythologies.").await;
    let vocation = note(
        &e,
        Some(2),
        "On vocation",
        "What is a vocation? A question.",
    )
    .await;
    let egoism = note(
        &e,
        Some(1),
        "On egoism",
        "Dorothea and [[Casaubon]]. See [[On vocation]].",
    )
    .await;
    exec(
        &e,
        &format!(
            "INSERT INTO passage_refs (ref, highlight_id, created_at) VALUES ('{PASSAGE_TWO}', 2, 0)"
        ),
    )
    .await;
    exec(
        &e,
        &format!("INSERT INTO item_refs (ref, book_id, created_at) VALUES ('{ITEM_ONE}', 1, 0)"),
    )
    .await;
    let loose = note(
        &e,
        None,
        "Loose ends",
        &format!(
            "Nothing written yet: [[Nowhere#Heading]]\n\n\
             [the growing good](bookmole://passage/{PASSAGE_TWO}) of \
             [Middlemarch](bookmole://item/{ITEM_ONE})"
        ),
    )
    .await;
    e.cite(egoism, 1).await.unwrap();
    e.cite(vocation, 3).await.unwrap();
    for (id, kind, created, changed, parts) in [
        (egoism, "note", at("2024-02-10", 0), at("2024-02-11", 0), 1),
        (
            vocation,
            "question",
            at("2026-12-01", 0),
            at("2026-12-04", 12),
            1,
        ),
        (
            casaubon,
            "note",
            at("2025-01-01", 0),
            at("2025-01-02", 0),
            2,
        ),
        (
            loose,
            "session",
            at("2026-12-04", 8),
            at("2026-12-04", 8),
            1,
        ),
    ] {
        exec(
            &e,
            &format!(
                "UPDATE notes SET kind = '{kind}', created_at = {created},
                        last_modified = {changed}, parts = {parts} WHERE id = {id}"
            ),
        )
        .await;
    }
    Lib {
        _tmp: tmp,
        e,
        n: [egoism, vocation, casaubon, loose],
    }
}

pub(super) fn request(scope: Scope, text: &str) -> QueryRequest {
    QueryRequest {
        scope,
        input: QueryInput::Text(text.into()),
        sort: None,
        limit: super::MAX_LIMIT,
        cursor: None,
        today: "2026-12-04".into(),
        utc_offset_minutes: 0,
    }
}

pub(super) fn ids(page: &QueryPage) -> Vec<i64> {
    match &page.rows {
        QueryRows::Items(r) => r.iter().map(|b| b.id.unwrap()).collect(),
        QueryRows::Passages(r) => r.iter().map(|p| p.id).collect(),
        QueryRows::Notes(r) => r.iter().map(|n| n.note.id).collect(),
    }
}

impl Lib {
    async fn found(&self, scope: Scope, text: &str) -> Vec<i64> {
        let page = self
            .e
            .query(&request(scope, text))
            .await
            .unwrap_or_else(|e| panic!("{text}: {e}"));
        let mut found = ids(&page);
        found.sort_unstable();
        found
    }

    async fn refused(&self, scope: Scope, text: &str) -> QueryErrorKind {
        match self.e.query(&request(scope, text)).await {
            Err(EngineError::Query(q)) => q.kind,
            other => panic!("{text} was not refused: {other:?}"),
        }
    }

    /// Note ids, sorted, from the fixture's names.
    fn notes(&self, which: &[usize]) -> Vec<i64> {
        let mut v: Vec<i64> = which.iter().map(|i| self.n[*i]).collect();
        v.sort_unstable();
        v
    }
}

const EGOISM: usize = 0;
const VOCATION: usize = 1;
const CASAUBON: usize = 2;
const LOOSE: usize = 3;

/// Each case is `(scope, query, expected ids)`; for notes the ids are fixture indexes.
async fn check(lib: &Lib, cases: &[(Scope, &str, &[i64])]) -> HashSet<(Scope, String)> {
    let mut covered = HashSet::new();
    for (scope, text, want) in cases {
        let want: Vec<i64> = if *scope == Scope::Notes {
            lib.notes(&want.iter().map(|i| *i as usize).collect::<Vec<_>>())
        } else {
            let mut w = want.to_vec();
            w.sort_unstable();
            w
        };
        assert_eq!(lib.found(*scope, text).await, want, "{scope}: {text}");
        let canonical = super::print(&super::parse(*scope, text).unwrap());
        for f in field_names(*scope) {
            if canonical.contains(&format!("{f}:")) {
                covered.insert((*scope, f.to_string()));
            }
        }
    }
    covered
}

#[tokio::test]
#[expect(clippy::too_many_lines)]
async fn every_documented_field_finds_what_it_says() {
    let lib = library().await;
    use Scope::{Items, Notes, Passages};
    let (e, v, c, l) = (
        EGOISM as i64,
        VOCATION as i64,
        CASAUBON as i64,
        LOOSE as i64,
    );
    let cases: &[(Scope, &str, &[i64])] = &[
        (Items, "links-from:(kind:session)", &[1]),
        (Items, "links-from:(kind:question)", &[]),
        (Items, "", &[1, 2, 3, 5, 6, 7]),
        (Items, "kind:paper", &[3]),
        (Items, "kind:BOOK", &[1, 2]),
        (Items, "-kind:book", &[3, 5, 6, 7]),
        (Items, "kind:poem", &[5]),
        (Items, "-kind:poem", &[1, 2, 3, 6, 7]),
        (Items, "zotero:users/42/items/abcd2345", &[2]),
        (
            Items,
            r#"zotero:"zotero://select/users/42/items/ABCD2345""#,
            &[2],
        ),
        (Items, "zotero:library/items/ABCD2345", &[]),
        (Items, "citekey:eliot1871", &[1]),
        (Items, "citation-key:@ELIOT1861", &[2]),
        (Items, "citekey:middlemarch", &[]),
        (Items, "part-of:(middlemarch)", &[2]),
        (Items, "has-part:(title:silas)", &[1]),
        (Items, "has-part:(title:pure)", &[]),
        (
            Items,
            "part-of:bookmole://item/11111111111111111111111111",
            &[2],
        ),
        (Items, "-part-of:(middlemarch)", &[1, 3, 5, 6, 7]),
        (Items, "title:march", &[1]),
        (Items, "author:eliot", &[1, 2, 5]),
        (Items, "authors:Vaswani", &[3]),
        (Items, "tag:classic", &[1, 2]),
        (Items, "year:1850..1880", &[1, 2, 5]),
        (Items, "year:<1850", &[6]),
        (Items, "year:2017", &[3]),
        (Items, "year:..", &[1, 2, 3, 5, 6]),
        (Items, "lang:en", &[1, 2, 3]),
        (Items, "lang:en-gb", &[1]),
        (Items, "language:fr", &[5]),
        (Items, "series:eliot", &[2]),
        (Items, "publisher:penguin", &[1, 2]),
        (Items, "isbn:0141439548", &[1]),
        (Items, "isbn:978-0-14-143954-9", &[1]),
        (Items, "doi:10.48550/arXiv.1706.03762", &[3]),
        (Items, "doi:https://doi.org/10.48550/ARXIV.1706.03762", &[3]),
        (Items, "arxiv:1706.03762v2", &[3]),
        (Items, "list:victorian", &[1, 2]),
        (Items, r#"list:"to read""#, &[3]),
        (Items, "state:finished", &[1]),
        (Items, "state:reading", &[2]),
        (Items, "state:put-down", &[5]),
        (Items, "state:unread", &[3, 6, 7]),
        (Items, "started:2024", &[1]),
        (Items, "started:2026-11", &[2]),
        (Items, "finished:2024-03", &[1]),
        (Items, "finished:..", &[1]),
        (Items, "added:2026-11-30", &[3]),
        (Items, "added:7d", &[3]),
        (Items, "added:<2024", &[5, 6, 7]),
        (Items, "removed:2026-11", &[4]),
        (Items, "removed:..", &[4]),
        (Items, "-removed:..", &[1, 2, 3, 5, 6, 7]),
        (Items, "removed:.. OR kind:poem", &[4, 5]),
        (Items, "copy:print", &[1]),
        (Items, "copy:file", &[2]),
        (Items, "copy:app", &[]),
        (Items, "copy:none", &[3, 5, 6, 7]),
        (Items, "has:cover", &[1]),
        (Items, "has:notes", &[1, 2]),
        (Items, "has:passages", &[1, 2, 3]),
        (Items, "has:file", &[1]),
        (Items, "passage:(colour:yellow)", &[1]),
        (Items, "passages:(has:annotation)", &[1]),
        (Items, "passage:()", &[1, 2, 3]),
        (Items, "note:(kind:question)", &[2]),
        (Items, "-note:()", &[3, 5, 6, 7]),
        (Items, "middlemarch", &[1]),
        (Items, "eli*", &[1, 2, 5]),
        (Items, "ma", &[1, 2, 6]),
        (Items, r#""silas marner""#, &[2]),
        (Passages, "", &[1, 2, 3, 5, 6]),
        (Passages, "item:(author:eliot)", &[1, 2, 3, 6]),
        (Passages, "book:(removed:..)", &[4]),
        (Passages, "colour:yellow", &[1]),
        (Passages, "color:YELLOW", &[1]),
        (Passages, "-colour:yellow", &[2, 3, 5, 6]),
        (Passages, "origin:apple-books", &[2]),
        (Passages, "origin:apple_books", &[2]),
        (Passages, "origin:preview", &[5]),
        (Passages, "origin:koreader", &[1, 6]),
        (Passages, "marked:2024-02", &[1]),
        (Passages, "marked:2024-03-04", &[2]),
        (Passages, "marked:2025", &[3]),
        (Passages, "marked:yesterday", &[5]),
        (Passages, "page:200..900", &[1, 2]),
        (Passages, "page:<20", &[3, 5]),
        (Passages, "page:..", &[1, 2, 3, 5]),
        (Passages, "has:note", &[2]),
        (Passages, "has:annotation", &[1]),
        (Passages, "has:citation", &[1, 3]),
        (Passages, "cited-by:(title:egoism)", &[1]),
        (Passages, "cited-by:(kind:question)", &[3]),
        (Passages, "links-from:(kind:session)", &[2]),
        (Passages, r#"links-from:"loose ends""#, &[2]),
        (Passages, "links-from:(title:egoism)", &[]),
        (Passages, "moral stupidity", &[1]),
        (Passages, r#""good of the world""#, &[2]),
        (Passages, r#""world of good""#, &[]),
        (Passages, "egoism", &[1]),
        (Passages, "grow*", &[2]),
        (Notes, "", &[e, v, c, l]),
        (Notes, "kind:question", &[v]),
        (Notes, "kind:session", &[l]),
        (Notes, "-kind:note", &[v, l]),
        (Notes, "title:vocation", &[v]),
        (Notes, "item:(title:middlemarch)", &[e]),
        (Notes, "book:()", &[e, v]),
        (Notes, "links-to:(title:casaubon)", &[e]),
        (Notes, "links-to:Casaubon", &[e]),
        (Notes, "links-to:nowhere", &[l]),
        (Notes, "links-from:(title:egoism)", &[v, c]),
        (Notes, "links-to:Nowhere#Heading", &[l]),
        (Notes, "links-to:nowhere#heading", &[l]),
        (Notes, "links-to:Nowhere#Elsewhere", &[]),
        (Notes, "links-to:Nowhere#^Heading", &[]),
        (Notes, r#"links-from:"On egoism""#, &[v, c]),
        (Notes, "cites:(page:211)", &[e]),
        (Notes, "cites:()", &[e, v]),
        (Notes, "created:2026-12", &[v, l]),
        (Notes, "changed:today", &[v, l]),
        (Notes, "created:<=2025", &[e, c]),
        (Notes, "has:links", &[e, l]),
        (Notes, "has:backlinks", &[v, c]),
        (Notes, "has:parts", &[c]),
        (Notes, "mythologies", &[c]),
        (Notes, "dorothea OR question", &[e, v]),
        (Passages, "label:XIV", &[1]),
        (Passages, "page-label:xv", &[]),
        (Passages, "mark:underline", &[1]),
        (Passages, "mark:highlight", &[2]),
        (Passages, "-mark:highlight", &[1, 3, 5, 6]),
    ];
    let covered = check(&lib, cases).await;
    for scope in Scope::ALL {
        for f in field_names(scope) {
            // Covered by `a_reference_finds_what_it_names`: a reference is made at run time.
            if f == "ref" {
                continue;
            }
            assert!(
                covered.contains(&(scope, f.to_string())),
                "no case for {scope} field `{f}`"
            );
        }
    }
}

/// `links-to` names a passage, an item or a note by reference, bare or as a URI with a fragment,
/// and finds a link written with any reference of the row; `links-from` names a note by one.
#[tokio::test]
async fn a_link_is_found_by_what_it_names() {
    use crate::refs::{EntityUri, Ref, RefKind};
    let lib = library().await;
    let s = lib.e.storage();
    let casaubon = s.ensure_ref(RefKind::Note, lib.n[CASAUBON]).await.unwrap();
    let alias = Ref([9; 16]);
    exec(
        &lib.e,
        &format!(
            "INSERT INTO note_refs (ref, note_id, created_at) VALUES ('{alias}', {}, 0)",
            lib.n[CASAUBON]
        ),
    )
    .await;
    let by_uri = note(
        &lib.e,
        None,
        "Keys",
        &format!(
            "[the key](bookmole://note/{alias}#The%20key) and [[On vocation#^q1]]\n\n\
             [[#Below]]\n\n# Below"
        ),
    )
    .await;
    let uri = |k, r| EntityUri::new(k, r).to_string();
    let item = Ref::parse(ITEM_ONE).unwrap();
    let passage = Ref::parse(PASSAGE_TWO).unwrap();
    let nowhere = Ref([0; 16]);
    let loose = lib.n[LOOSE];
    let egoism = lib.n[EGOISM];
    for (text, want) in [
        (format!("links-to:{passage}"), vec![loose]),
        (
            format!("links-to:{}", uri(RefKind::Passage, passage)),
            vec![loose],
        ),
        (
            format!("links-to:{}", uri(RefKind::Item, item)),
            vec![loose],
        ),
        (format!("links-to:{}", uri(RefKind::Note, passage)), vec![]),
        (format!("links-to:{nowhere}"), vec![]),
        // A link written with one reference of a note is found by another.
        (format!("links-to:{casaubon}"), {
            let mut v = vec![egoism, by_uri];
            v.sort_unstable();
            v
        }),
        (
            format!("links-to:\"{}#The key\"", uri(RefKind::Note, casaubon)),
            vec![by_uri],
        ),
        (
            format!("links-to:{}#^nothing", uri(RefKind::Note, casaubon)),
            vec![],
        ),
        ("links-to:\"On vocation#^q1\"".to_string(), vec![by_uri]),
        ("links-to:(title:casaubon)".to_string(), {
            let mut v = vec![egoism, by_uri];
            v.sort_unstable();
            v
        }),
        ("links-to:(title:keys)".to_string(), vec![by_uri]),
        // A title means the notes with it, however a link reaches them.
        ("links-to:casaubon".to_string(), {
            let mut v = vec![egoism, by_uri];
            v.sort_unstable();
            v
        }),
        ("links-to:\"Casaubon#The key\"".to_string(), vec![by_uri]),
        ("links-to:keys".to_string(), vec![by_uri]),
        ("links-to:\"Keys#Below\"".to_string(), vec![by_uri]),
        ("links-to:\"Keys#Above\"".to_string(), vec![]),
        (
            format!("links-from:{}", uri(RefKind::Note, casaubon)),
            vec![],
        ),
        ("links-from:keys".to_string(), {
            let mut v = vec![by_uri, lib.n[CASAUBON], lib.n[VOCATION]];
            v.sort_unstable();
            v
        }),
        ("has:backlinks".to_string(), {
            let mut v = vec![lib.n[VOCATION], lib.n[CASAUBON]];
            v.sort_unstable();
            v
        }),
    ] {
        assert_eq!(lib.found(Scope::Notes, &text).await, want, "{text}");
    }
    let keys_ref = s.ensure_ref(RefKind::Note, by_uri).await.unwrap();
    assert_eq!(
        lib.found(Scope::Notes, &format!("links-from:{keys_ref}"))
            .await,
        lib.found(Scope::Notes, "links-from:keys").await
    );
    for text in [
        "links-to:bookmole://shelf/x".to_string(),
        "links-to:bookmole://note/x".to_string(),
        "links-to:Casaubon#".to_string(),
        "links-from:Casaubon#Heading".to_string(),
        format!("links-from:{}", uri(RefKind::Passage, passage)),
    ] {
        assert!(
            matches!(
                lib.refused(Scope::Notes, &text).await,
                QueryErrorKind::BadValue { .. }
            ),
            "{text}"
        );
    }
}

async fn fold(e: &Engine, gone: crate::refs::Ref, into: crate::refs::Ref) {
    exec(
        e,
        &format!(
            "INSERT INTO folded_refs (ref, into_ref, created_at) VALUES ('{gone}', '{into}', 0)"
        ),
    )
    .await;
}

/// A link written with a name of a row folded away is a link to the row kept, two folds on, from
/// either side; one whose folds lead round to nothing is found by its own reference alone.
#[tokio::test]
async fn a_link_to_a_folded_row_is_found_as_a_link_to_the_row_kept() {
    use crate::refs::{EntityUri, Ref, RefKind};
    let lib = library().await;
    let s = lib.e.storage();
    let casaubon = s.ensure_ref(RefKind::Note, lib.n[CASAUBON]).await.unwrap();
    let r = |n: u8| Ref([n; 16]);
    let (note_gone, passage_gone, item_gone, round) = (r(1), r(2), r(3), r(4));
    let before = |gone: Ref| Ref([gone.0[0] + 16; 16]);
    let mut folds = vec![(round, before(round)), (before(round), round)];
    for (gone, into) in [
        (note_gone, casaubon),
        (passage_gone, Ref::parse(PASSAGE_TWO).unwrap()),
        (item_gone, Ref::parse(ITEM_ONE).unwrap()),
    ] {
        folds.extend([(gone, into), (before(gone), gone)]);
    }
    for (gone, into) in folds {
        fold(&lib.e, gone, into).await;
    }
    let uri = |k, r| EntityUri::new(k, r).to_string();
    let by_note = note(
        &lib.e,
        None,
        "Keys",
        &format!(
            "[a](bookmole://note/{}#Key) [b](bookmole://note/{round})",
            before(note_gone)
        ),
    )
    .await;
    let by_rest = note(
        &lib.e,
        None,
        "Quotes",
        &format!(
            "[a]({}) [b]({}#^p-{})",
            uri(RefKind::Item, before(item_gone)),
            uri(RefKind::Note, note_gone),
            before(passage_gone),
        ),
    )
    .await;
    let keys_gone = r(5);
    let keys = s.ensure_ref(RefKind::Note, by_note).await.unwrap();
    fold(&lib.e, keys_gone, keys).await;
    let (egoism, loose) = (lib.n[EGOISM], lib.n[LOOSE]);
    for (scope, text, want) in [
        (
            Scope::Notes,
            "links-to:(title:casaubon)".to_string(),
            vec![egoism, by_note, by_rest],
        ),
        (
            Scope::Notes,
            "links-to:casaubon".into(),
            vec![egoism, by_note, by_rest],
        ),
        (Scope::Notes, "links-to:casaubon#key".into(), vec![by_note]),
        (
            Scope::Notes,
            format!("links-to:{casaubon}"),
            vec![egoism, by_note, by_rest],
        ),
        // The name of a row folded away names the row kept, and so every link to it.
        (
            Scope::Notes,
            format!("links-to:{}", uri(RefKind::Note, note_gone)),
            vec![egoism, by_note, by_rest],
        ),
        (
            Scope::Notes,
            format!("links-to:{PASSAGE_TWO}"),
            vec![loose, by_rest],
        ),
        (
            Scope::Notes,
            format!("links-to:{ITEM_ONE}"),
            vec![loose, by_rest],
        ),
        (Scope::Notes, format!("links-to:{round}"), vec![by_note]),
        (
            Scope::Notes,
            "links-from:keys".into(),
            vec![lib.n[CASAUBON]],
        ),
        (
            Scope::Notes,
            "links-from:quotes".into(),
            vec![lib.n[CASAUBON]],
        ),
        (Scope::Passages, "links-from:quotes".into(), vec![2]),
        (Scope::Items, "links-from:quotes".into(), vec![1]),
        (
            Scope::Notes,
            format!("links-from:{keys_gone}"),
            vec![lib.n[CASAUBON]],
        ),
    ] {
        let mut want = want;
        want.sort_unstable();
        assert_eq!(lib.found(scope, &text).await, want, "{scope}: {text}");
    }

    // `Loose ends` is linked to by a folded name only.
    let loose_ref = s.ensure_ref(RefKind::Note, loose).await.unwrap();
    let gone = r(6);
    note(
        &lib.e,
        None,
        "Threads",
        &format!("[a](bookmole://note/{gone})"),
    )
    .await;
    let backlinks = lib.found(Scope::Notes, "has:backlinks").await;
    assert!(!backlinks.contains(&loose));
    fold(&lib.e, gone, loose_ref).await;
    let backlinks = lib.found(Scope::Notes, "has:backlinks").await;
    assert!(backlinks.contains(&loose));
}

/// `bookmole://note/<note>#^p-<passage>` is a link to the passage, and reaches the note too.
#[tokio::test]
async fn a_passage_in_a_note_uri_is_found_as_the_passage_and_the_note() {
    use crate::refs::{EntityUri, Ref, RefKind};
    let lib = library().await;
    let casaubon = lib
        .e
        .storage()
        .ensure_ref(RefKind::Note, lib.n[CASAUBON])
        .await
        .unwrap();
    let passage = Ref::parse(PASSAGE_TWO).unwrap();
    let uri = |k, r| EntityUri::new(k, r).to_string();
    let quotes = note(
        &lib.e,
        None,
        "Quotes",
        &format!(
            "[growing good]({}#^p-{passage})",
            uri(RefKind::Note, casaubon)
        ),
    )
    .await;
    for (scope, text, want) in [
        (
            Scope::Notes,
            format!("links-to:{passage}"),
            vec![lib.n[LOOSE], quotes],
        ),
        (
            Scope::Notes,
            format!("links-to:{casaubon}#^p-{passage}"),
            vec![quotes],
        ),
        (Scope::Notes, "links-to:Casaubon".to_string(), {
            let mut v = vec![lib.n[EGOISM], quotes];
            v.sort_unstable();
            v
        }),
        (
            Scope::Notes,
            "links-from:Quotes".to_string(),
            vec![lib.n[CASAUBON]],
        ),
        (Scope::Passages, "links-from:Quotes".to_string(), vec![2]),
    ] {
        assert_eq!(lib.found(scope, &text).await, want, "{text}");
    }
}

/// `ref:` finds what a reference names in every scope, bare or as a URI of that scope's kind,
/// and `item:<ref>` names an item by reference; a reference naming nothing finds nothing.
#[tokio::test]
async fn a_reference_finds_what_it_names() {
    use crate::refs::{EntityUri, Ref, RefKind};
    let lib = library().await;
    let s = lib.e.storage();
    let item = s.ensure_ref(RefKind::Item, 1).await.unwrap();
    let passage = s.ensure_ref(RefKind::Passage, 2).await.unwrap();
    let note = s.ensure_ref(RefKind::Note, lib.n[0]).await.unwrap();
    let uri = |k, r| EntityUri::new(k, r).to_string();
    let nowhere = Ref([0; 16]).to_string();

    assert_eq!(lib.found(Scope::Items, &format!("ref:{item}")).await, [1]);
    assert_eq!(
        lib.found(Scope::Items, &format!("ref:{}", uri(RefKind::Item, item)))
            .await,
        [1]
    );
    assert_eq!(
        lib.found(Scope::Passages, &format!("ref:{passage}")).await,
        [2]
    );
    assert_eq!(
        lib.found(Scope::Notes, &format!("ref:{}", uri(RefKind::Note, note)))
            .await,
        [lib.n[0]]
    );
    assert!(
        lib.found(Scope::Items, &format!("ref:{nowhere}"))
            .await
            .is_empty()
    );
    // A reference to a passage is not one to an item.
    assert!(
        lib.found(Scope::Items, &format!("ref:{passage}"))
            .await
            .is_empty()
    );

    assert_eq!(
        lib.found(Scope::Passages, &format!("item:{item}")).await,
        [1, 2, 6]
    );
    assert_eq!(
        lib.found(
            Scope::Passages,
            &format!("item:{} colour:yellow", uri(RefKind::Item, item))
        )
        .await,
        [1]
    );
    // Notes about Middlemarch: "On egoism".
    assert_eq!(
        lib.found(Scope::Notes, &format!("item:{item}")).await,
        [lib.n[0]]
    );

    // References to rows folded away, two folds deep, find the row kept.
    let (gone, gone_before) = (Ref([1; 16]).to_string(), Ref([2; 16]).to_string());
    sqlx::query(
        "INSERT INTO folded_refs (ref, into_ref, created_at) VALUES (?1, ?2, 0), (?3, ?1, 0)",
    )
    .bind(&gone)
    .bind(item.to_string())
    .bind(&gone_before)
    .execute(s.pool())
    .await
    .unwrap();
    assert_eq!(
        lib.found(Scope::Items, &format!("ref:{gone_before}")).await,
        [1]
    );
    assert_eq!(
        lib.found(Scope::Passages, &format!("item:{gone}")).await,
        [1, 2, 6]
    );

    for (scope, text) in [
        (Scope::Items, "ref:middlemarch".to_string()),
        (
            Scope::Items,
            format!("ref:{}", uri(RefKind::Passage, passage)),
        ),
        (Scope::Passages, "item:middlemarch".to_string()),
        (Scope::Notes, format!("item:{}", uri(RefKind::Note, note))),
    ] {
        assert!(
            matches!(
                lib.refused(scope, &text).await,
                QueryErrorKind::BadValue { .. }
            ),
            "{text}"
        );
    }
}

#[tokio::test]
async fn an_unknown_field_is_an_error_naming_it_never_an_empty_answer() {
    let lib = library().await;
    let e = lib
        .e
        .query(&request(Scope::Items, "kind:paper colur:red"))
        .await;
    let Err(EngineError::Query(q)) = e else {
        panic!("{e:?}")
    };
    assert_eq!(
        q.kind,
        QueryErrorKind::UnknownField {
            field: "colur".into()
        }
    );
    assert_eq!(q.span, Some(super::Span::new(11, 16)));
    assert_eq!(
        EngineError::Query(q).to_string(),
        "there is no field `colur`"
    );
    assert!(matches!(
        lib.refused(Scope::Items, "colour:red").await,
        QueryErrorKind::WrongScope { .. }
    ));
    assert!(matches!(
        lib.refused(Scope::Items, "year:1880..1850").await,
        QueryErrorKind::InvertedRange { .. }
    ));
    assert!(matches!(
        lib.refused(Scope::Notes, "created:2025..2024").await,
        QueryErrorKind::InvertedRange { .. }
    ));
}

#[tokio::test]
async fn hostile_values_are_bound_as_text() {
    let lib = library().await;
    let cases: &[(Scope, &str, &[i64])] = &[
        (Scope::Items, r#"title:"100%""#, &[7]),
        (Scope::Items, "title:_", &[7]),
        (Scope::Items, "title:%", &[7]),
        (Scope::Items, r#"title:"'; DROP TABLE books; --""#, &[]),
        (Scope::Items, r#"author:"\"""#, &[]),
        (Scope::Items, "tag:%", &[]),
        (Scope::Items, "list:_", &[]),
        (Scope::Items, "NEAR", &[]),
        (Scope::Items, r#""100% pure""#, &[7]),
        (Scope::Passages, r#""100%""#, &[6]),
        (Scope::Passages, "of_it", &[6]),
        (Scope::Passages, "NEAR OR AND", &[]),
        (Scope::Passages, r#""NEAR(moral stupidity)""#, &[]),
        (Scope::Passages, "*", &[1, 2, 3, 5, 6]),
        (Scope::Passages, "colour:'", &[]),
        (Scope::Notes, r#""Dorothéa ʕ•ᴥ•ʔ 中文""#, &[]),
        (Scope::Notes, "key*", &[CASAUBON as i64]),
        (Scope::Notes, r#"links-to:"%""#, &[]),
        (Scope::Notes, "title:\"'\"", &[]),
    ];
    check(&lib, cases).await;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM books")
        .fetch_one(lib.e.storage().pool())
        .await
        .unwrap();
    assert_eq!(count, 7);
}

#[tokio::test]
async fn relevance_is_the_default_order_with_free_text_and_none_without() {
    let lib = library().await;
    let page = lib
        .e
        .query(&request(Scope::Passages, "the OR world"))
        .await
        .unwrap();
    assert_eq!(page.sort, QuerySort::Relevance);
    assert_eq!(ids(&page)[0], 2, "the passage holding both words first");
    let page = lib
        .e
        .query(&request(Scope::Passages, "page:.."))
        .await
        .unwrap();
    assert_eq!(page.sort, QuerySort::Marked);
    assert_eq!(ids(&page), vec![5, 3, 2, 1], "most recently marked first");
    let mut r = request(Scope::Passages, "-grief");
    r.sort = Some(QuerySort::Relevance);
    let page = lib.e.query(&r).await.unwrap();
    assert_eq!(page.sort, QuerySort::Marked, "nothing to rank by");
    let mut r = request(Scope::Notes, "");
    r.sort = Some(QuerySort::Marked);
    assert!(matches!(
        lib.e.query(&r).await,
        Err(EngineError::Query(q)) if matches!(q.kind, QueryErrorKind::BadSort { .. })
    ));
}

#[tokio::test]
async fn a_query_built_as_a_tree_runs_as_its_text_does() {
    let lib = library().await;
    let tree = super::parse(Scope::Items, "author:eliot -kind:book").unwrap();
    let mut r = request(Scope::Items, "");
    r.input = QueryInput::Ast(tree.without_spans());
    let page = lib.e.query(&r).await.unwrap();
    assert_eq!(page.canonical, "author:eliot -kind:book");
    assert_eq!(ids(&page), vec![5]);
}

#[tokio::test]
async fn the_request_is_checked_before_it_runs() {
    let lib = library().await;
    for (change, kind) in [
        (
            (|r: &mut QueryRequest| r.limit = 0) as fn(&mut QueryRequest),
            "limit",
        ),
        (
            |r: &mut QueryRequest| r.limit = super::MAX_LIMIT + 1,
            "limit",
        ),
        (|r: &mut QueryRequest| r.today = "4 Dec".into(), "today"),
        (
            |r: &mut QueryRequest| r.utc_offset_minutes = 19 * 60,
            "offset",
        ),
        (|r: &mut QueryRequest| r.cursor = Some("x".into()), "cursor"),
    ] {
        let mut r = request(Scope::Items, "");
        change(&mut r);
        let Err(EngineError::Query(q)) = lib.e.query(&r).await else {
            panic!("{kind} was not refused")
        };
        assert!(q.span.is_none(), "{kind}");
    }
}

#[tokio::test]
async fn the_day_is_the_readers() {
    let lib = library().await;
    let marked = async |day: &str, minutes: i32| {
        let mut r = request(Scope::Passages, &format!("marked:{day}"));
        r.utc_offset_minutes = minutes;
        ids(&lib.e.query(&r).await.unwrap())
    };
    // Passage 1 is stamped 10:00 on 1 February 2024 by the reader's own device: that day wherever
    // the reader is.
    for minutes in [-11 * 60, 0, 14 * 60] {
        assert_eq!(marked("2024-02-01", minutes).await, [1], "{minutes}");
        assert!(marked("2024-01-31", minutes).await.is_empty(), "{minutes}");
        assert!(marked("2024-02-02", minutes).await.is_empty(), "{minutes}");
    }
    // Passage 2 has no stamp and was stored at midnight UTC as 4 March 2024 began: still 3 March
    // west of there.
    for (minutes, day) in [
        (-60, "2024-03-03"),
        (0, "2024-03-04"),
        (14 * 60, "2024-03-04"),
    ] {
        assert_eq!(marked(day, minutes).await, [2], "{minutes}");
    }
}

/// Which stamps are the reader's wall clock and which are instants: what KOReader and the Kindle
/// write has no zone, what the other importers store is UTC, and a zone in the text settles it.
#[tokio::test]
async fn a_stamp_is_the_wall_clock_only_where_its_source_wrote_no_zone() {
    let (_tmp, e) = engine().await;
    exec(
        &e,
        "INSERT INTO books (id, title, kind, created_at, last_modified)
         VALUES (1, 'Middlemarch', 'book', 0, 0)",
    )
    .await;
    // All near the turn of 9 March 2024; stored a year later, so the stamp is what dates them.
    let early = "2024-03-09 01:30:00";
    let late = "2024-03-09 22:30:00";
    let rows: [(i64, &str, String); 17] = [
        (1, "'koreader'", early.into()),
        (2, "'koreader'", late.into()),
        (3, "'kindle'", early.into()),
        (4, "'kindle'", late.into()),
        (5, "NULL", early.into()),
        (6, "NULL", late.into()),
        (7, "'apple_books'", early.into()),
        (8, "'apple_books'", late.into()),
        (9, "'preview'", early.into()),
        (10, "'preview'", late.into()),
        (11, "'zotero'", early.into()),
        (12, "'zotero'", late.into()),
        (13, "'user'", format!("{early}.123456789")),
        (14, "'user'", format!("{late}.123456789")),
        (15, "'koreader'", "2024-03-09T01:30:00Z".into()),
        (16, "'koreader'", "2024-03-09T23:30:00+01:00".into()),
        (17, "'koreader'", "2024-03-09".into()),
    ];
    for (id, origin, stamp) in &rows {
        exec(
            &e,
            &format!(
                "INSERT INTO highlights (id, book_id, text, origin, source, ko_datetime,
                                         identity_hash, created_at)
                 VALUES ({id}, 1, 'passage {id}', {origin}, 'koreader', '{stamp}', 'h{id}', {})",
                at("2025-03-09", 12)
            ),
        )
        .await;
    }
    let marked = async |text: &str, minutes: i32| {
        let mut r = request(Scope::Passages, text);
        r.utc_offset_minutes = minutes;
        let mut found = ids(&e.query(&r).await.unwrap());
        found.sort_unstable();
        found
    };
    let all: Vec<i64> = (1..=17).collect();
    let wall = [1, 2, 3, 4, 5, 6, 17];
    let (early, late) = ([7, 9, 11, 13, 15], [8, 10, 12, 14, 16]);
    let with = |more: &[i64]| {
        let mut v = [&wall[..], more].concat();
        v.sort_unstable();
        v
    };
    assert_eq!(marked("marked:2024-03-09", 0).await, all);
    // Three hours west, half past one in UTC is the evening before; three hours east, half past
    // ten in the evening is the morning after.
    assert_eq!(marked("marked:2024-03-09", -180).await, with(&late));
    assert_eq!(marked("marked:2024-03-08", -180).await, early);
    assert_eq!(marked("marked:2024-03-09", 180).await, with(&early));
    assert_eq!(marked("marked:2024-03-10", 180).await, late);
    assert_eq!(marked("marked:<2024-03-09", -180).await, early);
    assert_eq!(marked("marked:>=2024-03-09", -180).await, with(&late));
    assert_eq!(marked("marked:>2024-03-09", 180).await, late);
    assert_eq!(marked("marked:..2024-03-09", 180).await, with(&early));
    assert_eq!(marked("marked:..", 180).await, all);
    assert_eq!(marked("-marked:2024-03-09", 180).await, late);
}

/// Every page of `scope` under `sort`, `limit` at a time, joined.
async fn paged(e: &Engine, scope: Scope, text: &str, sort: QuerySort, limit: i64) -> Vec<i64> {
    let mut all = Vec::new();
    let mut cursor = None;
    for _ in 0..1000 {
        let mut r = request(scope, text);
        r.sort = Some(sort);
        r.limit = limit;
        r.cursor = cursor;
        let page = e.query(&r).await.unwrap_or_else(|e| panic!("{text}: {e}"));
        assert!(page.rows.len() as i64 <= limit);
        all.extend(ids(&page));
        cursor = page.next;
        if cursor.is_none() {
            return all;
        }
    }
    panic!("paging never ended");
}

#[tokio::test]
async fn pages_partition_every_sort_of_every_scope() {
    let (_tmp, e) = engine().await;
    // Ties everywhere: three values of each key, so most rows tie with others on every key but
    // the id.
    exec(
        &e,
        "WITH RECURSIVE i(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM i WHERE n < 60)
         INSERT INTO books (id, title, sort_title, sort_author, authors, publish_year,
                            first_published, page_count, kind, created_at, last_modified)
         SELECT n, 'Book ' || (n % 3), CASE WHEN n % 4 = 0 THEN NULL ELSE 'Book ' || (n % 3) END,
                CASE WHEN n % 5 = 0 THEN NULL ELSE 'k' || (n % 3) END,
                '[\"George Eliot\"]', CASE WHEN n % 7 = 0 THEN NULL ELSE 1870 + n % 3 END,
                NULL, CASE WHEN n % 6 = 0 THEN NULL ELSE 300 END, 'book', 0, 1000 + n % 3
           FROM i",
    )
    .await;
    exec(
        &e,
        "WITH RECURSIVE i(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM i WHERE n < 40)
         INSERT INTO readings (book_id, status, current_page, created_at, last_modified)
         SELECT n, 'reading', CASE WHEN n % 3 = 0 THEN NULL ELSE 10 * (n % 4) END, 0, 0 FROM i",
    )
    .await;
    exec(
        &e,
        "WITH RECURSIVE i(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM i WHERE n < 150)
         INSERT INTO highlights (book_id, text, page, ko_datetime, identity_hash, created_at)
         SELECT 1 + n % 60, 'grief ' || CASE WHEN n % 2 = 0 THEN 'and grief' ELSE 'alone' END,
                CASE WHEN n % 5 = 0 THEN NULL ELSE n % 4 END,
                CASE WHEN n % 3 = 0 THEN '2024-01-0' || (1 + n % 2) || ' 10:00:00' END,
                'p' || n, 1700000000 + n % 4
           FROM i",
    )
    .await;
    for i in 0..30 {
        let id = note(
            &e,
            None,
            &format!("Note {}", i % 3),
            &format!("grief {}", "grief ".repeat(i % 3)),
        )
        .await;
        exec(
            &e,
            &format!(
                "UPDATE notes SET created_at = {}, last_modified = {} WHERE id = {id}",
                1000 + i % 2,
                2000 + i % 3
            ),
        )
        .await;
    }
    for (scope, texts) in [
        (Scope::Items, ["", "book", r#""book 1" OR kind:book"#]),
        (Scope::Passages, ["", "grief", r#""and grief" OR page:.."#]),
        (
            Scope::Notes,
            ["", "grief", r#""grief grief" OR title:note"#],
        ),
    ] {
        for text in texts {
            for sort in QuerySort::of(scope) {
                let whole = paged(&e, scope, text, *sort, super::MAX_LIMIT).await;
                assert!(!whole.is_empty(), "{scope} {text:?} finds something");
                for limit in [1, 4, 7] {
                    let pages = paged(&e, scope, text, *sort, limit).await;
                    assert_eq!(pages, whole, "{scope} {text:?} {sort:?} by {limit}");
                }
                let distinct: HashSet<i64> = whole.iter().copied().collect();
                assert_eq!(
                    distinct.len(),
                    whole.len(),
                    "{scope} {sort:?}: no row twice"
                );
            }
        }
    }
}

/// Items by progress and notes by relevance, one row to a page: each row once, in the order one
/// page of them all has. Every ratio is held by two items, and most have no short decimal.
#[tokio::test]
async fn a_page_of_one_row_neither_repeats_nor_skips_a_row_on_a_real_key() {
    let (_tmp, e) = engine().await;
    let mut id = 0;
    for q in [3, 7, 11, 13, 15, 17, 19, 21, 23, 29] {
        for p in 1..q {
            for times in [1, 2] {
                id += 1;
                exec(
                    &e,
                    &format!(
                        "INSERT INTO books (id, title, page_count, kind, created_at, last_modified)
                         VALUES ({id}, 'Middlemarch', {}, 'book', 0, 0)",
                        q * times
                    ),
                )
                .await;
                exec(
                    &e,
                    &format!(
                        "INSERT INTO readings (book_id, status, current_page, created_at,
                                               last_modified)
                         VALUES ({id}, 'reading', {}, 0, 0)",
                        p * times
                    ),
                )
                .await;
            }
        }
    }
    for i in 0..40 {
        let body = format!("{} {}", "grief ".repeat(1 + i % 7), "duty ".repeat(i));
        note(&e, None, &format!("Note {i}"), &body).await;
    }
    for (scope, text, sort) in [
        (Scope::Items, "", QuerySort::Progress),
        (Scope::Notes, "grief", QuerySort::Relevance),
    ] {
        let whole = paged(&e, scope, text, sort, super::MAX_LIMIT).await;
        assert!(whole.len() >= 40);
        assert_eq!(paged(&e, scope, text, sort, 1).await, whole, "{scope}");
    }
}

#[tokio::test]
async fn a_cursor_from_another_query_is_refused() {
    let lib = library().await;
    let mut r = request(Scope::Items, "author:eliot");
    r.limit = 1;
    let next = lib.e.query(&r).await.unwrap().next.unwrap();
    let mut other = request(Scope::Items, "author:shelley");
    other.cursor = Some(next.clone());
    assert!(matches!(
        lib.e.query(&other).await,
        Err(EngineError::Query(q)) if q.kind == QueryErrorKind::BadCursor
    ));
    let mut same = request(Scope::Items, "  authors:eliot ");
    same.cursor = Some(next);
    same.limit = 1;
    assert!(
        lib.e.query(&same).await.is_ok(),
        "the same query typed differently pages on"
    );
}

/// A term built from parts, as a client sends one: field and value as given.
fn built_term(field: &str, value: super::Value) -> super::Node {
    super::Node::new(super::NodeKind::Term(super::Term {
        field: field.into(),
        value,
        field_span: super::Span::default(),
        value_span: super::Span::default(),
    }))
}

fn built(root: super::Node) -> super::Query {
    super::Query { root: Some(root) }
}

async fn run_tree(lib: &Lib, scope: Scope, q: super::Query) -> Result<QueryPage, QueryErrorKind> {
    let mut r = request(scope, "");
    r.input = QueryInput::Ast(q);
    lib.e.query(&r).await.map_err(|e| match e {
        EngineError::Query(q) => {
            assert_eq!(q.span, None, "a built query has no text to point into");
            q.kind
        }
        other => panic!("{other}"),
    })
}

#[tokio::test]
async fn a_built_query_is_checked_as_strictly_as_text() {
    use super::{NodeKind, Value};
    let lib = library().await;
    let text = |s: &str| Value::Text(s.into());

    for field in [
        "kind:paper OR title",
        "title)",
        "",
        "title ",
        "-title",
        "colur",
    ] {
        let q = built(built_term(field, text("gammaword")));
        assert_eq!(
            run_tree(&lib, Scope::Items, q).await.unwrap_err(),
            QueryErrorKind::UnknownField {
                field: field.into()
            },
            "{field:?}"
        );
    }
    assert!(matches!(
        run_tree(&lib, Scope::Items, built(built_term("colour", text("red")))).await,
        Err(QueryErrorKind::WrongScope { .. })
    ));
    let page = run_tree(
        &lib,
        Scope::Items,
        built(built_term("Authors", text("eliot"))),
    )
    .await
    .unwrap();
    assert_eq!(page.canonical, "author:eliot");

    for empty in [NodeKind::And(vec![]), NodeKind::Or(vec![])] {
        let q = built(super::Node::new(empty));
        assert_eq!(
            run_tree(&lib, Scope::Items, q).await.unwrap_err(),
            QueryErrorKind::EmptyNode
        );
    }
    for word in [
        "a OR b",
        "OR",
        "-moral",
        "two words",
        "kind:paper",
        "(x",
        "\"x",
    ] {
        let q = built(super::Node::new(NodeKind::Word(word.into())));
        assert_eq!(
            run_tree(&lib, Scope::Passages, q).await.unwrap_err(),
            QueryErrorKind::NotAWord { word: word.into() },
            "{word:?}"
        );
    }
    assert!(matches!(
        run_tree(&lib, Scope::Items, built(built_term("year", text("soon")))).await,
        Err(QueryErrorKind::BadValue { .. })
    ));
    let sub = Value::Query(Box::default());
    assert!(matches!(
        run_tree(&lib, Scope::Items, built(built_term("title", sub))).await,
        Err(QueryErrorKind::BadValue { .. })
    ));
    assert!(matches!(
        run_tree(
            &lib,
            Scope::Items,
            built(built_term("year", text("1880..1850")))
        )
        .await,
        Err(QueryErrorKind::InvertedRange { .. })
    ));
}

#[tokio::test]
async fn a_built_value_stays_one_value_whatever_it_holds() {
    use super::{NodeKind, Value};
    let lib = library().await;
    let hostile = [
        ") OR (",
        "gamma\") OR title:(\"",
        "\" OR \"",
        "a:b",
        "kind:paper",
        "\\",
        "\\\"",
        "(",
        ")",
        "OR",
        "-x",
        "x..y",
        "'; DROP TABLE books; --",
        "  spaced  ",
    ];
    for v in hostile {
        let and = built(super::Node::new(NodeKind::And(vec![
            built_term("title", Value::Text(v.into())),
            built_term("kind", Value::Text("book".into())),
        ])));
        let page = run_tree(&lib, Scope::Items, and.clone())
            .await
            .unwrap_or_else(|e| panic!("{v:?}: {e}"));
        assert!(ids(&page).is_empty(), "{v:?} found {:?}", ids(&page));
        let read_back = super::parse(Scope::Items, &page.canonical)
            .unwrap_or_else(|e| panic!("{v:?} printed as {}: {e}", page.canonical));
        assert_eq!(
            read_back.without_spans(),
            super::check_tree(Scope::Items, &and).unwrap().query,
            "{v:?} printed as {}",
            page.canonical
        );
        let phrase = built(super::Node::new(NodeKind::Phrase(v.into())));
        let page = run_tree(&lib, Scope::Notes, phrase.clone()).await.unwrap();
        assert_eq!(
            super::parse(Scope::Notes, &page.canonical)
                .unwrap()
                .without_spans(),
            super::check_tree(Scope::Notes, &phrase).unwrap().query,
            "{v:?}"
        );
    }
}

/// Every way to nest, as deep as it goes, with each kind of term as often as it may stand, side by
/// side and shared out over the levels; and whether so few of them must run.
fn queries_at_the_limits() -> Vec<(Scope, String, bool)> {
    use super::{MAX_DEPTH, MAX_TERMS};
    let items = [
        "mill",
        "author:eliot",
        "state:reading",
        "citekey:eliot1871",
        "ref:11111111111111111111111111",
        "part-of:11111111111111111111111111",
        "links-from:\"On egoism\"",
    ];
    let passages = [
        "good",
        "marked:2024-03-04",
        "item:11111111111111111111111111",
        "links-from:\"Loose ends\"",
    ];
    let notes = [
        "dorothea",
        "links-to:\"Casaubon#Key\"",
        "links-to:22222222222222222222222222",
        "links-to:(title:casaubon)",
        "links-from:\"Loose ends\"",
        "has:backlinks",
    ];
    // "both": a list of all in a list of any, two lists deep with no parenthesis.
    let joined = |term: &str, n: usize, joiner: &str| match joiner {
        "both" => format!(
            "{} {}",
            vec![term; n.div_ceil(2)].join(" OR "),
            vec![term; n / 2].join(" ")
        ),
        _ => vec![term; n].join(joiner),
    };
    let mut texts = Vec::new();
    for (scope, terms, opens) in [
        (
            Scope::Items,
            &items[..],
            &[
                "(",
                "-",
                "-(",
                "part-of:(",
                "has-part:(",
                "-part-of:(",
                "passage:(item:(",
                "note:(item:(",
                "links-from:(item:(",
            ][..],
        ),
        (
            Scope::Passages,
            &passages[..],
            &[
                "(",
                "-(",
                "item:(passage:(",
                "cited-by:(cites:(",
                "links-from:(cites:(",
            ][..],
        ),
        (
            Scope::Notes,
            &notes[..],
            &[
                "(-",
                "links-to:(",
                "links-from:(",
                "-links-to:(",
                "cites:(cited-by:(",
            ][..],
        ),
    ] {
        for term in terms {
            // `links-to:(..)` is two terms.
            let most = MAX_TERMS / if term.contains('(') { 2 } else { 1 };
            for joiner in [" ", " OR ", "both"] {
                for n in [most, most / 4, 8] {
                    texts.push((scope, joined(term, n, joiner), n == 8));
                }
                for open in opens {
                    let levels = open.matches('(').count()
                        + usize::from(open.starts_with('-') || open.ends_with('-'));
                    let n = (MAX_DEPTH - usize::from(term.contains('('))) / levels;
                    let close = ")".repeat(open.matches('(').count() * n);
                    for each in [1, (most - MAX_DEPTH) / (n + 1)] {
                        if open.ends_with('-') && each > 1 {
                            continue;
                        }
                        let some = joined(term, each, joiner);
                        let around = if open.ends_with('-') {
                            open.repeat(n)
                        } else {
                            format!(
                                "{some}{}{open}",
                                if joiner == "both" { " " } else { joiner }
                            )
                            .repeat(n)
                        };
                        texts.push((scope, format!("{around}{some}{close}"), false));
                    }
                }
            }
        }
    }
    texts
}

/// Whatever the limits accept, SQLite runs.
#[tokio::test]
async fn a_query_within_the_limits_runs() {
    let lib = library().await;
    let texts = queries_at_the_limits();
    let mut ran = 0;
    for (scope, text, must_run) in &texts {
        let mut r = request(*scope, text);
        r.utc_offset_minutes = 60;
        r.limit = 5;
        let started = std::time::Instant::now();
        let shown: String = text.chars().take(90).collect();
        let checked = super::check(*scope, text).map_err(|e| e.kind);
        match lib.e.query(&r).await {
            Ok(_) => ran += 1,
            Err(error) => {
                assert_eq!(
                    checked.as_ref().err(),
                    Some(&QueryErrorKind::TooManyTerms),
                    "{scope}: {shown}: {error}"
                );
                assert!(!must_run, "{scope}: {shown}: {error}");
            }
        }
        let took = started.elapsed();
        assert!(took.as_secs() < 60, "{scope}: {shown}: {took:?}");
    }
    println!("{ran} of {} ran", texts.len());
    assert!(ran * 2 > texts.len(), "{ran} of {} ran", texts.len());
}

/// No value fails in SQLite, however long and whatever is in it: it is refused as a query or runs.
#[tokio::test]
async fn any_value_of_any_field_runs_or_is_refused_as_a_query() {
    let lib = library().await;
    let mut values = vec!["mill\0s".to_string(), "\0".into(), "a\0".into()];
    for c in ["a", "%", "a ", "\u{1f4d6}", "\\\""] {
        for bytes in [2_000, 4_096, 5_000, 60_000] {
            values.push(c.repeat(bytes / c.len()));
        }
    }
    for scope in Scope::ALL {
        let fields: Vec<String> = field_names(scope).iter().map(|f| format!("{f}:")).collect();
        for field in fields.iter().map(String::as_str).chain([""]) {
            for value in &values {
                let text = format!("{field}\"{value}\"");
                let shown: String = text.chars().take(40).collect();
                let checked = super::check(scope, &text);
                let ran = lib.e.query(&request(scope, &text)).await;
                assert_eq!(
                    ran.is_ok(),
                    checked.is_ok(),
                    "{scope}: {shown:?} of {}: {:?}",
                    value.len(),
                    ran.err().map(|e| e.to_string())
                );
            }
        }
    }
}

/// SQLite reads a `LIKE` pattern only up to a NUL, which would match the end of a title.
#[tokio::test]
async fn a_nul_never_cuts_a_value_short() {
    let lib = library().await;
    for text in ["title:\"march\0s\"", "author:\"eliot\0s\""] {
        let kind = lib.refused(Scope::Items, text).await;
        assert!(matches!(kind, QueryErrorKind::BadValue { .. }), "{kind:?}");
    }
    let found = async |text: &str| match lib.e.query(&request(Scope::Items, text)).await {
        Ok(page) => page.rows.len(),
        Err(e) => panic!("{e}"),
    };
    assert_eq!(found("\"mi\0\0\"").await, found("mi").await);
}

#[tokio::test]
async fn checking_text_finds_what_running_it_would_refuse() {
    let refused = |scope, text: &str| {
        super::check(scope, text)
            .map(|p| p.canonical)
            .expect_err(text)
    };
    let e = refused(Scope::Items, "kind:book year:1880..1850");
    assert_eq!(
        e.kind,
        QueryErrorKind::InvertedRange {
            field: "year".into()
        }
    );
    assert_eq!(e.span, Some(super::Span::new(15, 25)));
    let e = refused(Scope::Notes, "created:2025..2024-06");
    assert!(matches!(e.kind, QueryErrorKind::InvertedRange { .. }));
    assert_eq!(e.span, Some(super::Span::new(8, 21)));
    assert_eq!(
        e.to_string(),
        "the range given for `created` ends before it starts"
    );

    let e = refused(Scope::Items, "grief ref:middlemarch");
    assert!(matches!(e.kind, QueryErrorKind::BadValue { .. }));
    assert_eq!(e.span, Some(super::Span::new(10, 21)));
    assert_eq!(
        e.to_string(),
        "`ref:middlemarch` does not work: ref takes a reference"
    );
    let e = refused(Scope::Passages, "item:middlemarch");
    assert_eq!(
        e.to_string(),
        "`item:middlemarch` does not work: item takes an items query in parentheses, or a \
         reference"
    );
    assert!(matches!(
        refused(Scope::Notes, "links-from:Nowhere#Heading").kind,
        QueryErrorKind::BadValue { .. }
    ));

    let e = refused(Scope::Items, "added:9999");
    assert!(matches!(e.kind, QueryErrorKind::BadValue { .. }));
    assert_eq!(e.span, Some(super::Span::new(6, 10)));
    assert!(matches!(
        refused(Scope::Passages, "marked:>9999-12").kind,
        QueryErrorKind::BadValue { .. }
    ));
    assert!(matches!(
        refused(Scope::Items, "added:1001y").kind,
        QueryErrorKind::BadValue { .. }
    ));

    assert!(super::check(Scope::Items, "added:1000y").is_ok());
    assert!(
        super::check(Scope::Items, "added:2030..7d").is_ok(),
        "a relative day is placed only when the query runs"
    );
    let lib = library().await;
    assert!(matches!(
        lib.refused(Scope::Items, "added:2030..7d").await,
        QueryErrorKind::InvertedRange { .. }
    ));
}

#[tokio::test]
async fn sub_queries_leave_out_removed_items_as_the_top_level_does() {
    let lib = library().await;
    lib.e.cite(lib.n[LOOSE], 4).await.unwrap();
    // Written before the item was removed: a removed item takes no new notes.
    let mill = note(&lib.e, Some(2), "On the mill", "Maggie and the river.").await;
    exec(
        &lib.e,
        &format!("UPDATE notes SET book_id = 4 WHERE id = {mill}"),
    )
    .await;

    assert_eq!(
        lib.found(Scope::Notes, "cites:(colour:yellow)").await,
        lib.notes(&[EGOISM])
    );
    assert_eq!(
        lib.found(Scope::Notes, "cites:()").await,
        lib.notes(&[EGOISM, VOCATION])
    );
    assert_eq!(
        lib.found(Scope::Notes, "cites:(item:(removed:..))").await,
        lib.notes(&[LOOSE])
    );
    assert_eq!(
        lib.found(Scope::Notes, "cites:(colour:yellow OR item:(removed:..))")
            .await,
        lib.notes(&[EGOISM, LOOSE])
    );
    assert_eq!(
        lib.found(Scope::Items, "passage:(river)").await,
        Vec::<i64>::new()
    );
    assert_eq!(lib.found(Scope::Passages, "river").await, Vec::<i64>::new());
    assert_eq!(
        lib.found(Scope::Passages, "river item:(removed:..)").await,
        vec![4]
    );

    for (text, want) in [
        ("removed:.. has:passages", vec![4]),
        ("removed:.. passage:()", vec![4]),
        ("passage:(colour:yellow) removed:..", vec![4]),
        ("removed:.. passage:(river)", vec![4]),
        ("removed:.. -has:passages", vec![]),
        ("removed:.. -passage:()", vec![]),
        ("has:passages", vec![1, 2, 3]),
        ("passage:()", vec![1, 2, 3]),
    ] {
        assert_eq!(lib.found(Scope::Items, text).await, want, "{text}");
    }

    assert_eq!(
        lib.found(Scope::Notes, "item:(mill)").await,
        Vec::<i64>::new()
    );
    assert_eq!(
        lib.found(Scope::Notes, "item:(mill removed:..)").await,
        vec![mill]
    );
    assert!(
        lib.found(Scope::Notes, "maggie").await.contains(&mill),
        "a note about a removed item is still a note"
    );
}
