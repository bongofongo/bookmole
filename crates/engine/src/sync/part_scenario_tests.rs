//! Parts and wholes on two or three devices whose changes cross in every order: ties said by the
//! reader and by providers, taken back, folded, removed, and said again.

use fongo_sync_sqlite::Replica;
use fongo_sync_sqlite::core::Change;

use super::{receive, settle_clashes};
use crate::book::Book;
use crate::storage::{Source, Storage};

type Dev = (Replica, Storage);

async fn dev() -> Dev {
    let s = Storage::open("sqlite::memory:").await.unwrap();
    let r = super::replica().unwrap();
    r.install(&mut s.pool().acquire().await.unwrap())
        .await
        .unwrap();
    (r, s)
}

/// A device on a build from before ties travelled: its registry does not declare them.
async fn older_dev() -> Dev {
    let s = Storage::open("sqlite::memory:").await.unwrap();
    let collections = super::registry()
        .unwrap()
        .collections()
        .iter()
        .filter(|c| c.name != "item_relations")
        .cloned()
        .collect();
    let mut conn = s.pool().acquire().await.unwrap();
    let r = super::replica_of_columns(&mut conn, collections).await;
    r.install(&mut conn).await.unwrap();
    drop(conn);
    (r, s)
}

async fn updated(d: Dev) -> Dev {
    let r = super::replica().unwrap();
    r.install(&mut d.1.pool().acquire().await.unwrap())
        .await
        .unwrap();
    (r, d.1)
}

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

async fn item_isbn(s: &Storage, title: &str, isbn: &str) -> i64 {
    s.upsert_book(
        &Book {
            title: Some(title.into()),
            isbn_13: Some(isbn.into()),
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
        .unwrap_or_else(|e| panic!("{title}: {e}"))
}

async fn title_of(s: &Storage, id: i64) -> String {
    sqlx::query_scalar("SELECT title FROM books WHERE id = ?")
        .bind(id)
        .fetch_one(s.pool())
        .await
        .unwrap()
}

/// A stored row: part, relation, whole, position, locator, source. An end with no book shows as
/// `?` and its id.
type Tie = (String, String, String, Option<i64>, Option<String>, String);

async fn raw(s: &Storage) -> Vec<Tie> {
    sqlx::query_as(
        "SELECT COALESCE(p.title, '?' || r.book_id), r.relation,
                COALESCE(w.title, '?' || r.other_id), r.position, r.locator, r.source
           FROM item_relations r
           LEFT JOIN books p ON p.id = r.book_id
           LEFT JOIN books w ON w.id = r.other_id
          ORDER BY 1, 2, 3, 6, 4, 5, p.isbn_13",
    )
    .fetch_all(s.pool())
    .await
    .unwrap()
}

async fn titles(s: &Storage) -> Vec<(String, bool)> {
    sqlx::query_as("SELECT title, removed_at IS NOT NULL FROM books ORDER BY 1, 2")
        .fetch_all(s.pool())
        .await
        .unwrap()
}

async fn take(d: &Dev) -> Vec<Change> {
    let mut conn = d.1.pool().acquire().await.unwrap();
    d.0.collect(&mut conn).await.unwrap();
    let out = d.0.outbox(&mut conn, 1_000_000).await.unwrap();
    d.0.acknowledge(&mut conn, out.through).await.unwrap();
    out.changes
}

async fn give(d: &Dev, changes: &[Change]) {
    receive(&d.1, &d.0, changes).await.unwrap();
    let settled = settle_clashes(&d.1, &d.0).await.unwrap();
    assert!(
        settled.applied.held.is_empty(),
        "held {:?}",
        settled.applied.held
    );
}

/// Every device sends to every other until none has anything to send.
async fn mesh(devs: &[&Dev]) {
    for _ in 0..12 {
        let mut any = false;
        for (i, from) in devs.iter().enumerate() {
            let changes = take(from).await;
            if changes.is_empty() {
                continue;
            }
            any = true;
            for (j, to) in devs.iter().enumerate() {
                if i != j {
                    give(to, &changes).await;
                }
            }
        }
        if !any {
            return;
        }
    }
    panic!("the devices kept sending changes");
}

/// The rows every device holds, which must be one list; nothing waits, is held or dangles.
async fn same(devs: &[&Dev]) -> Vec<Tie> {
    let first = raw(&devs[0].1).await;
    let books = titles(&devs[0].1).await;
    for (i, d) in devs.iter().enumerate().skip(1) {
        assert_eq!(raw(&d.1).await, first, "device {i}'s ties differ");
        assert_eq!(titles(&d.1).await, books, "device {i}'s books differ");
    }
    for d in devs {
        let mut conn = d.1.pool().acquire().await.unwrap();
        let r = d.0.apply(&mut conn, &[]).await.unwrap();
        drop(conn);
        assert_eq!((r.waiting, r.held.len()), (0, 0), "something waits");
        let broken: Vec<(String,)> =
            sqlx::query_as("SELECT \"table\" FROM pragma_foreign_key_check")
                .fetch_all(d.1.pool())
                .await
                .unwrap();
        assert!(broken.is_empty(), "{broken:?}");
        assert!(
            raw(&d.1)
                .await
                .iter()
                .all(|t| !t.0.starts_with('?') && !t.2.starts_with('?')),
            "a tie names an item that is not there"
        );
    }
    first
}

/// What is shown as parts of `whole`: (title, position, locator, source).
async fn shown(s: &Storage, whole: &str) -> Vec<(String, Option<i64>, Option<String>, String)> {
    let mut out = Vec::new();
    for p in s.parts_of(id_of(s, whole).await).await.unwrap() {
        out.push((
            title_of(s, p.book_id).await,
            p.position,
            p.locator,
            p.source,
        ));
    }
    out
}

async fn tie(
    d: &Dev,
    part: &str,
    whole: &str,
    position: Option<i64>,
    locator: Option<&str>,
    source: Source,
) -> bool {
    let (p, w) = (id_of(&d.1, part).await, id_of(&d.1, whole).await);
    d.1.set_part_of(p, w, position, locator, source)
        .await
        .unwrap()
}

async fn untie(d: &Dev, part: &str, whole: &str) -> bool {
    let (p, w) = (id_of(&d.1, part).await, id_of(&d.1, whole).await);
    d.1.remove_part_of(p, w).await.unwrap()
}

/// Folds `from` into `into`; the title of the item that stays.
async fn fold(d: &Dev, from: &str, into: &str) -> String {
    let (f, i) = (id_of(&d.1, from).await, id_of(&d.1, into).await);
    let report = d.1.merge_books(f, i).await.unwrap();
    title_of(&d.1, report.remains).await
}

/// Lets the clock move, so a later write is later.
fn tick() {
    std::thread::sleep(std::time::Duration::from_millis(3));
}

fn the_readers(v: &[(String, Option<i64>, Option<String>, String)]) {
    assert_eq!(v.len(), 1, "{v:?}");
    assert_eq!(
        (v[0].1, v[0].2.as_deref(), v[0].3.as_str()),
        (Some(6), Some("98-118"), "user"),
        "{v:?}"
    );
}

/// Writes the reader's tie on `a` and a provider's on `b`, in the order `case` names: one after
/// the other with a sync between (0, 1), or at once, reaching `c` one after the other (2, 3) or
/// the reader's again after the provider's (4, 5).
async fn the_reader_and_a_provider_tie(case: usize, a: &Dev, b: &Dev, c: &Dev) {
    let reader = async || {
        assert!(
            tie(
                a,
                "Chapter",
                "Volume",
                Some(6),
                Some("98-118"),
                Source::User
            )
            .await
        )
    };
    let provider = async || {
        assert!(
            tie(
                b,
                "Chapter",
                "Volume",
                Some(7),
                Some("99"),
                Source::Crossref
            )
            .await
        )
    };
    match case {
        0 => {
            provider().await;
            mesh(&[a, b, c]).await;
            reader().await;
        }
        1 => {
            reader().await;
            mesh(&[a, b, c]).await;
            provider().await;
        }
        _ => {
            if case.is_multiple_of(2) {
                reader().await;
                tick();
                provider().await;
            } else {
                provider().await;
                tick();
                reader().await;
            }
            let (ca, cb) = (take(a).await, take(b).await);
            if case < 4 {
                give(c, &cb).await;
                give(c, &ca).await;
            } else {
                give(c, &ca).await;
                give(c, &cb).await;
                give(c, &ca).await;
            }
            give(a, &cb).await;
            give(b, &ca).await;
        }
    }
}

/// The reader's tie and a provider's, written in every order and arriving in every order, with
/// different places: the reader's shows everywhere, until the reader takes it back.
async fn the_readers_tie_shows_over_a_providers(case: usize) {
    let (a, b, c) = (dev().await, dev().await, dev().await);
    item(&a.1, "Chapter").await;
    item(&a.1, "Volume").await;
    mesh(&[&a, &b, &c]).await;
    the_reader_and_a_provider_tie(case, &a, &b, &c).await;
    mesh(&[&a, &b, &c]).await;
    assert_eq!(same(&[&a, &b, &c]).await.len(), 2, "case {case}");
    for d in [&a, &b, &c] {
        the_readers(&shown(&d.1, "Volume").await);
    }
    assert!(
        tie(
            &c,
            "Chapter",
            "Volume",
            Some(1),
            Some("1-3"),
            Source::Crossref
        )
        .await
    );
    mesh(&[&a, &b, &c]).await;
    for d in [&a, &b, &c] {
        the_readers(&shown(&d.1, "Volume").await);
    }
    // Taken back on one device while providers say it again on another.
    assert!(untie(&b, "Chapter", "Volume").await);
    tie(
        &c,
        "Chapter",
        "Volume",
        Some(2),
        Some("2-3"),
        Source::Crossref,
    )
    .await;
    tie(&c, "Chapter", "Volume", None, None, Source::OpenLibrary).await;
    mesh(&[&a, &b, &c]).await;
    same(&[&a, &b, &c]).await;
    for d in [&a, &b, &c] {
        assert!(shown(&d.1, "Volume").await.is_empty(), "case {case}");
    }
    // Said again by the reader, restated by a provider and taken back again, on three
    // devices at once: whatever shows, it is the same everywhere.
    assert!(
        tie(
            &a,
            "Chapter",
            "Volume",
            Some(6),
            Some("98-118"),
            Source::User
        )
        .await
    );
    tie(&b, "Chapter", "Volume", Some(3), None, Source::Crossref).await;
    untie(&c, "Chapter", "Volume").await;
    mesh(&[&a, &b, &c]).await;
    same(&[&a, &b, &c]).await;
    let on_a = shown(&a.1, "Volume").await;
    for d in [&b, &c] {
        assert_eq!(shown(&d.1, "Volume").await, on_a, "case {case}");
    }
}

#[tokio::test]
async fn the_readers_tie_shows_over_a_providers_said_before_or_after_it() {
    for case in [0, 1] {
        the_readers_tie_shows_over_a_providers(case).await;
    }
}

#[tokio::test]
async fn the_readers_tie_shows_over_a_providers_said_at_once() {
    for case in [2, 3] {
        the_readers_tie_shows_over_a_providers(case).await;
    }
}

#[tokio::test]
async fn the_readers_tie_shows_over_a_providers_said_at_once_and_arriving_twice() {
    for case in [4, 5] {
        the_readers_tie_shows_over_a_providers(case).await;
    }
}

/// The reader takes their tie back on one device while a provider states it for the first time
/// on another: the provider's shows once they meet. A `not-part-of` row is written only where a
/// provider's row is already on the device.
#[tokio::test]
async fn known_a_providers_tie_stated_elsewhere_shows_after_the_reader_took_theirs_back() {
    let (a, b) = (dev().await, dev().await);
    item(&a.1, "Chapter").await;
    item(&a.1, "Volume").await;
    tie(
        &a,
        "Chapter",
        "Volume",
        Some(6),
        Some("98-118"),
        Source::User,
    )
    .await;
    mesh(&[&a, &b]).await;
    assert!(untie(&a, "Chapter", "Volume").await);
    tie(
        &b,
        "Chapter",
        "Volume",
        Some(7),
        Some("99"),
        Source::Crossref,
    )
    .await;
    mesh(&[&a, &b]).await;
    same(&[&a, &b]).await;
    for d in [&a, &b] {
        assert_eq!(
            shown(&d.1, "Volume").await,
            [(
                "Chapter".to_string(),
                Some(7),
                Some("99".to_string()),
                "crossref".to_string()
            )]
        );
    }
}

/// A device that holds neither tie folds two parts, or two wholes, together: what the reader
/// said, or took back, holds everywhere.
async fn a_fold_on_a_device_holding_neither_tie(whole_fold: bool, reverse: bool, taken_back: bool) {
    let (a, b, c) = (dev().await, dev().await, dev().await);
    for t in ["Chapter", "Chapter again", "Volume", "Volume again"] {
        item(&a.1, t).await;
    }
    mesh(&[&a, &b, &c]).await;
    if taken_back {
        tie(
            &a,
            "Chapter",
            "Volume",
            Some(1),
            Some("1"),
            Source::Crossref,
        )
        .await;
        mesh(&[&a, &b]).await;
        assert!(untie(&a, "Chapter", "Volume").await);
    } else {
        tie(
            &a,
            "Chapter",
            "Volume",
            Some(6),
            Some("98-118"),
            Source::User,
        )
        .await;
    }
    if whole_fold {
        tie(
            &b,
            "Chapter",
            "Volume again",
            Some(7),
            Some("99"),
            Source::Crossref,
        )
        .await;
    } else {
        tie(
            &b,
            "Chapter again",
            "Volume",
            Some(7),
            Some("99"),
            Source::Crossref,
        )
        .await;
    }
    let (x, y) = if whole_fold {
        ("Volume", "Volume again")
    } else {
        ("Chapter", "Chapter again")
    };
    let stays = if reverse {
        fold(&c, x, y).await
    } else {
        fold(&c, y, x).await
    };
    mesh(&[&a, &b, &c]).await;
    let rows = same(&[&a, &b, &c]).await;
    let whole = if whole_fold { stays.as_str() } else { "Volume" };
    for d in [&a, &b, &c] {
        let v = shown(&d.1, whole).await;
        if taken_back {
            assert!(
                v.is_empty(),
                "whole_fold {whole_fold} reverse {reverse}: {v:?} {rows:?}"
            );
        } else {
            the_readers(&v);
        }
    }
}

#[tokio::test]
async fn folds_of_parts_on_a_device_holding_neither_tie_keep_what_the_reader_said() {
    for reverse in [false, true] {
        for taken_back in [false, true] {
            a_fold_on_a_device_holding_neither_tie(false, reverse, taken_back).await;
        }
    }
}

#[tokio::test]
async fn folds_of_wholes_on_a_device_holding_neither_tie_keep_what_the_reader_said() {
    for reverse in [false, true] {
        for taken_back in [false, true] {
            a_fold_on_a_device_holding_neither_tie(true, reverse, taken_back).await;
        }
    }
}

/// Two sources' rows for one pair, under folds that make the two ends one: on one device, on two
/// opposite ways, and while a third edits the ties. No tie of an item to itself is left.
#[tokio::test]
async fn folds_making_a_ties_two_ends_one_leave_no_tie_of_an_item_to_itself() {
    for variant in 0..4 {
        let (a, b, c) = (dev().await, dev().await, dev().await);
        for t in ["Essay", "Collection", "Series"] {
            item(&a.1, t).await;
        }
        tie(&a, "Essay", "Collection", Some(1), Some("1"), Source::User).await;
        tie(
            &a,
            "Essay",
            "Collection",
            Some(2),
            Some("2"),
            Source::Crossref,
        )
        .await;
        tie(
            &a,
            "Collection",
            "Series",
            Some(3),
            Some("3"),
            Source::Crossref,
        )
        .await;
        tie(&a, "Essay", "Series", Some(4), Some("4"), Source::User).await;
        mesh(&[&a, &b, &c]).await;
        match variant {
            0 => {
                fold(&b, "Essay", "Collection").await;
            }
            1 => {
                fold(&b, "Collection", "Essay").await;
            }
            2 => {
                fold(&a, "Essay", "Collection").await;
                fold(&b, "Collection", "Essay").await;
            }
            _ => {
                fold(&b, "Essay", "Collection").await;
                tick();
                tie(&c, "Essay", "Collection", Some(9), Some("9"), Source::User).await;
                tie(
                    &c,
                    "Essay",
                    "Collection",
                    Some(8),
                    Some("8"),
                    Source::Crossref,
                )
                .await;
                untie(&c, "Collection", "Series").await;
            }
        }
        let (ca, cb, cc) = (take(&a).await, take(&b).await, take(&c).await);
        give(&c, &cb).await;
        give(&c, &ca).await;
        give(&a, &cc).await;
        give(&a, &cb).await;
        give(&b, &cc).await;
        give(&b, &ca).await;
        mesh(&[&a, &b, &c]).await;
        let rows = same(&[&a, &b, &c]).await;
        assert!(
            rows.iter().all(|r| r.0 != r.2),
            "variant {variant}: {rows:?}"
        );
    }
}

/// Four rows of two pairs that folds on two devices make one pair: the reader's shows.
#[tokio::test]
async fn two_folds_making_two_pairs_one_show_the_readers_tie() {
    for edit in [false, true] {
        let (a, b, c) = (dev().await, dev().await, dev().await);
        for t in ["Essay", "Essay again", "Collection", "Collection again"] {
            item(&a.1, t).await;
        }
        tie(
            &a,
            "Essay",
            "Collection",
            Some(1),
            Some("e-c"),
            Source::User,
        )
        .await;
        tie(
            &a,
            "Essay again",
            "Collection again",
            Some(2),
            Some("e2-c2"),
            Source::User,
        )
        .await;
        tie(
            &a,
            "Essay",
            "Collection again",
            Some(3),
            Some("e-c2"),
            Source::Crossref,
        )
        .await;
        tie(
            &a,
            "Essay again",
            "Collection",
            Some(4),
            Some("e2-c"),
            Source::Crossref,
        )
        .await;
        tie(
            &a,
            "Essay again",
            "Collection",
            None,
            None,
            Source::OpenLibrary,
        )
        .await;
        untie(&a, "Essay again", "Collection").await;
        mesh(&[&a, &b, &c]).await;
        fold(&a, "Essay again", "Essay").await;
        fold(&b, "Collection again", "Collection").await;
        if edit {
            tick();
            tie(
                &c,
                "Essay again",
                "Collection again",
                Some(22),
                Some("late"),
                Source::User,
            )
            .await;
            tie(
                &c,
                "Essay",
                "Collection again",
                Some(33),
                Some("late"),
                Source::Crossref,
            )
            .await;
        }
        let (ca, cb, cc) = (take(&a).await, take(&b).await, take(&c).await);
        give(&b, &ca).await;
        give(&c, &ca).await;
        give(&a, &cb).await;
        give(&c, &cb).await;
        give(&a, &cc).await;
        give(&b, &cc).await;
        mesh(&[&a, &b, &c]).await;
        same(&[&a, &b, &c]).await;
        for d in [&a, &b, &c] {
            let v = shown(&d.1, "Collection").await;
            assert_eq!(v.len(), 1, "edit {edit}: {v:?}");
            assert_eq!(v[0].3, "user", "edit {edit}: {v:?}");
        }
    }
}

/// Parts nothing but their ids in sync tells apart, and parts told apart by locators of every
/// kind, on two devices whose local ids differ and whose ties arrived in other orders.
#[tokio::test]
async fn parts_alike_list_in_one_order_on_every_device() {
    let (a, b) = (dev().await, dev().await);
    for n in 0..5 {
        item(&b.1, &format!("Filler {n}")).await;
    }
    item(&a.1, "Anthology").await;
    mesh(&[&a, &b]).await;
    let locators: [Option<&str>; 16] = [
        None,
        None,
        Some("xi"),
        Some("xi-xiv"),
        Some("iv"),
        Some("XI"),
        Some("7"),
        Some("007"),
        Some("98-118"),
        Some("98\u{2013}120"),
        Some("e12"),
        Some("E12"),
        Some(""),
        Some("  "),
        Some("mmmm"),
        Some("98"),
    ];
    for (n, loc) in locators.iter().enumerate() {
        let d = if n % 2 == 0 { &a } else { &b };
        let id = item_isbn(&d.1, "Poem", &format!("97800000001{n:02}")).await;
        let w = id_of(&d.1, "Anthology").await;
        d.1.set_part_of(id, w, None, *loc, Source::User)
            .await
            .unwrap();
    }
    for (n, loc) in locators.iter().enumerate().rev() {
        let d = if n % 2 == 0 { &b } else { &a };
        let id = item_isbn(&d.1, "Poem", &format!("97800000002{n:02}")).await;
        let w = id_of(&d.1, "Anthology").await;
        d.1.set_part_of(id, w, Some(5), *loc, Source::User)
            .await
            .unwrap();
    }
    mesh(&[&a, &b]).await;
    sqlx::query("UPDATE item_relations SET created_at = 0")
        .execute(a.1.pool())
        .await
        .unwrap();
    mesh(&[&a, &b]).await;
    same(&[&a, &b]).await;
    let listed = async |s: &Storage| {
        let mut out = Vec::new();
        for p in s.parts_of(id_of(s, "Anthology").await).await.unwrap() {
            let isbn: String = sqlx::query_scalar("SELECT isbn_13 FROM books WHERE id = ?")
                .bind(p.book_id)
                .fetch_one(s.pool())
                .await
                .unwrap();
            out.push((isbn, p.position, p.locator));
        }
        out
    };
    let ids = async |s: &Storage| -> Vec<i64> {
        sqlx::query_scalar("SELECT id FROM books WHERE title = 'Poem' ORDER BY isbn_13")
            .fetch_all(s.pool())
            .await
            .unwrap()
    };
    assert_ne!(ids(&a.1).await, ids(&b.1).await, "local ids differ");
    assert_eq!(listed(&a.1).await, listed(&b.1).await);
    // A part not yet collected lists, once collected, where the other device lists it.
    let x = item_isbn(&a.1, "Poem", "9780000000399").await;
    a.1.set_part_of(x, id_of(&a.1, "Anthology").await, None, None, Source::User)
        .await
        .unwrap();
    sqlx::query("UPDATE item_relations SET created_at = 0")
        .execute(a.1.pool())
        .await
        .unwrap();
    mesh(&[&a, &b]).await;
    assert_eq!(listed(&a.1).await, listed(&b.1).await);
}

/// Parts with no place, alike in title or told apart by a locator only, list alike on a device
/// that took each change alone and in reverse.
#[tokio::test]
async fn parts_with_no_place_list_alike_whatever_order_they_arrived_in() {
    let (a, b) = (dev().await, dev().await);
    item(&a.1, "Anthology").await;
    mesh(&[&a, &b]).await;
    for t in ["Same", "Same", "e0123456 paper", "roman v", "roman xi"] {
        item(&a.1, t).await;
    }
    let alike: Vec<i64> =
        sqlx::query_scalar("SELECT id FROM books WHERE title = 'Same' ORDER BY id")
            .fetch_all(a.1.pool())
            .await
            .unwrap();
    let w = id_of(&a.1, "Anthology").await;
    a.1.set_part_of(alike[0], w, None, Some("first"), Source::User)
        .await
        .unwrap();
    a.1.set_part_of(alike[1], w, None, Some("second"), Source::User)
        .await
        .unwrap();
    tie(
        &a,
        "e0123456 paper",
        "Anthology",
        None,
        Some("e0123456"),
        Source::User,
    )
    .await;
    tie(
        &a,
        "roman xi",
        "Anthology",
        None,
        Some("xi-xxiv"),
        Source::User,
    )
    .await;
    tie(&a, "roman v", "Anthology", None, Some("v-x"), Source::User).await;
    let mut changes = take(&a).await;
    changes.reverse();
    for one in &changes {
        receive(&b.1, &b.0, std::slice::from_ref(one))
            .await
            .unwrap();
    }
    settle_clashes(&b.1, &b.0).await.unwrap();
    mesh(&[&a, &b]).await;
    let locators = async |s: &Storage| -> Vec<Option<String>> {
        s.parts_of(id_of(s, "Anthology").await)
            .await
            .unwrap()
            .into_iter()
            .map(|p| p.locator)
            .collect()
    };
    assert_eq!(locators(&a.1).await, locators(&b.1).await);
}

/// A bridge saying 500 ties again, each the same, writes and sends nothing; nor does a provider
/// restating a tie the reader took back.
#[tokio::test]
async fn saying_ties_again_sends_nothing() {
    let a = dev().await;
    let w = item(&a.1, "Journal").await;
    let mut ids = Vec::new();
    for i in 0..500 {
        ids.push(item(&a.1, &format!("Article {i:03}")).await);
    }
    let what = |i: usize| {
        (
            (!i.is_multiple_of(3)).then_some(i as i64),
            (!i.is_multiple_of(5)).then(|| format!("{}-{}", i, i + 3)),
        )
    };
    let say = async |source: Source| {
        let mut wrote = 0;
        for (i, p) in ids.iter().enumerate() {
            let (position, locator) = what(i);
            if a.1
                .set_part_of(*p, w, position, locator.as_deref(), source)
                .await
                .unwrap()
            {
                wrote += 1;
            }
        }
        wrote
    };
    assert_eq!(say(Source::Crossref).await, 500);
    assert_eq!(say(Source::User).await, 500);
    take(&a).await;
    // Past the second a write is stamped with.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    assert_eq!(say(Source::Crossref).await, 0);
    assert_eq!(say(Source::User).await, 0);
    assert!(take(&a).await.is_empty());
    for p in ids.iter().take(50) {
        a.1.remove_part_of(*p, w).await.unwrap();
    }
    take(&a).await;
    for (i, p) in ids.iter().enumerate().take(50) {
        let (position, locator) = what(i);
        assert!(
            !a.1.set_part_of(*p, w, position, locator.as_deref(), Source::Crossref)
                .await
                .unwrap()
        );
    }
    assert!(take(&a).await.is_empty());
}

/// Two rows of one source that a fold makes one tie: every device keeps one, whichever was
/// written later.
#[tokio::test]
async fn one_sources_two_rows_made_one_by_a_fold_are_one_everywhere() {
    for later_on_goes in [false, true] {
        for source in [Source::User, Source::Crossref] {
            let (a, b, c) = (dev().await, dev().await, dev().await);
            for t in ["Chapter", "Chapter again", "Anthology"] {
                item(&a.1, t).await;
            }
            mesh(&[&a, &b, &c]).await;
            if later_on_goes {
                tie(&a, "Chapter", "Anthology", Some(1), Some("12-30"), source).await;
                tick();
                tie(
                    &b,
                    "Chapter again",
                    "Anthology",
                    Some(2),
                    Some("12-31"),
                    source,
                )
                .await;
            } else {
                tie(
                    &b,
                    "Chapter again",
                    "Anthology",
                    Some(2),
                    Some("12-31"),
                    source,
                )
                .await;
                tick();
                tie(&a, "Chapter", "Anthology", Some(1), Some("12-30"), source).await;
            }
            mesh(&[&a, &b, &c]).await;
            fold(&c, "Chapter again", "Chapter").await;
            mesh(&[&a, &b, &c]).await;
            let rows = same(&[&a, &b, &c]).await;
            assert_eq!(rows.len(), 1, "{rows:?}");
            for d in [&a, &b, &c] {
                assert_eq!(shown(&d.1, "Anthology").await.len(), 1);
            }
        }
    }
}

/// A tie that arrives before its whole, twice, or with every change reversed, settles as sent.
#[tokio::test]
async fn a_tie_arriving_before_its_whole_or_twice_or_reversed_settles_as_sent() {
    let (a, b, c) = (dev().await, dev().await, dev().await);
    item(&a.1, "Chapter").await;
    mesh(&[&a, &b, &c]).await;
    // An item `c` makes before the whole arrives, so the whole's local id there is not `a`'s.
    item(&c.1, "Prelude").await;
    item(&a.1, "Volume").await;
    tie(
        &a,
        "Chapter",
        "Volume",
        Some(2),
        Some("10-20"),
        Source::User,
    )
    .await;
    let changes = take(&a).await;
    let (ties, rest): (Vec<Change>, Vec<Change>) = changes
        .iter()
        .cloned()
        .partition(|c| c.collection == "item_relations");
    assert!(!ties.is_empty() && !rest.is_empty());
    receive(&b.1, &b.0, &ties).await.unwrap();
    receive(&b.1, &b.0, &ties).await.unwrap();
    receive(&b.1, &b.0, &rest).await.unwrap();
    receive(&b.1, &b.0, &ties).await.unwrap();
    for one in changes.iter().rev() {
        for _ in 0..2 {
            receive(&c.1, &c.0, std::slice::from_ref(one))
                .await
                .unwrap();
        }
    }
    settle_clashes(&c.1, &c.0).await.unwrap();
    mesh(&[&a, &b, &c]).await;
    let rows = same(&[&a, &b, &c]).await;
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].3, rows[0].4.as_deref()), (Some(2), Some("10-20")));
}

/// The reader and a provider tie one pair apart, with other places: both rows are kept, the
/// reader's shows.
#[tokio::test]
async fn the_reader_and_a_provider_tying_one_pair_apart_show_the_readers() {
    let (a, b, c) = (dev().await, dev().await, dev().await);
    item(&a.1, "Chapter").await;
    item(&a.1, "Volume").await;
    mesh(&[&a, &b, &c]).await;
    tie(&a, "Chapter", "Volume", Some(1), None, Source::User).await;
    tick();
    tie(
        &b,
        "Chapter",
        "Volume",
        None,
        Some("xi-xiv"),
        Source::Crossref,
    )
    .await;
    let (ca, cb) = (take(&a).await, take(&b).await);
    give(&b, &ca).await;
    give(&a, &cb).await;
    give(&c, &cb).await;
    give(&c, &ca).await;
    give(&c, &cb).await;
    mesh(&[&a, &b, &c]).await;
    assert_eq!(same(&[&a, &b, &c]).await.len(), 2);
    for d in [&a, &b, &c] {
        let v = shown(&d.1, "Volume").await;
        assert_eq!(v.len(), 1);
        assert_eq!((v[0].3.as_str(), v[0].1), ("user", Some(1)));
    }
}

/// A tie made while another device folds its part into a third item stays, on the item that
/// stays.
#[tokio::test]
async fn a_tie_made_while_its_part_is_folded_elsewhere_moves_with_the_fold() {
    let (a, b, c) = (dev().await, dev().await, dev().await);
    for t in ["Chapter", "Volume", "Chapter again"] {
        item(&a.1, t).await;
    }
    mesh(&[&a, &b, &c]).await;
    tie(&a, "Chapter", "Volume", Some(1), Some("1-2"), Source::User).await;
    let stays = fold(&b, "Chapter", "Chapter again").await;
    let (ca, cb) = (take(&a).await, take(&b).await);
    give(&b, &ca).await;
    give(&a, &cb).await;
    give(&c, &cb).await;
    give(&c, &ca).await;
    mesh(&[&a, &b, &c]).await;
    let rows = same(&[&a, &b, &c]).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].0.as_str(), rows[0].2.as_str()),
        (stays.as_str(), "Volume")
    );
}

/// A tie made while another device folds its two ends together leaves no tie, and the item
/// that stays takes new ties both ways as any other.
#[tokio::test]
async fn a_tie_made_while_its_ends_are_folded_together_elsewhere_is_gone() {
    for (from, into) in [("Chapter", "Volume"), ("Volume", "Chapter")] {
        let (a, b, c) = (dev().await, dev().await, dev().await);
        for t in ["Chapter", "Volume"] {
            item(&a.1, t).await;
        }
        mesh(&[&a, &b, &c]).await;
        let stays = fold(&b, from, into).await;
        tick();
        tie(&a, "Chapter", "Volume", Some(1), Some("1-2"), Source::User).await;
        let (ca, cb) = (take(&a).await, take(&b).await);
        give(&b, &ca).await;
        give(&a, &cb).await;
        give(&c, &ca).await;
        give(&c, &cb).await;
        mesh(&[&a, &b, &c]).await;
        assert!(same(&[&a, &b, &c]).await.is_empty());
        for d in [&a, &b, &c] {
            let x = id_of(&d.1, &stays).await;
            assert!(d.1.parts_of(x).await.unwrap().is_empty());
            assert!(d.1.wholes_of(x).await.unwrap().is_empty());
            let y = item(&d.1, "Series").await;
            d.1.set_part_of(y, x, None, None, Source::User)
                .await
                .unwrap();
            assert!(
                d.1.set_part_of(x, y, None, None, Source::User)
                    .await
                    .is_err()
            );
        }
    }
}

/// An edit to a tie whose two ends another device folds together: no tie is left.
#[tokio::test]
async fn an_edit_to_a_tie_whose_ends_are_folded_together_elsewhere_leaves_none() {
    let (a, b) = (dev().await, dev().await);
    for t in ["Chapter", "Volume"] {
        item(&a.1, t).await;
    }
    tie(&a, "Chapter", "Volume", Some(1), Some("1-2"), Source::User).await;
    mesh(&[&a, &b]).await;
    fold(&b, "Chapter", "Volume").await;
    tick();
    tie(&a, "Chapter", "Volume", Some(9), Some("9"), Source::User).await;
    mesh(&[&a, &b]).await;
    assert!(same(&[&a, &b]).await.is_empty());
}

/// A removal and an edit made apart agree everywhere, in either order; saying the tie again
/// afterwards says it afresh, with nothing of the old row.
#[tokio::test]
async fn a_removal_and_an_edit_made_apart_agree_and_a_tie_said_again_starts_afresh() {
    for remove_last in [false, true] {
        let (a, b, c) = (dev().await, dev().await, dev().await);
        for t in ["Chapter", "Volume"] {
            item(&a.1, t).await;
        }
        tie(&a, "Chapter", "Volume", Some(1), Some("1-2"), Source::User).await;
        mesh(&[&a, &b, &c]).await;
        if remove_last {
            tie(&b, "Chapter", "Volume", Some(5), Some("50"), Source::User).await;
            tick();
            assert!(untie(&a, "Chapter", "Volume").await);
        } else {
            assert!(untie(&a, "Chapter", "Volume").await);
            tick();
            tie(&b, "Chapter", "Volume", Some(5), Some("50"), Source::User).await;
        }
        let (ca, cb) = (take(&a).await, take(&b).await);
        give(&b, &ca).await;
        give(&a, &cb).await;
        give(&c, &ca).await;
        give(&c, &cb).await;
        mesh(&[&a, &b, &c]).await;
        let rows = same(&[&a, &b, &c]).await;
        assert!(rows.is_empty(), "remove last {remove_last}: {rows:?}");
        tie(&c, "Chapter", "Volume", Some(7), None, Source::User).await;
        mesh(&[&a, &b, &c]).await;
        let rows = same(&[&a, &b, &c]).await;
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].3, rows[0].4.as_deref()), (Some(7), None));
    }
}

/// A tie made while another device deletes its whole for good goes with the whole; one made
/// while the whole is in Recently deleted shows again once it is restored.
#[tokio::test]
async fn a_tie_to_a_whole_removed_elsewhere_goes_with_it_or_comes_back_with_it() {
    let (a, b, c) = (dev().await, dev().await, dev().await);
    for t in ["Chapter", "Volume"] {
        item(&a.1, t).await;
    }
    mesh(&[&a, &b, &c]).await;
    a.1.delete_book(id_of(&a.1, "Volume").await).await.unwrap();
    tick();
    tie(&b, "Chapter", "Volume", Some(1), None, Source::User).await;
    let (ca, cb) = (take(&a).await, take(&b).await);
    give(&b, &ca).await;
    give(&a, &cb).await;
    give(&c, &cb).await;
    give(&c, &ca).await;
    mesh(&[&a, &b, &c]).await;
    assert!(same(&[&a, &b, &c]).await.is_empty());

    let (a, b, c) = (dev().await, dev().await, dev().await);
    for t in ["Chapter", "Volume"] {
        item(&a.1, t).await;
    }
    mesh(&[&a, &b, &c]).await;
    a.1.remove_book(id_of(&a.1, "Volume").await, 1_000)
        .await
        .unwrap();
    tie(&b, "Chapter", "Volume", Some(1), None, Source::User).await;
    let (ca, cb) = (take(&a).await, take(&b).await);
    give(&b, &ca).await;
    give(&a, &cb).await;
    give(&c, &cb).await;
    give(&c, &ca).await;
    mesh(&[&a, &b, &c]).await;
    same(&[&a, &b, &c]).await;
    a.1.restore_book(id_of(&a.1, "Volume").await).await.unwrap();
    mesh(&[&a, &b, &c]).await;
    assert_eq!(same(&[&a, &b, &c]).await.len(), 1);
    for d in [&a, &b, &c] {
        let p = id_of(&d.1, "Chapter").await;
        assert_eq!(d.1.wholes_of(p).await.unwrap().len(), 1);
    }
}

/// A fold onto an item already tied the same way keeps one row of each source, whichever way it
/// folds and whether or not another device edits a tie meanwhile.
#[tokio::test]
async fn a_fold_onto_a_pair_already_tied_keeps_one_row_of_each_source() {
    for (from, into) in [("Chapter", "Chapter again"), ("Chapter again", "Chapter")] {
        for edit in [false, true] {
            let (a, b, c) = (dev().await, dev().await, dev().await);
            for t in ["Chapter", "Chapter again", "Volume", "Verse"] {
                item(&a.1, t).await;
            }
            tie(
                &a,
                "Chapter",
                "Volume",
                Some(1),
                Some("1-5"),
                Source::Crossref,
            )
            .await;
            tie(
                &a,
                "Chapter again",
                "Volume",
                Some(2),
                Some("9"),
                Source::User,
            )
            .await;
            tie(&a, "Verse", "Chapter", Some(3), Some("x"), Source::User).await;
            tie(
                &a,
                "Verse",
                "Chapter again",
                Some(4),
                Some("z"),
                Source::Crossref,
            )
            .await;
            mesh(&[&a, &b, &c]).await;
            fold(&b, from, into).await;
            if edit {
                tick();
                tie(
                    &a,
                    "Chapter",
                    "Volume",
                    Some(11),
                    Some("11"),
                    Source::Crossref,
                )
                .await;
            }
            let (ca, cb) = (take(&a).await, take(&b).await);
            give(&b, &ca).await;
            give(&a, &cb).await;
            give(&c, &ca).await;
            give(&c, &cb).await;
            mesh(&[&a, &b, &c]).await;
            let rows = same(&[&a, &b, &c]).await;
            assert_eq!(rows.len(), 4, "{rows:?}");
            assert_eq!(rows.iter().filter(|r| r.5 == "user").count(), 2, "{rows:?}");
        }
    }
}

/// Two devices fold one pair opposite ways, each holding ties that collide: the reader's shows.
#[tokio::test]
async fn two_devices_folding_one_pair_opposite_ways_keep_the_readers_tie() {
    let (a, b, c) = (dev().await, dev().await, dev().await);
    for t in ["Chapter", "Chapter again", "Volume"] {
        item(&a.1, t).await;
    }
    tie(
        &a,
        "Chapter",
        "Volume",
        Some(1),
        Some("1-5"),
        Source::Crossref,
    )
    .await;
    tie(
        &a,
        "Chapter again",
        "Volume",
        Some(2),
        Some("9"),
        Source::User,
    )
    .await;
    mesh(&[&a, &b, &c]).await;
    fold(&a, "Chapter", "Chapter again").await;
    fold(&b, "Chapter again", "Chapter").await;
    let (ca, cb) = (take(&a).await, take(&b).await);
    give(&b, &ca).await;
    give(&a, &cb).await;
    give(&c, &cb).await;
    give(&c, &ca).await;
    mesh(&[&a, &b, &c]).await;
    let rows = same(&[&a, &b, &c]).await;
    assert_eq!(rows.len(), 2);
    for d in [&a, &b, &c] {
        let v = shown(&d.1, "Volume").await;
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].3, "user");
    }
}

/// Rings written half on each device arrive and are listed; a new tie that would close another
/// is refused.
#[tokio::test]
async fn rings_written_half_on_each_device_are_kept_and_refuse_closing_more() {
    let (a, b) = (dev().await, dev().await);
    let n = 60;
    for i in 0..n {
        item(&a.1, &format!("N{i:03}")).await;
    }
    mesh(&[&a, &b]).await;
    for i in 0..n {
        let d = if i % 2 == 0 { &a } else { &b };
        let (p, w) = (format!("N{i:03}"), format!("N{:03}", (i + 1) % n));
        tie(d, &p, &w, None, None, Source::User).await;
    }
    mesh(&[&a, &b]).await;
    assert_eq!(same(&[&a, &b]).await.len(), n);
    for d in [&a, &b] {
        let x = id_of(&d.1, "N000").await;
        assert_eq!(d.1.parts_of(x).await.unwrap().len(), 1);
        assert_eq!(d.1.wholes_of(x).await.unwrap().len(), 1);
        let z = item(&d.1, "Z").await;
        d.1.set_part_of(z, id_of(&d.1, "N005").await, None, None, Source::User)
            .await
            .unwrap();
        assert!(
            d.1.set_part_of(id_of(&d.1, "N010").await, z, None, None, Source::User)
                .await
                .is_err()
        );
        // A tie already in the ring can be placed.
        let (p, w) = (id_of(&d.1, "N003").await, id_of(&d.1, "N004").await);
        assert!(
            d.1.set_part_of(p, w, Some(1), None, Source::User)
                .await
                .unwrap()
        );
    }

    let (a, b) = (dev().await, dev().await);
    for t in ["X", "Y", "Z"] {
        item(&a.1, t).await;
    }
    mesh(&[&a, &b]).await;
    tie(&a, "X", "Y", None, None, Source::User).await;
    tie(&a, "Y", "Z", None, None, Source::User).await;
    tie(&b, "Z", "X", None, None, Source::User).await;
    mesh(&[&a, &b]).await;
    assert_eq!(same(&[&a, &b]).await.len(), 3);
    fold(&a, "X", "Y").await;
    mesh(&[&a, &b]).await;
    let rows = same(&[&a, &b]).await;
    assert!(rows.iter().all(|r| r.0 != r.2), "{rows:?}");
}

/// Many parts of one whole list alike on both devices and go with the whole deleted for good.
#[tokio::test]
async fn many_parts_list_alike_and_go_with_their_whole() {
    let (a, b) = (dev().await, dev().await);
    let w = item(&a.1, "Journal").await;
    let mut ids = Vec::new();
    for i in 0..500 {
        ids.push(item(&a.1, &format!("Article {i:03}")).await);
    }
    for (i, p) in ids.iter().enumerate() {
        a.1.set_part_of(
            *p,
            w,
            Some((i % 50) as i64),
            Some(&format!("{}-{}", i, i + 3)),
            Source::User,
        )
        .await
        .unwrap();
    }
    let changes = take(&a).await;
    for page in changes.chunks(100) {
        receive(&b.1, &b.0, page).await.unwrap();
    }
    settle_clashes(&b.1, &b.0).await.unwrap();
    mesh(&[&a, &b]).await;
    let order = async |s: &Storage| {
        let mut out = Vec::new();
        for p in s.parts_of(id_of(s, "Journal").await).await.unwrap() {
            out.push(title_of(s, p.book_id).await);
        }
        out
    };
    let on_a = order(&a.1).await;
    assert_eq!(on_a.len(), 500);
    assert_eq!(on_a, order(&b.1).await);
    b.1.delete_book(id_of(&b.1, "Journal").await).await.unwrap();
    mesh(&[&a, &b]).await;
    assert!(same(&[&a, &b]).await.is_empty());
}

/// A part under a chain of 4000 is placed; one under a chain past the walk's bound, and one
/// that would close a ring round 4000, are refused.
#[tokio::test]
async fn a_tie_under_a_chain_past_the_walks_bound_is_refused() {
    let a = dev().await;
    let mut above = item(&a.1, "Root").await;
    let mut chain = vec![above];
    for i in 0..4200 {
        let x = item(&a.1, &format!("Link {i}")).await;
        sqlx::query(
            "INSERT INTO item_relations (book_id, relation, other_id, source, created_at)
             VALUES (?, 'part-of', ?, 'user', 0)",
        )
        .bind(x)
        .bind(above)
        .execute(a.1.pool())
        .await
        .unwrap();
        chain.push(x);
        above = x;
    }
    let leaf = item(&a.1, "Leaf").await;
    let under = |depth: usize| {
        a.1.set_part_of(leaf, chain[depth], None, None, Source::User)
    };
    assert!(under(4000).await.unwrap());
    assert!(under(4150).await.is_err());
    assert!(
        a.1.set_part_of(chain[0], leaf, None, None, Source::User)
            .await
            .is_err()
    );
}

/// A relation this build does not know is kept and passed on, beside the ties it reads, and a
/// fold moves it as it moves them.
#[tokio::test]
async fn a_relation_this_build_does_not_know_is_kept_and_passed_on() {
    let (a, b) = (dev().await, dev().await);
    let x = item(&a.1, "Preprint").await;
    let y = item(&a.1, "Article").await;
    for (relation, position, locator) in
        [("preprint-of", None, None), ("part-of", Some(1), Some("3"))]
    {
        sqlx::query(
            "INSERT INTO item_relations
                 (book_id, relation, other_id, position, locator, source, created_at)
             VALUES (?, ?, ?, ?, ?, 'later', 5)",
        )
        .bind(x)
        .bind(relation)
        .bind(y)
        .bind(position)
        .bind(locator)
        .execute(a.1.pool())
        .await
        .unwrap();
    }
    mesh(&[&a, &b]).await;
    assert_eq!(same(&[&a, &b]).await.len(), 2);
    let (bx, by) = (id_of(&b.1, "Preprint").await, id_of(&b.1, "Article").await);
    assert_eq!(b.1.parts_of(by).await.unwrap().len(), 1);
    b.1.set_part_of(bx, by, Some(2), None, Source::User)
        .await
        .unwrap();
    let z = item(&b.1, "Draft").await;
    sqlx::query(
        "INSERT INTO item_relations (book_id, relation, other_id, source, created_at)
         VALUES (?, 'preprint-of', ?, 'later', 5)",
    )
    .bind(z)
    .bind(bx)
    .execute(b.1.pool())
    .await
    .unwrap();
    b.1.merge_books(bx, by).await.unwrap();
    mesh(&[&a, &b]).await;
    let rows = same(&[&a, &b]).await;
    assert!(rows.iter().all(|r| r.0 != r.2), "{rows:?}");
    assert!(
        rows.iter()
            .any(|r| (r.0.as_str(), r.1.as_str(), r.2.as_str())
                == ("Draft", "preprint-of", "Article")),
        "{rows:?}"
    );
}

/// The same numbers every run: a test that fails names its seed.
struct Steps(u64);

impl Steps {
    fn next(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % n
    }
}

async fn present(s: &Storage) -> Vec<String> {
    sqlx::query_scalar("SELECT title FROM books WHERE removed_at IS NULL ORDER BY id")
        .fetch_all(s.pool())
        .await
        .unwrap()
}

/// Three devices tie, take back, fold, remove, restore and delete at random, sending late, twice
/// and out of order; once all is delivered they agree and nothing waits.
async fn three_devices_at_random(seed: u64) {
    let mut steps = Steps(seed * 7919);
    let devs = [dev().await, dev().await, dev().await];
    for i in 0..7 {
        item(&devs[0].1, &format!("B{i}")).await;
    }
    mesh(&[&devs[0], &devs[1], &devs[2]]).await;
    let mut pending: Vec<(usize, Vec<Change>)> = Vec::new();
    let mut log = Vec::new();
    for _ in 0..30 {
        let di = steps.next(3);
        let d = &devs[di];
        let ts = present(&d.1).await;
        if ts.len() < 2 {
            continue;
        }
        let p = ts[steps.next(ts.len())].clone();
        let w = ts[steps.next(ts.len())].clone();
        match steps.next(10) {
            0..=4 => {
                let position = (steps.next(2) == 1).then(|| steps.next(4) as i64);
                let locator = steps.next(100).to_string();
                let source = if steps.next(3) == 0 {
                    Source::Crossref
                } else {
                    Source::User
                };
                let (pi, wi) = (id_of(&d.1, &p).await, id_of(&d.1, &w).await);
                let r =
                    d.1.set_part_of(pi, wi, position, Some(&locator), source)
                        .await;
                log.push(format!(
                    "d{di} tie {p} {w} {position:?} {locator} {}",
                    r.is_ok()
                ));
            }
            5 => {
                let (pi, wi) = (id_of(&d.1, &p).await, id_of(&d.1, &w).await);
                let r = d.1.remove_part_of(pi, wi).await.unwrap();
                log.push(format!("d{di} untie {p} {w} {r}"));
            }
            6 => {
                if p != w && ts.len() > 3 {
                    let (pi, wi) = (id_of(&d.1, &p).await, id_of(&d.1, &w).await);
                    log.push(format!("d{di} fold {p} into {w}"));
                    if let Err(e) = d.1.merge_books(pi, wi).await {
                        panic!("seed {seed}: {e}\n{log:#?}");
                    }
                }
            }
            7 => {
                if ts.len() > 3 {
                    d.1.remove_book(id_of(&d.1, &p).await, 1_000).await.unwrap();
                    log.push(format!("d{di} remove {p}"));
                }
            }
            8 => {
                let gone: Vec<i64> =
                    sqlx::query_scalar("SELECT id FROM books WHERE removed_at IS NOT NULL")
                        .fetch_all(d.1.pool())
                        .await
                        .unwrap();
                if let Some(g) = gone.first() {
                    d.1.restore_book(*g).await.unwrap();
                    log.push(format!("d{di} restore"));
                }
            }
            _ => {
                if ts.len() > 4 {
                    d.1.delete_book(id_of(&d.1, &p).await).await.unwrap();
                    log.push(format!("d{di} delete {p}"));
                }
            }
        }
        if steps.next(3) == 0 {
            let changes = take(d).await;
            if !changes.is_empty() {
                for j in (0..3).filter(|j| *j != di) {
                    pending.push((j, changes.clone()));
                }
            }
        }
        if !pending.is_empty() && steps.next(2) == 0 {
            let k = steps.next(pending.len());
            let (to, changes) = if steps.next(4) == 0 {
                pending[k].clone()
            } else {
                pending.remove(k)
            };
            if let Err(e) = receive(&devs[to].1, &devs[to].0, &changes).await {
                panic!("seed {seed}: d{to}: {e}\n{log:#?}");
            }
            log.push(format!("deliver to d{to}"));
        }
        tick();
    }
    while !pending.is_empty() {
        let (to, changes) = pending.remove(steps.next(pending.len()));
        if let Err(e) = receive(&devs[to].1, &devs[to].0, &changes).await {
            panic!("seed {seed}: d{to}: {e}\n{log:#?}");
        }
    }
    for d in &devs {
        settle_clashes(&d.1, &d.0).await.unwrap();
    }
    mesh(&[&devs[0], &devs[1], &devs[2]]).await;
    same(&[&devs[0], &devs[1], &devs[2]]).await;
    for d in &devs {
        for t in present(&d.1).await {
            let id = id_of(&d.1, &t).await;
            d.1.parts_of(id).await.unwrap();
            d.1.wholes_of(id).await.unwrap();
        }
    }
}

#[tokio::test]
async fn three_devices_at_random_agree_once_everything_arrives() {
    for seed in [1, 2] {
        three_devices_at_random(seed).await;
    }
}

#[tokio::test]
async fn three_devices_at_random_agree_once_everything_arrives_whatever_the_seed() {
    for seed in [3, 4] {
        three_devices_at_random(seed).await;
    }
}

/// A device on a build from before ties travelled folds items that have them: the build that
/// reads ties moves them with the fold, and the older device shows the same once updated.
#[tokio::test]
async fn folds_made_by_a_build_from_before_ties_move_them_once_it_updates() {
    let a = dev().await;
    let b = older_dev().await;
    for t in ["Chapter", "Volume", "Essay", "Essay again", "Collection"] {
        item(&a.1, t).await;
    }
    tie(&a, "Chapter", "Volume", Some(1), Some("1-2"), Source::User).await;
    tie(
        &a,
        "Essay",
        "Collection",
        Some(1),
        Some("1-5"),
        Source::User,
    )
    .await;
    tick();
    tie(
        &a,
        "Essay again",
        "Collection",
        Some(2),
        Some("9"),
        Source::Crossref,
    )
    .await;
    mesh(&[&a, &b]).await;
    assert!(raw(&b.1).await.is_empty());
    fold(&b, "Chapter", "Volume").await;
    let essay = fold(&b, "Essay", "Essay again").await;
    mesh(&[&a, &b]).await;
    let b = updated(b).await;
    mesh(&[&a, &b]).await;
    let rows = same(&[&a, &b]).await;
    assert!(rows.iter().all(|r| r.0 != r.2), "{rows:?}");
    let v = shown(&a.1, "Collection").await;
    assert_eq!(v.len(), 1, "{v:?}");
    assert_eq!((v[0].0.as_str(), v[0].3.as_str()), (essay.as_str(), "user"));
}

/// A tie taken back while a device on an older build holds it unseen stays taken back once
/// that device updates, through a removal and restoring of the whole meanwhile.
#[tokio::test]
async fn a_tie_taken_back_while_an_older_build_holds_it_unseen_stays_taken_back() {
    let a = dev().await;
    let b = older_dev().await;
    for t in ["Chapter", "Volume"] {
        item(&a.1, t).await;
    }
    tie(&a, "Chapter", "Volume", Some(1), Some("1-2"), Source::User).await;
    mesh(&[&a, &b]).await;
    untie(&a, "Chapter", "Volume").await;
    b.1.remove_book(id_of(&b.1, "Volume").await, 1_000)
        .await
        .unwrap();
    mesh(&[&a, &b]).await;
    b.1.restore_book(id_of(&b.1, "Volume").await).await.unwrap();
    mesh(&[&a, &b]).await;
    tie(&a, "Chapter", "Volume", Some(3), None, Source::User).await;
    mesh(&[&a, &b]).await;
    untie(&a, "Chapter", "Volume").await;
    mesh(&[&a, &b]).await;
    let b = updated(b).await;
    mesh(&[&a, &b]).await;
    assert!(same(&[&a, &b]).await.is_empty());
}

/// The reader's tie on one device and a provider's on another, to two items a third device
/// folds together without having seen either: the reader's shows.
#[tokio::test]
async fn a_fold_elsewhere_making_a_readers_and_a_providers_tie_one_shows_the_readers() {
    let (a, b, c) = (dev().await, dev().await, dev().await);
    for t in ["Chapter", "Chapter again", "Volume"] {
        item(&a.1, t).await;
    }
    mesh(&[&a, &b, &c]).await;
    tie(
        &a,
        "Chapter",
        "Volume",
        Some(1),
        Some("reader"),
        Source::User,
    )
    .await;
    tick();
    tie(
        &b,
        "Chapter again",
        "Volume",
        Some(2),
        Some("provider"),
        Source::Crossref,
    )
    .await;
    tick();
    fold(&c, "Chapter", "Chapter again").await;
    mesh(&[&a, &b, &c]).await;
    same(&[&a, &b, &c]).await;
    for d in [&a, &b, &c] {
        let v = shown(&d.1, "Volume").await;
        assert_eq!(v.len(), 1, "{v:?}");
        assert_eq!(v[0].2.as_deref(), Some("reader"));
    }
}

/// One device takes a provider's tie back; another folds its part with an item the reader tied
/// to the same whole. The reader's tie stays, in either order and either way of folding.
#[tokio::test]
async fn a_readers_tie_a_fold_moves_onto_a_pair_taken_back_elsewhere_stays() {
    for (from, into) in [("Chapter", "Chapter again"), ("Chapter again", "Chapter")] {
        for remove_first in [true, false] {
            let (a, b, c) = (dev().await, dev().await, dev().await);
            for t in ["Chapter", "Chapter again", "Volume"] {
                item(&a.1, t).await;
            }
            tie(
                &a,
                "Chapter",
                "Volume",
                Some(1),
                Some("provider"),
                Source::Crossref,
            )
            .await;
            tie(
                &a,
                "Chapter again",
                "Volume",
                Some(2),
                Some("reader"),
                Source::User,
            )
            .await;
            mesh(&[&a, &b, &c]).await;
            if remove_first {
                assert!(untie(&a, "Chapter", "Volume").await);
                tick();
                fold(&b, from, into).await;
            } else {
                fold(&b, from, into).await;
                tick();
                assert!(untie(&a, "Chapter", "Volume").await);
            }
            let (ca, cb) = (take(&a).await, take(&b).await);
            give(&b, &ca).await;
            give(&a, &cb).await;
            give(&c, &cb).await;
            give(&c, &ca).await;
            mesh(&[&a, &b, &c]).await;
            same(&[&a, &b, &c]).await;
            for d in [&a, &b, &c] {
                let v = shown(&d.1, "Volume").await;
                assert_eq!(
                    v.len(),
                    1,
                    "{from} into {into}, remove_first {remove_first}: {v:?}"
                );
                assert_eq!(v[0].2.as_deref(), Some("reader"));
            }
        }
    }
}

/// A local id freed by a deletion and given to another book: ties of the new book are its own,
/// whether or not the deletion was collected first.
#[tokio::test]
async fn a_local_id_given_again_to_another_book_ties_only_the_new_book() {
    for collect_between in [false, true] {
        let (a, b) = (dev().await, dev().await);
        let w = item(&a.1, "Volume").await;
        let p = item(&a.1, "Chapter").await;
        a.1.set_part_of(p, w, Some(1), Some("old"), Source::User)
            .await
            .unwrap();
        mesh(&[&a, &b]).await;
        a.1.delete_book(p).await.unwrap();
        let pending = if collect_between {
            take(&a).await
        } else {
            Vec::new()
        };
        let q = item(&a.1, "Preface").await;
        a.1.set_part_of(q, w, None, None, Source::User)
            .await
            .unwrap();
        let r = item(&a.1, "Epigraph").await;
        a.1.set_part_of(r, q, Some(3), None, Source::User)
            .await
            .unwrap();
        if collect_between {
            give(&b, &pending).await;
        }
        mesh(&[&a, &b]).await;
        let rows = same(&[&a, &b]).await;
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(
            rows.iter()
                .any(|t| t.0 == "Preface" && t.2 == "Volume" && t.3.is_none() && t.4.is_none()),
            "{rows:?}"
        );
    }
}

/// A tie whose two items each stand for many folded together arrives whole and takes a later
/// edit.
#[tokio::test]
async fn a_tie_between_two_items_each_folded_many_times_arrives_and_takes_edits() {
    for (parts, wholes) in [(8, 8), (34, 33)] {
        let (a, b) = (dev().await, dev().await);
        item(&a.1, "Volume").await;
        item(&a.1, "Chapter").await;
        for i in 0..wholes {
            item(&a.1, &format!("Volume copy {i}")).await;
        }
        for i in 0..parts {
            item(&a.1, &format!("Chapter copy {i}")).await;
        }
        tie(
            &a,
            "Chapter copy 0",
            "Volume copy 0",
            Some(1),
            Some("early"),
            Source::User,
        )
        .await;
        mesh(&[&a, &b]).await;
        let mut w = "Volume".to_string();
        let mut p = "Chapter".to_string();
        for i in 0..wholes {
            w = fold(&a, &format!("Volume copy {i}"), &w).await;
        }
        for i in 0..parts {
            p = fold(&a, &format!("Chapter copy {i}"), &p).await;
        }
        let changes = take(&a).await;
        give(&b, &changes).await;
        assert_eq!(raw(&b.1).await.len(), 1);
        tie(&b, &p, &w, Some(9), Some("late"), Source::User).await;
        mesh(&[&a, &b]).await;
        let rows = same(&[&a, &b]).await;
        assert_eq!(rows.len(), 1, "{parts}x{wholes}");
        assert_eq!(rows[0].3, Some(9));
    }
}

/// Two items each tied to a third by one source and folded together keep the row of the item
/// that stays, as a part and as a whole: on the folding device, then everywhere. Which book row
/// stays is the fold's to choose; it takes the details of the one folded into.
#[tokio::test]
async fn a_fold_keeps_the_row_of_the_item_that_stays_where_both_held_one() {
    for (from, into) in [("Chapter", "Chapter again"), ("Chapter again", "Chapter")] {
        let (a, b, c) = (dev().await, dev().await, dev().await);
        for t in ["Chapter", "Chapter again", "Volume", "Verse"] {
            item(&a.1, t).await;
        }
        tie(&a, "Chapter", "Volume", Some(1), Some("1-5"), Source::User).await;
        tie(
            &a,
            "Chapter again",
            "Volume",
            Some(2),
            Some("9"),
            Source::User,
        )
        .await;
        tie(&a, "Verse", "Chapter", Some(3), Some("x"), Source::User).await;
        tie(
            &a,
            "Verse",
            "Chapter again",
            Some(4),
            Some("z"),
            Source::User,
        )
        .await;
        mesh(&[&a, &b, &c]).await;
        let chapter = id_of(&b.1, "Chapter").await;
        let (f, i) = (id_of(&b.1, from).await, id_of(&b.1, into).await);
        let remains = b.1.merge_books(f, i).await.unwrap().remains;
        let stays = title_of(&b.1, remains).await;
        assert_eq!(stays, into);
        let ((place, locator), (verse, line)) = if remains == chapter {
            ((1, "1-5"), (3, "x"))
        } else {
            ((2, "9"), (4, "z"))
        };
        let row = |part: &str, whole: &str, position: i64, locator: &str| -> Tie {
            (
                part.into(),
                "part-of".into(),
                whole.into(),
                Some(position),
                Some(locator.into()),
                "user".into(),
            )
        };
        let kept = vec![
            row(&stays, "Volume", place, locator),
            row("Verse", &stays, verse, line),
        ];
        assert_eq!(raw(&b.1).await, kept, "folded {from} into {into}");
        mesh(&[&a, &b, &c]).await;
        assert_eq!(same(&[&a, &b, &c]).await, kept, "folded {from} into {into}");
    }
}

/// A tie said again with only its locator changed changes, on every device.
#[tokio::test]
async fn a_ties_locator_changed_alone_changes_everywhere() {
    let (a, b, c) = (dev().await, dev().await, dev().await);
    for t in ["Chapter", "Volume"] {
        item(&a.1, t).await;
    }
    tie(&a, "Chapter", "Volume", Some(1), Some("1-5"), Source::User).await;
    mesh(&[&a, &b, &c]).await;
    assert!(tie(&b, "Chapter", "Volume", Some(1), Some("6-9"), Source::User).await);
    mesh(&[&a, &b, &c]).await;
    let rows = same(&[&a, &b, &c]).await;
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].3, rows[0].4.as_deref()), (Some(1), Some("6-9")));
}

/// A tie's place and its locator go together: the place edited on one device and the locator
/// later on another, the later edit's pair is the tie everywhere, whichever arrives first.
#[tokio::test]
async fn a_place_and_a_locator_edited_apart_go_together() {
    for later_first in [false, true] {
        let (a, b, c) = (dev().await, dev().await, dev().await);
        for t in ["Chapter", "Volume"] {
            item(&a.1, t).await;
        }
        tie(&a, "Chapter", "Volume", Some(1), Some("1-5"), Source::User).await;
        mesh(&[&a, &b, &c]).await;
        tie(&a, "Chapter", "Volume", Some(2), Some("1-5"), Source::User).await;
        tick();
        tie(&b, "Chapter", "Volume", Some(1), Some("6-9"), Source::User).await;
        let (ca, cb) = (take(&a).await, take(&b).await);
        give(&b, &ca).await;
        give(&a, &cb).await;
        if later_first {
            give(&c, &cb).await;
            give(&c, &ca).await;
        } else {
            give(&c, &ca).await;
            give(&c, &cb).await;
        }
        mesh(&[&a, &b, &c]).await;
        let rows = same(&[&a, &b, &c]).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(
            (rows[0].3, rows[0].4.as_deref()),
            (Some(1), Some("6-9")),
            "later first {later_first}"
        );
    }
}
