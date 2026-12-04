//! Items' identifiers and details between two devices.

use fongo_sync_client::Apply;
use fongo_sync_sqlite::Replica;
use sqlx::Connection;

use super::Receiver;
use super::book_fold_tests::{everywhere, third};
use super::tests::{Side, exchange, installed_pair, outbox, settle};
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

async fn the_book(s: &Storage) -> i64 {
    sqlx::query_scalar("SELECT id FROM books")
        .fetch_one(s.pool())
        .await
        .unwrap()
}

async fn volume(s: &Storage) -> Option<(String, String)> {
    let f = s.item_field(the_book(s).await, "volume").await.unwrap()?;
    Some((f.value, f.source))
}

/// The kind the book shows and who said it, or cleared it.
async fn kind(s: &Storage) -> (Option<String>, Option<String>) {
    let id = the_book(s).await;
    let book = s.get_book(id).await.unwrap().unwrap();
    let kind = book.shown_kind().map(str::to_string);
    (kind, s.field_source(id, "kind").await.unwrap())
}

async fn say_kind(s: &Storage, kind: &str, source: Source) {
    let book = Book {
        kind: Some(kind.into()),
        ..Default::default()
    };
    s.enrich_book(the_book(s).await, &book, Some(source))
        .await
        .unwrap();
}

async fn set_volume(s: &Storage, value: &str, source: Source) -> bool {
    s.set_item_field(the_book(s).await, "volume", value, source)
        .await
        .unwrap()
}

async fn clear_volume(s: &Storage) {
    assert!(
        s.clear_item_field(the_book(s).await, "volume")
            .await
            .unwrap()
    );
}

async fn clear_kind(s: &Storage) {
    assert!(s.clear_item_kind(the_book(s).await).await.unwrap());
}

/// Far enough on that a write here is later than one just made on the other device.
async fn later() {
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
}

/// Two devices holding Middlemarch with Crossref's volume `1` and the reader's kind `essay`.
async fn pair_with_details() -> ((Replica, Storage), (Replica, Storage)) {
    let ((ra, a), (rb, b)) = installed_pair().await;
    book(&a, "Middlemarch", None).await;
    set_volume(&a, "1", Source::Crossref).await;
    say_kind(&a, "essay", Source::User).await;
    assert!(settle((&ra, &a), (&rb, &b)).await.is_empty());
    assert_eq!(volume(&b).await, Some(("1".into(), "crossref".into())));
    assert_eq!(kind(&b).await, (Some("essay".into()), Some("user".into())));
    ((ra, a), (rb, b))
}

async fn both<T: PartialEq + std::fmt::Debug>(
    a: Side<'_>,
    b: Side<'_>,
    read: impl AsyncFn(&Storage) -> T,
) -> T {
    assert!(settle(a, b).await.is_empty());
    let (on_a, on_b) = (read(a.1).await, read(b.1).await);
    assert_eq!(on_a, on_b, "the two devices disagree");
    on_a
}

/// A detail and a kind the reader clears on one device are cleared on the other too, as the
/// reader's: no provider's value is shown there.
#[tokio::test]
async fn a_cleared_detail_and_kind_are_cleared_on_the_other_device() {
    let ((ra, a), (rb, b)) = pair_with_details().await;
    clear_volume(&a).await;
    clear_kind(&a).await;
    exchange((&ra, &a), (&rb, &b)).await;
    assert!(b.item_fields(the_book(&b).await).await.unwrap().is_empty());
    assert_eq!(kind(&b).await, (None, Some("user".into())));

    assert!(set_volume(&b, "3", Source::Crossref).await);
    say_kind(&b, "book", Source::OpenLibrary).await;
    assert_eq!(volume(&b).await, None);
    assert_eq!(kind(&b).await, (None, Some("user".into())));
}

/// A detail cleared on one device and given by the reader later on the other, before it heard
/// of the clearing, is the reader's later value on both.
#[tokio::test]
async fn a_detail_cleared_then_given_later_elsewhere_is_the_later_value() {
    let ((ra, a), (rb, b)) = pair_with_details().await;
    clear_volume(&a).await;
    later().await;
    assert!(set_volume(&b, "2", Source::User).await);
    assert_eq!(
        both((&ra, &a), (&rb, &b), volume).await,
        Some(("2".into(), "user".into()))
    );
}

/// A detail the reader gives on one device and clears later on the other is cleared on both,
/// and no provider's value is shown again.
#[tokio::test]
async fn a_detail_given_then_cleared_later_elsewhere_is_cleared() {
    let ((ra, a), (rb, b)) = pair_with_details().await;
    assert!(set_volume(&b, "2", Source::User).await);
    later().await;
    clear_volume(&a).await;
    assert_eq!(both((&ra, &a), (&rb, &b), volume).await, None);
    assert!(set_volume(&a, "3", Source::Crossref).await);
    assert!(set_volume(&b, "3", Source::Crossref).await);
    assert_eq!(both((&ra, &a), (&rb, &b), volume).await, None);
}

/// A provider's value written on a device that has not yet heard of a clearing, or of a
/// reader's value, made earlier elsewhere is the providers' and never the reader's: the
/// reader's say is shown on both.
#[tokio::test]
async fn a_readers_say_holds_against_a_providers_value_given_later_elsewhere() {
    let ((ra, a), (rb, b)) = pair_with_details().await;
    clear_volume(&a).await;
    later().await;
    assert!(set_volume(&b, "3", Source::Crossref).await);
    assert_eq!(both((&ra, &a), (&rb, &b), volume).await, None);

    let ((ra, a), (rb, b)) = pair_with_details().await;
    assert!(set_volume(&a, "2", Source::User).await);
    later().await;
    assert!(set_volume(&b, "3", Source::Crossref).await);
    assert_eq!(
        both((&ra, &a), (&rb, &b), volume).await,
        Some(("2".into(), "user".into()))
    );
}

/// A kind cleared on one device and said by the reader later on the other is the reader's
/// later kind on both, kept against a provider's.
#[tokio::test]
async fn a_kind_cleared_then_said_later_elsewhere_is_the_later_kind() {
    let ((ra, a), (rb, b)) = pair_with_details().await;
    clear_kind(&a).await;
    later().await;
    say_kind(&b, "article", Source::User).await;
    let article = (Some("article".into()), Some("user".into()));
    assert_eq!(both((&ra, &a), (&rb, &b), kind).await, article);
    say_kind(&a, "book", Source::OpenLibrary).await;
    say_kind(&b, "book", Source::OpenLibrary).await;
    assert_eq!(both((&ra, &a), (&rb, &b), kind).await, article);
}

/// A kind the reader says on one device and clears later on the other is cleared on both, and
/// no provider says one again.
#[tokio::test]
async fn a_kind_said_then_cleared_later_elsewhere_is_cleared() {
    let ((ra, a), (rb, b)) = pair_with_details().await;
    say_kind(&b, "article", Source::User).await;
    later().await;
    clear_kind(&a).await;
    let cleared = (None, Some("user".into()));
    assert_eq!(both((&ra, &a), (&rb, &b), kind).await, cleared);
    say_kind(&a, "book", Source::OpenLibrary).await;
    assert_eq!(both((&ra, &a), (&rb, &b), kind).await, cleared);
}

/// A kind cleared on one device stays cleared when a provider later says one on the other,
/// which held the reader's kind and so did not show it.
#[tokio::test]
async fn a_kind_cleared_then_given_by_a_provider_elsewhere_stays_cleared() {
    let ((ra, a), (rb, b)) = pair_with_details().await;
    clear_kind(&a).await;
    later().await;
    say_kind(&b, "book", Source::OpenLibrary).await;
    assert_eq!(
        both((&ra, &a), (&rb, &b), kind).await,
        (None, Some("user".into()))
    );
}

async fn reset_volume(s: &Storage) {
    s.reset_item_field(the_book(s).await, "volume")
        .await
        .unwrap();
}

async fn reset_kind(s: &Storage) {
    s.reset_item_kind(the_book(s).await).await.unwrap();
}

/// The volume as this device holds the reader's say on it: `None` where there is no row,
/// `Some(None)` where the reader gave it back.
async fn said_volume(s: &Storage) -> Option<Option<String>> {
    sqlx::query_scalar(
        "SELECT value FROM item_reader_values WHERE book_id = ? AND field = 'volume'",
    )
    .bind(the_book(s).await)
    .fetch_optional(s.pool())
    .await
    .unwrap()
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Act {
    Reader(&'static str),
    Clear,
    Reset,
    Provider(&'static str, Source),
}

async fn act(s: &Storage, act: Act) {
    match act {
        Act::Reader(v) => assert!(set_volume(s, v, Source::User).await),
        Act::Clear => {
            s.clear_item_field(the_book(s).await, "volume")
                .await
                .unwrap();
        }
        Act::Reset => reset_volume(s).await,
        Act::Provider(v, source) => assert!(set_volume(s, v, source).await),
    }
}

/// What devices sent, in the order a server received it, and how much of it each has read.
struct Log<'a> {
    sides: [Side<'a>; 3],
    sent: Vec<(usize, Vec<fongo_sync_sqlite::core::Change>)>,
    read: [usize; 3],
}

impl<'a> Log<'a> {
    fn new(sides: [Side<'a>; 3]) -> Self {
        Log {
            sides,
            sent: Vec::new(),
            read: [0; 3],
        }
    }

    /// Device `i` syncs: it sends what it wrote, then reads what the others sent since it last
    /// read. Returns whether it sent anything.
    async fn sync(&mut self, i: usize) -> bool {
        let side = self.sides[i];
        let out = outbox(side).await;
        let sent = !out.changes.is_empty();
        if sent {
            self.sent.push((i, out.changes));
        }
        let mut conn = side.1.pool().acquire().await.unwrap();
        side.0.acknowledge(&mut conn, out.through).await.unwrap();
        drop(conn);
        for (from, changes) in &self.sent[self.read[i]..] {
            if *from != i {
                let got = super::receive(side.1, side.0, changes).await.unwrap();
                assert!(got.applied.held.is_empty(), "{:?}", got.applied.held);
            }
        }
        self.read[i] = self.sent.len();
        sent
    }

    /// Every device syncs in turn until none has anything to send.
    async fn settle(&mut self) {
        for _ in 0..6 {
            let mut sent = false;
            for i in 0..3 {
                sent |= self.sync(i).await;
            }
            if !sent {
                return;
            }
        }
        panic!("the libraries kept sending changes");
    }
}

/// Three devices holding Crossref's volume `1` make `acts` in turn, each act on any of them and
/// later than the one before, and their changes reach a server in several orders: every device
/// ends with `expect`, the reader's last say, or the providers' value where the reader gave it
/// back or said nothing.
async fn three_devices_end_with(acts: [Act; 3], expect: Option<(&str, &str)>) {
    let expect = expect.map(|(v, s)| (v.to_string(), s.to_string()));
    // Each device makes each act once.
    for on in [[0, 1, 2], [1, 2, 0], [2, 0, 1]] {
        for first in [None, Some([0, 1]), Some([1, 2]), Some([2, 0])] {
            let ((ra, a), (rb, b)) = installed_pair().await;
            let (rc, c) = third().await;
            let sides: [Side<'_>; 3] = [(&ra, &a), (&rb, &b), (&rc, &c)];
            book(&a, "Middlemarch", None).await;
            set_volume(&a, "1", Source::Crossref).await;
            everywhere(&sides).await;
            for (i, step) in acts.iter().enumerate() {
                act(sides[on[i]].1, *step).await;
                later().await;
            }
            let mut log = Log::new(sides);
            if let Some([x, y]) = first {
                // The devices that made two of the acts sync with each other first.
                log.sync(on[x]).await;
                log.sync(on[y]).await;
                log.sync(on[x]).await;
            }
            log.settle().await;
            let case = format!("acts on {on:?}, acts {first:?} first");
            for side in sides {
                assert_eq!(volume(side.1).await, expect, "{case}");
                assert!(outbox(side).await.changes.is_empty(), "{case}: quiet");
            }
        }
    }
}

#[tokio::test]
async fn three_devices_end_with_a_later_correction_made_elsewhere() {
    use Act::*;
    let acts = [Reader("2"), Provider("3", Source::Crossref), Reader("5")];
    three_devices_end_with(acts, Some(("5", "user"))).await;
}

#[tokio::test]
async fn three_devices_end_with_the_readers_value_over_providers_after_it() {
    use Act::*;
    let acts = [
        Reader("2"),
        Provider("3", Source::Crossref),
        Provider("4", Source::OpenLibrary),
    ];
    three_devices_end_with(acts, Some(("2", "user"))).await;
}

#[tokio::test]
async fn three_devices_end_with_the_readers_value_over_providers_around_it() {
    use Act::*;
    let acts = [
        Provider("3", Source::Crossref),
        Reader("2"),
        Provider("4", Source::OpenLibrary),
    ];
    three_devices_end_with(acts, Some(("2", "user"))).await;
}

#[tokio::test]
async fn three_devices_end_with_a_clearing_over_providers_after_it() {
    use Act::*;
    let acts = [
        Clear,
        Provider("3", Source::Crossref),
        Provider("4", Source::OpenLibrary),
    ];
    three_devices_end_with(acts, None).await;
}

#[tokio::test]
async fn three_devices_end_with_a_clearing_made_elsewhere() {
    use Act::*;
    let acts = [Reader("2"), Clear, Provider("3", Source::Crossref)];
    three_devices_end_with(acts, None).await;
}

#[tokio::test]
async fn three_devices_end_with_the_providers_value_given_back_after_a_clearing() {
    use Act::*;
    let acts = [Clear, Provider("3", Source::Crossref), Reset];
    three_devices_end_with(acts, Some(("3", "crossref"))).await;
}

#[tokio::test]
async fn three_devices_end_with_an_edit_made_after_a_giving_back() {
    use Act::*;
    let acts = [Reader("2"), Reset, Reader("5")];
    three_devices_end_with(acts, Some(("5", "user"))).await;
}

/// A detail the reader gives where the book had none, and a provider's given later or earlier
/// on the other device, whichever device's changes travel first: the reader's on both.
#[tokio::test]
async fn a_readers_first_value_holds_against_a_providers_in_every_order() {
    for readers_first in [true, false] {
        for readers_device_sends_first in [true, false] {
            let ((ra, a), (rb, b)) = installed_pair().await;
            book(&a, "Middlemarch", None).await;
            assert!(settle((&ra, &a), (&rb, &b)).await.is_empty());
            if readers_first {
                assert!(set_volume(&a, "2", Source::User).await);
                later().await;
                assert!(set_volume(&b, "3", Source::Crossref).await);
            } else {
                assert!(set_volume(&b, "3", Source::Crossref).await);
                later().await;
                assert!(set_volume(&a, "2", Source::User).await);
            }
            let (first, second) = if readers_device_sends_first {
                ((&ra, &a), (&rb, &b))
            } else {
                ((&rb, &b), (&ra, &a))
            };
            assert_eq!(
                both(first, second, volume).await,
                Some(("2".into(), "user".into())),
                "reader first {readers_first}, reader's device sends first \
                 {readers_device_sends_first}"
            );
        }
    }
}

/// A giving back and an edit elsewhere: the later is the reader's say on both, and a giving
/// back arrives as one, not as a clearing.
#[tokio::test]
async fn a_giving_back_and_an_edit_elsewhere_end_with_the_later() {
    let ((ra, a), (rb, b)) = pair_with_details().await;
    assert!(set_volume(&a, "2", Source::User).await);
    assert!(settle((&ra, &a), (&rb, &b)).await.is_empty());
    reset_volume(&a).await;
    later().await;
    assert!(set_volume(&b, "5", Source::User).await);
    assert_eq!(
        both((&ra, &a), (&rb, &b), volume).await,
        Some(("5".into(), "user".into()))
    );

    let ((ra, a), (rb, b)) = pair_with_details().await;
    assert!(set_volume(&b, "5", Source::User).await);
    later().await;
    reset_volume(&a).await;
    assert_eq!(
        both((&ra, &a), (&rb, &b), volume).await,
        Some(("1".into(), "crossref".into()))
    );
    assert_eq!(both((&ra, &a), (&rb, &b), said_volume).await, Some(None));

    let ((ra, a), (rb, b)) = pair_with_details().await;
    reset_kind(&a).await;
    later().await;
    say_kind(&b, "article", Source::User).await;
    assert_eq!(
        both((&ra, &a), (&rb, &b), kind).await,
        (Some("article".into()), Some("user".into()))
    );
    later().await;
    reset_kind(&b).await;
    assert_eq!(both((&ra, &a), (&rb, &b), kind).await, (None, None));
}

/// A clearing or a giving back made on a device that holds no say on the detail is still the
/// reader's later act, and outranks an edit made earlier elsewhere that had not arrived.
#[tokio::test]
async fn a_clearing_or_giving_back_where_nothing_was_said_outranks_an_earlier_edit() {
    for clear in [true, false] {
        let ((ra, a), (rb, b)) = installed_pair().await;
        book(&a, "Middlemarch", None).await;
        assert!(settle((&ra, &a), (&rb, &b)).await.is_empty());
        assert!(set_volume(&a, "2", Source::User).await);
        later().await;
        if clear {
            assert!(
                !b.clear_item_field(the_book(&b).await, "volume")
                    .await
                    .unwrap()
            );
        } else {
            reset_volume(&b).await;
        }
        assert_eq!(
            both((&ra, &a), (&rb, &b), volume).await,
            None,
            "clear: {clear}"
        );
    }
}

/// Two libraries installed before the reader's layer, holding the reader's volume and kind as
/// they were kept then, upgrade: each back-fills the reader's layer from its own rows, and the
/// two agree with nothing held. What a provider gives later is the providers' and is shown
/// once the reader gives the field back, before or after it arrives.
#[tokio::test]
async fn an_upgrade_back_fills_the_readers_layer_and_a_giving_back_shows_the_providers() {
    for reset_first in [true, false] {
        let (a, b) = (
            Storage::open("sqlite::memory:").await.unwrap(),
            Storage::open("sqlite::memory:").await.unwrap(),
        );
        let (oa, ob) = (before_reader_values(), before_reader_values());
        for (s, r) in [(&a, &oa), (&b, &ob)] {
            r.install(&mut s.pool().acquire().await.unwrap())
                .await
                .unwrap();
        }
        book(&a, "Middlemarch", None).await;
        let id = the_book(&a).await;
        for sql in [
            "INSERT INTO item_fields (book_id, field, value, source, fetched_at)
             VALUES (?1, 'volume', '2', 'user', 100)",
            "UPDATE books SET kind = 'essay' WHERE id = ?1",
            "INSERT INTO field_provenance (book_id, field, source, fetched_at)
             VALUES (?1, 'kind', 'user', 100)",
        ] {
            sqlx::query(sql).bind(id).execute(a.pool()).await.unwrap();
        }
        assert!(settle((&oa, &a), (&ob, &b)).await.is_empty());
        for s in [&a, &b] {
            back_fill(s).await;
        }
        let (na, nb) = (super::replica().unwrap(), super::replica().unwrap());
        for (s, r) in [(&a, &na), (&b, &nb)] {
            r.install(&mut s.pool().acquire().await.unwrap())
                .await
                .unwrap();
        }
        let case = format!("reset first: {reset_first}");
        assert_eq!(
            both((&na, &a), (&nb, &b), volume).await,
            Some(("2".into(), "user".into())),
            "{case}"
        );
        assert_eq!(
            both((&na, &a), (&nb, &b), kind).await,
            (Some("essay".into()), Some("user".into())),
            "{case}"
        );
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM item_reader_values")
            .fetch_one(b.pool())
            .await
            .unwrap();
        assert_eq!(rows, 2, "{case}");

        if reset_first {
            reset_volume(&a).await;
            reset_kind(&a).await;
            assert_eq!(both((&na, &a), (&nb, &b), volume).await, None, "{case}");
            assert_eq!(
                both((&na, &a), (&nb, &b), kind).await,
                (None, None),
                "{case}"
            );
            later().await;
        }
        assert!(set_volume(&b, "3", Source::Crossref).await);
        say_kind(&b, "article", Source::Crossref).await;
        if !reset_first {
            assert_eq!(
                both((&na, &a), (&nb, &b), volume).await,
                Some(("2".into(), "user".into())),
                "{case}"
            );
            later().await;
            reset_volume(&a).await;
            reset_kind(&a).await;
        }
        assert_eq!(
            both((&na, &a), (&nb, &b), volume).await,
            Some(("3".into(), "crossref".into())),
            "{case}"
        );
        assert_eq!(
            both((&na, &a), (&nb, &b), kind).await,
            (Some("article".into()), Some("crossref".into())),
            "{case}"
        );
    }
}

/// The registry before the reader's layer.
fn before_reader_values() -> Replica {
    let collections: Vec<_> = super::registry()
        .unwrap()
        .collections()
        .iter()
        .filter(|c| c.name != "item_reader_values")
        .cloned()
        .collect();
    Replica::new(fongo_sync_sqlite::Registry::new(collections).unwrap())
}

/// The back-fill of the migration that added the reader's layer, run again on `s`.
async fn back_fill(s: &Storage) {
    let migration = include_str!("../../migrations/0055_item_reader_values.sql");
    for statement in migration
        .split(';')
        .filter(|s| s.contains("INSERT INTO item_reader_values"))
    {
        sqlx::query(statement).execute(s.pool()).await.unwrap();
    }
}

/// The reader's value on one device and a provider's later on the other, on one of two books
/// the other device then gives one DOI, so they are joined in the sync that brings the
/// values: the reader's is shown on both devices, whichever sends first.
#[tokio::test]
async fn a_readers_value_holds_through_a_join_made_in_the_sync() {
    for on_second in [false, true] {
        for readers_first in [true, false] {
            let ((ra, a), (rb, b)) = installed_pair().await;
            let first = book(&a, "Middlemarch", None).await;
            let second = book(&a, "Middlemarch", Some("9780141439549")).await;
            let target = if on_second { second } else { first };
            a.set_item_field(target, "volume", "1", Source::Crossref)
                .await
                .unwrap();
            assert!(settle((&ra, &a), (&rb, &b)).await.is_empty());
            let on_b: Vec<i64> = sqlx::query_scalar("SELECT id FROM books ORDER BY id")
                .fetch_all(b.pool())
                .await
                .unwrap();
            assert!(
                a.set_item_field(target, "volume", "2", Source::User)
                    .await
                    .unwrap()
            );
            later().await;
            assert!(
                b.set_item_field(
                    on_b[usize::from(on_second)],
                    "volume",
                    "3",
                    Source::Crossref
                )
                .await
                .unwrap()
            );
            for id in &on_b {
                b.link_item_identifier(*id, "doi", "10.5555/same", Source::Crossref)
                    .await
                    .unwrap();
            }
            let (one, other) = if readers_first {
                ((&ra, &a), (&rb, &b))
            } else {
                ((&rb, &b), (&ra, &a))
            };
            for _ in 0..6 {
                let mut moved = false;
                for (from, to) in [(one, other), (other, one)] {
                    moved |= arrive(from, to).await || !outbox(from).await.changes.is_empty();
                }
                if !moved {
                    break;
                }
            }
            let case = format!("on the second: {on_second}, reader's first: {readers_first}");
            let mut seen = Vec::new();
            for s in [&a, &b] {
                let mut shown = Vec::new();
                let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM books ORDER BY id")
                    .fetch_all(s.pool())
                    .await
                    .unwrap();
                for id in ids {
                    if let Some(f) = s.item_field(id, "volume").await.unwrap() {
                        shown.push((f.value, f.source));
                    }
                }
                seen.push(shown);
            }
            assert_eq!(seen[0], seen[1], "{case}");
            assert_eq!(seen[0], [("2".to_string(), "user".to_string())], "{case}");
        }
    }
}

/// The reader's value on one book, dated by a clock an hour ahead, arrives on the other device,
/// where the reader corrects it on another book of the same item; the two are joined in the
/// sync that brings the correction: the correction is shown on both devices.
#[tokio::test]
async fn a_correction_outlives_a_say_from_a_clock_ahead_through_a_join_in_the_sync() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let held = book(&a, "Middlemarch", None).await;
    book(&a, "Middlemarch", Some("9780141439549")).await;
    let ahead = time::OffsetDateTime::now_utc().unix_timestamp() * 1000 + 3_600_000;
    sqlx::query(
        "INSERT INTO item_reader_values (book_id, field, value, set_at)
         VALUES (?, 'volume', '2', ?)",
    )
    .bind(held)
    .bind(ahead)
    .execute(a.pool())
    .await
    .unwrap();
    assert!(settle((&ra, &a), (&rb, &b)).await.is_empty());
    let held_on_b = async |held: bool| -> i64 {
        sqlx::query_scalar("SELECT id FROM books WHERE (isbn_13 IS NULL) = ?")
            .bind(held)
            .fetch_one(b.pool())
            .await
            .unwrap()
    };
    let on_b = [held_on_b(true).await, held_on_b(false).await];
    assert_eq!(
        b.item_field(on_b[0], "volume")
            .await
            .unwrap()
            .map(|f| f.value),
        Some("2".into())
    );
    later().await;
    b.set_item_field(on_b[1], "volume", "3", Source::User)
        .await
        .unwrap();
    for id in &on_b {
        b.link_item_identifier(*id, "doi", "10.5555/same", Source::Crossref)
            .await
            .unwrap();
    }
    for _ in 0..6 {
        let mut moved = false;
        for (from, to) in [((&rb, &b), (&ra, &a)), ((&ra, &a), (&rb, &b))] {
            moved |= arrive(from, to).await || !outbox(from).await.changes.is_empty();
        }
        if !moved {
            break;
        }
    }
    for s in [&a, &b] {
        let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM books ORDER BY id")
            .fetch_all(s.pool())
            .await
            .unwrap();
        assert_eq!(ids.len(), 1, "joined");
        let shown = s.item_field(ids[0], "volume").await.unwrap().unwrap();
        assert_eq!((shown.value, shown.source), ("3".into(), "user".into()));
    }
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
        a.link_item_identifier(id, "doi", "10.5555/felix", Source::Crossref)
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

/// One book given its ISBN-10 on one device and its ISBN-13 on the other is one book on both
/// once they sync.
#[tokio::test]
async fn a_book_given_one_isbn_in_a_form_on_each_device_is_one_after_a_sync() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    a.upsert_book(
        &Book {
            title: Some("Middlemarch".into()),
            isbn_10: Some("0-14-143954-8".into()),
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap();
    book(&b, "Middlemarch", Some("9780141439549")).await;
    sync_both((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        let held: Vec<(Option<String>, Option<String>)> =
            sqlx::query_as("SELECT isbn_10, isbn_13 FROM books")
                .fetch_all(s.pool())
                .await
                .unwrap();
        assert_eq!(
            held,
            [(Some("0-14-143954-8".into()), Some("9780141439549".into()))]
        );
    }
}

/// Books newly sharing an ISBN, in either form, that are not made one, since their titles
/// differ, are told of as duplicates arriving, once; a pair arriving that is made one is not.
#[tokio::test]
async fn an_unjoined_pair_sharing_an_isbn_is_told_of_as_arriving() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    book(&a, "Middlemarch", Some("9780141439549")).await;
    let romola = book(&a, "Romola", None).await;
    assert!(!arrive((&ra, &a), (&rb, &b)).await);
    let isbn_10 = |isbn: &str| Book {
        isbn_10: Some(isbn.into()),
        ..Default::default()
    };
    a.enrich_book(romola, &isbn_10("0141439548"), Some(Source::User))
        .await
        .unwrap();
    assert!(
        arrive((&ra, &a), (&rb, &b)).await,
        "a pair newly sharing one"
    );
    a.enrich_book(
        romola,
        &Book {
            publisher: Some("Penguin".into()),
            ..Default::default()
        },
        Some(Source::User),
    )
    .await
    .unwrap();
    assert!(
        !arrive((&ra, &a), (&rb, &b)).await,
        "the pair was already told of"
    );

    book(&a, "Felix Holt", Some("9780140434354")).await;
    let again = book(&a, "Felix Holt", None).await;
    assert!(!arrive((&ra, &a), (&rb, &b)).await);
    a.enrich_book(again, &isbn_10("0140434356"), Some(Source::OpenLibrary))
        .await
        .unwrap();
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
    a.link_item_identifier(first, "doi", "10.5555/same", Source::Crossref)
        .await
        .unwrap();
    a.link_and_join(second, "doi", "10.5555/same", Source::Crossref)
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
            title: Some("Middlemarch".into()),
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

async fn highlight(s: &Storage, id: i64, text: &str) {
    s.insert_highlight(
        id,
        &crate::storage::NewHighlight {
            text: text.into(),
            chapter: None,
            page: None,
            pos0: None,
            pos1: None,
            ko_datetime: None,
            ko_datetime_updated: None,
            color: None,
            note: None,
            source: "manual".into(),
        },
    )
    .await
    .unwrap();
}

async fn by_title(s: &Storage, title: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM books WHERE title = ?")
        .bind(title)
        .fetch_one(s.pool())
        .await
        .unwrap()
}

/// Exchanges until both sides are quiet, each catching up after it receives, as syncs do.
async fn sync_both(a: Side<'_>, b: Side<'_>) {
    use super::settle_clashes;
    for _ in 0..3 {
        exchange(a, b).await;
        for side in [a, b] {
            settle_clashes(side.1, side.0).await.unwrap();
        }
    }
    exchange(a, b).await;
}

/// One device folds a book into another while both are in the library; the other, not yet
/// told, removes the book and a third and folds the third into it. The book the first device
/// kept, with what it holds, is in the library on both: a fold of removed books makes no mark
/// that would pass for knowing of the first fold.
#[tokio::test]
async fn a_fold_of_removed_books_never_hides_a_fold_that_kept_the_book() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let k = book(&a, "Middlemarch", None).await;
    let x = book(&a, "Middlemarch, kept", None).await;
    book(&a, "Middlemarch, gone", None).await;
    highlight(&a, x, "Kept with the fold.").await;
    exchange((&ra, &a), (&rb, &b)).await;

    a.merge_books(x, k).await.unwrap();
    let (k_on_b, y_on_b) = (
        by_title(&b, "Middlemarch").await,
        by_title(&b, "Middlemarch, gone").await,
    );
    b.remove_book(k_on_b, b.removal_now()).await.unwrap();
    b.remove_book(y_on_b, b.removal_now()).await.unwrap();
    b.merge_books(y_on_b, k_on_b).await.unwrap();
    sync_both((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM books")
            .fetch_all(s.pool())
            .await
            .unwrap();
        assert_eq!(ids.len(), 1);
        assert!(!is_removed(s, ids[0]).await, "shown");
        let texts: Vec<String> = s
            .list_highlights(ids[0])
            .await
            .unwrap()
            .into_iter()
            .map(|h| h.text)
            .collect();
        assert_eq!(texts, ["Kept with the fold."]);
    }
}

/// Two books in Recently deleted folded into one come back to the library, at once on the device
/// that folds and on the other once synced, whichever is kept and whether or not earlier folds
/// marked them: a fold always leaves its book shown.
#[tokio::test]
async fn folding_two_removed_books_brings_the_book_back() {
    for (marked, keep_first) in [(false, true), (false, false), (true, true), (true, false)] {
        let ((ra, a), (rb, b)) = installed_pair().await;
        let k = book(&a, "Middlemarch", None).await;
        let y = book(&a, "Romola", None).await;
        if marked {
            let into_k = book(&a, "Middlemarch, notes", None).await;
            a.merge_books(into_k, k).await.unwrap();
            let into_y = book(&a, "Romola, notes", None).await;
            a.merge_books(into_y, y).await.unwrap();
        }
        a.remove_book(y, a.removal_now()).await.unwrap();
        a.remove_book(k, a.removal_now()).await.unwrap();
        let (src, dst) = if keep_first { (y, k) } else { (k, y) };
        let remains = a.merge_books(src, dst).await.unwrap().remains;
        assert!(!is_removed(&a, remains).await, "shown where it was folded");
        sync_both((&ra, &a), (&rb, &b)).await;
        for s in [&a, &b] {
            let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM books")
                .fetch_all(s.pool())
                .await
                .unwrap();
            assert_eq!(ids.len(), 1, "marked {marked} keep first {keep_first}");
            assert!(
                !is_removed(s, ids[0]).await,
                "marked {marked} keep first {keep_first}"
            );
        }
    }
}

/// Removed, brought back by hand, folded with a book in the library, then removed again: it
/// stays removed.
#[tokio::test]
async fn a_book_removed_after_its_fold_stays_removed() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let k = book(&a, "Middlemarch", None).await;
    let other = book(&a, "Middlemarch, notes", None).await;
    a.remove_book(k, a.removal_now()).await.unwrap();
    a.restore_book(k).await.unwrap();
    let remains = a.merge_books(other, k).await.unwrap().remains;
    a.remove_book(remains, a.removal_now()).await.unwrap();
    sync_both((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        let id: i64 = sqlx::query_scalar("SELECT id FROM books")
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert!(is_removed(s, id).await);
    }
}

async fn marks_of_the_one_book(s: &Storage) -> Vec<String> {
    let id: i64 = sqlx::query_scalar("SELECT id FROM books")
        .fetch_one(s.pool())
        .await
        .unwrap();
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM book_folds")
        .fetch_one(s.pool())
        .await
        .unwrap();
    let mut marks: Vec<String> =
        sqlx::query_scalar("SELECT mark FROM book_folds WHERE book_id = ?")
            .bind(id)
            .fetch_all(s.pool())
            .await
            .unwrap();
    assert_eq!(
        usize::try_from(total).unwrap(),
        marks.len(),
        "every mark on the one book"
    );
    marks.sort();
    marks
}

/// The folds of two books, made on two devices, are the one book's once the two are folded:
/// on the device that folds them, by moving its rows, and on the other, as sync makes the two
/// records one.
#[tokio::test]
async fn the_folds_of_two_books_made_one_are_the_one_books() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let k = book(&a, "Middlemarch", None).await;
    book(&a, "Romola", None).await;
    exchange((&ra, &a), (&rb, &b)).await;
    let into_k = book(&a, "Middlemarch, notes", None).await;
    a.merge_books(into_k, k).await.unwrap();
    let romola_on_b = by_title(&b, "Romola").await;
    let into_romola = book(&b, "Romola, notes", None).await;
    b.merge_books(into_romola, romola_on_b).await.unwrap();
    sync_both((&ra, &a), (&rb, &b)).await;

    let romola = by_title(&a, "Romola").await;
    a.merge_books(romola, k).await.unwrap();
    sync_both((&ra, &a), (&rb, &b)).await;
    let on_a = marks_of_the_one_book(&a).await;
    assert_eq!(
        on_a.len(),
        3,
        "two folds made apart and the fold of the two"
    );
    assert_eq!(marks_of_the_one_book(&b).await, on_a);
}

/// A rescued book in Recently deleted, folded with a book in the library either way round, comes
/// back with its own ISBN again.
#[tokio::test]
async fn a_rescued_book_brought_back_by_a_fold_has_its_isbn_again() {
    for rescued_kept in [true, false] {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let rescued = book(&s, "Middlemarch", None).await;
        let live = book(&s, "Middlemarch, notes", None).await;
        sqlx::query(
            "UPDATE books SET held_isbn = '9780141439549', removed_at = 1, rescued_from = title
              WHERE id = ?",
        )
        .bind(rescued)
        .execute(s.pool())
        .await
        .unwrap();
        let (src, dst) = if rescued_kept {
            (live, rescued)
        } else {
            (rescued, live)
        };
        let remains = s.merge_books(src, dst).await.unwrap().remains;
        let got = s.get_book(remains).await.unwrap().unwrap();
        assert_eq!(
            got.isbn_13.as_deref(),
            Some("9780141439549"),
            "{rescued_kept}"
        );
        assert!(!s.is_removed(remains).await.unwrap());
        let held: Option<String> = sqlx::query_scalar("SELECT held_isbn FROM books WHERE id = ?")
            .bind(remains)
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert_eq!(held, None);
    }
}

/// A rescued book in Recently deleted folded with a book in the library that has an ISBN of its
/// own, either way round: the book keeps that ISBN, and holds the rescued one no longer.
#[tokio::test]
async fn a_rescued_book_folded_with_one_that_has_an_isbn_holds_none() {
    for rescued_kept in [true, false] {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let rescued = book(&s, "Middlemarch", None).await;
        let live = book(&s, "Middlemarch, notes", Some("9780140434644")).await;
        sqlx::query(
            "UPDATE books SET held_isbn = '9780141439549', removed_at = 1, rescued_from = title
              WHERE id = ?",
        )
        .bind(rescued)
        .execute(s.pool())
        .await
        .unwrap();
        let (src, dst) = if rescued_kept {
            (live, rescued)
        } else {
            (rescued, live)
        };
        let remains = s.merge_books(src, dst).await.unwrap().remains;
        let got = s.get_book(remains).await.unwrap().unwrap();
        assert_eq!(
            got.isbn_13.as_deref(),
            Some("9780140434644"),
            "{rescued_kept}"
        );
        let held: Option<String> = sqlx::query_scalar("SELECT held_isbn FROM books WHERE id = ?")
            .bind(remains)
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert_eq!(held, None, "{rescued_kept}");
    }
}

/// A book removed knowing every fold into it stays removed on both devices, through further
/// syncs and a fold of other books; syncs with nothing new send nothing.
#[tokio::test]
async fn a_removal_knowing_every_fold_stands_and_idle_syncs_send_nothing() {
    use super::settle_clashes;

    let ((ra, a), (rb, b)) = installed_pair().await;
    let k = book(&a, "Middlemarch", None).await;
    for title in ["Middlemarch, notes", "Middlemarch, more notes"] {
        let other = book(&a, title, None).await;
        a.merge_books(other, k).await.unwrap();
    }
    let romola = book(&a, "Romola", None).await;
    let felix = book(&a, "Felix Holt", None).await;
    sync_both((&ra, &a), (&rb, &b)).await;
    a.remove_book(k, a.removal_now()).await.unwrap();
    sync_both((&ra, &a), (&rb, &b)).await;
    let k_on_b = by_title(&b, "Middlemarch").await;
    assert!(is_removed(&a, k).await && is_removed(&b, k_on_b).await);

    a.merge_books(felix, romola).await.unwrap();
    sync_both((&ra, &a), (&rb, &b)).await;
    assert!(is_removed(&a, k).await && is_removed(&b, k_on_b).await);
    for side in [(&ra, &a), (&rb, &b)] {
        settle_clashes(side.1, side.0).await.unwrap();
        assert!(outbox(side).await.changes.is_empty(), "nothing to send");
    }
}

/// How Middlemarch is removed in [`removal_cut`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Removal {
    /// For the first time.
    First,
    /// Again, after it was brought back and folded with a book the other device has not seen.
    AfterFoldingNew,
    /// Again, after it was brought back and folded with a book both devices have.
    AfterFoldingShared,
    /// After folding into it a book both devices have, while the other device, not yet told,
    /// removed it.
    AfterFoldingWhileRemovedThere,
    /// Again, after it was brought back and folded with a book both devices have in Recently
    /// deleted.
    AfterFoldingRemoved,
    /// As [`Removal::AfterFoldingWhileRemovedThere`], the book folded in holding a fold of its
    /// own.
    AfterFoldingMarkedWhileRemovedThere,
    /// As [`Removal::AfterFoldingWhileRemovedThere`], the fold collected for sending before the
    /// removal, as any pull would.
    AfterFoldingCollectedWhileRemovedThere,
}

/// Makes book `id` the older of two, so a fold keeps its row.
async fn older(s: &Storage, id: i64) {
    sqlx::query("UPDATE books SET created_at = created_at - 100 WHERE id = ?")
        .bind(id)
        .execute(s.pool())
        .await
        .unwrap();
}

/// Two devices after [`deliver_removal`], and Middlemarch's id on each.
struct Delivered {
    a: (super::Replica, Storage),
    b: (super::Replica, Storage),
    on_a: i64,
    on_b: i64,
}

/// Removes Middlemarch on one device as `how` says, with nothing synced since the fold before,
/// the fold keeping Middlemarch's own row or the other book's as `kept_own` asks, and delivers
/// the removal to the other device in two parts, cut at the place `pick` chooses among the
/// places it can be cut, the other catching up after each; then syncs the two. A cut inside a
/// row other than a book's is left out: the row arrives whole. With `holdings`, each book holds
/// a passage of its own, and Middlemarch a copy and a DOI.
async fn deliver_removal(
    how: Removal,
    kept_own: bool,
    holdings: bool,
    pick: impl FnOnce(&[fongo_sync_sqlite::core::Change], &[usize]) -> usize,
) -> (Delivered, usize) {
    use super::{receive, settle_clashes};

    let ((ra, a), (rb, b)) = installed_pair().await;
    let mut k = book(&a, "Middlemarch", None).await;
    let notes = book(&a, "Middlemarch, notes", None).await;
    if holdings {
        highlight(&a, k, "Marked in Middlemarch.").await;
        a.create_copy(&crate::copies::NewCopy::new(
            k,
            None,
            crate::copies::Tenure::Unrecorded,
            crate::copies::LearnedFrom::User,
        ))
        .await
        .unwrap();
        a.link_item_identifier(k, "doi", "10.5555/middlemarch", Source::User)
            .await
            .unwrap();
        highlight(&a, notes, "Marked in the notes.").await;
    }
    a.merge_books(notes, k).await.unwrap();
    let mut other = match how {
        Removal::First | Removal::AfterFoldingNew => None,
        _ => Some(book(&a, "Middlemarch, more notes", None).await),
    };
    if let Some(other) = other {
        if holdings {
            highlight(&a, other, "Marked in the more notes.").await;
        }
        older(&a, if kept_own { k } else { other }).await;
    }
    if let (Removal::AfterFoldingMarkedWhileRemovedThere, Some(other)) = (how, other) {
        let last = book(&a, "Middlemarch, last notes", None).await;
        if holdings {
            highlight(&a, last, "Marked in the last notes.").await;
        }
        sqlx::query("UPDATE books SET created_at = created_at + 100 WHERE id = ?")
            .bind(last)
            .execute(a.pool())
            .await
            .unwrap();
        a.merge_books(last, other).await.unwrap();
    }
    let again = matches!(
        how,
        Removal::AfterFoldingNew | Removal::AfterFoldingShared | Removal::AfterFoldingRemoved
    );
    if again {
        a.remove_book(k, a.removal_now()).await.unwrap();
    }
    if let (Removal::AfterFoldingRemoved, Some(other)) = (how, other) {
        a.remove_book(other, a.removal_now()).await.unwrap();
    }
    sync_both((&ra, &a), (&rb, &b)).await;
    if matches!(
        how,
        Removal::AfterFoldingWhileRemovedThere
            | Removal::AfterFoldingMarkedWhileRemovedThere
            | Removal::AfterFoldingCollectedWhileRemovedThere
    ) {
        let k_on_b = by_title(&b, "Middlemarch").await;
        b.remove_book(k_on_b, b.removal_now()).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    if again {
        a.restore_book(k).await.unwrap();
    }
    if how == Removal::AfterFoldingNew {
        let new = book(&a, "Middlemarch, more notes", None).await;
        older(&a, if kept_own { k } else { new }).await;
        other = Some(new);
    }
    if let Some(other) = other {
        let remains = a.merge_books(other, k).await.unwrap().remains;
        assert_eq!(
            remains == k,
            kept_own,
            "{how:?}: the fold kept the other row"
        );
        k = remains;
    }
    if how == Removal::AfterFoldingCollectedWhileRemovedThere {
        let mut conn = a.pool().acquire().await.unwrap();
        ra.collect(&mut conn).await.unwrap();
    }
    a.remove_book(k, a.removal_now()).await.unwrap();

    let out = outbox((&ra, &a)).await;
    let changes = &out.changes;
    // Whether a book's `last_modified` travels depends on the second the fold was made in, so
    // no place is before one, wherever the kernel puts it among the rows. Inside a book's row
    // only the removal's own fields are places, and the row's alias, since which of two rows the
    // alias is written on depends on their random ids, and so whether it begins a row of its own.
    let books = |c: usize, fields: &[&str]| {
        changes[c].collection == "books" && fields.contains(&changes[c].field.as_str())
    };
    let cuts: Vec<usize> = (0..=changes.len())
        .filter(|&c| {
            c == 0
                || c == changes.len()
                || (!books(c, &["last_modified"])
                    && (books(c, &["removal_token", "removed_at", "$alias"])
                        || (&changes[c - 1].collection, changes[c - 1].gid)
                            != (&changes[c].collection, changes[c].gid)))
        })
        .collect();
    let places = cuts.len();
    let (first, rest) = changes.split_at(pick(changes, &cuts));
    receive(&b, &rb, first).await.unwrap();
    settle_clashes(&b, &rb).await.unwrap();
    receive(&b, &rb, rest).await.unwrap();
    let mut conn = a.pool().acquire().await.unwrap();
    ra.acknowledge(&mut conn, out.through).await.unwrap();
    drop(conn);
    settle_clashes(&b, &rb).await.unwrap();
    sync_both((&ra, &a), (&rb, &b)).await;
    let on_b = by_title(&b, "Middlemarch").await;
    let delivered = Delivered {
        a: (ra, a),
        b: (rb, b),
        on_a: k,
        on_b,
    };
    (delivered, places)
}

/// [`deliver_removal`] cut at the `nth` place: whether Middlemarch is removed on both, and how
/// many places there were.
async fn removal_cut(how: Removal, kept_own: bool, nth: usize) -> (bool, usize) {
    let (d, places) = deliver_removal(how, kept_own, false, |_, cuts| {
        cuts[nth.min(cuts.len() - 1)]
    })
    .await;
    let removed = is_removed(&d.a.1, d.on_a).await && is_removed(&d.b.1, d.on_b).await;
    (removed, places)
}

/// A book removed knowing every fold into it, its removal cut at every place between two pulls,
/// the other device catching up after the first part: once the rest arrives, it is removed on
/// every device. Every run has the same places, so each is visited once.
async fn stays_removed_at_every_cut(how: Removal, kept_own: bool) {
    let mut shown = Vec::new();
    let (mut nth, mut places) = (0, 1);
    while nth < places {
        let (removed, found) = removal_cut(how, kept_own, nth).await;
        assert!(
            nth == 0 || found == places,
            "{how:?}: {found} places where a run before had {places}"
        );
        places = found;
        if !removed {
            shown.push(format!("place {nth} of {places}"));
        }
        nth += 1;
    }
    assert!(
        shown.is_empty(),
        "{how:?}, own row {kept_own}, shown again: {shown:#?}"
    );
}

#[tokio::test]
async fn a_first_removal_cut_between_two_pulls_stays_removed() {
    stays_removed_at_every_cut(Removal::First, true).await;
}

#[tokio::test]
async fn a_removal_after_folding_in_a_new_book_cut_between_two_pulls_stays_removed() {
    stays_removed_at_every_cut(Removal::AfterFoldingNew, true).await;
}

#[tokio::test]
async fn a_removal_after_folding_into_a_new_book_cut_between_two_pulls_stays_removed() {
    stays_removed_at_every_cut(Removal::AfterFoldingNew, false).await;
}

#[tokio::test]
async fn a_removal_after_folding_in_a_shared_book_cut_between_two_pulls_stays_removed() {
    stays_removed_at_every_cut(Removal::AfterFoldingShared, true).await;
}

#[tokio::test]
async fn a_removal_after_folding_into_a_shared_book_cut_between_two_pulls_stays_removed() {
    stays_removed_at_every_cut(Removal::AfterFoldingShared, false).await;
}

#[tokio::test]
async fn a_removal_crossing_one_elsewhere_cut_between_two_pulls_stays_removed() {
    stays_removed_at_every_cut(Removal::AfterFoldingWhileRemovedThere, true).await;
}

#[tokio::test]
async fn a_removal_into_a_book_crossing_one_elsewhere_cut_between_two_pulls_stays_removed() {
    stays_removed_at_every_cut(Removal::AfterFoldingWhileRemovedThere, false).await;
}

/// [`deliver_removal`] cut just after the first fold that travels, before the token of the
/// removal that knew it: a fold collected or sent before a knowing removal, while the other
/// device holds a removal that did not know it. Middlemarch ends, on both devices, as one book
/// in the library holding everything the books folded into it held.
async fn shown_whole_when_cut_after_a_fold(how: Removal, kept_own: bool) {
    let (d, _) = deliver_removal(how, kept_own, true, |changes, _| {
        changes
            .iter()
            .position(|c| c.collection == "book_folds" && c.field == "mark")
            .expect("a fold travels")
            + 1
    })
    .await;
    let mut texts = vec![
        "Marked in Middlemarch.",
        "Marked in the more notes.",
        "Marked in the notes.",
    ];
    if how == Removal::AfterFoldingMarkedWhileRemovedThere {
        texts.push("Marked in the last notes.");
        texts.sort();
    }
    for (s, id) in [(&d.a.1, d.on_a), (&d.b.1, d.on_b)] {
        let books: i64 = sqlx::query_scalar("SELECT count(*) FROM books")
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert_eq!(books, 1, "{how:?}: one book");
        assert!(!is_removed(s, id).await, "{how:?}: shown");
        let mut got: Vec<String> = s
            .list_highlights(id)
            .await
            .unwrap()
            .into_iter()
            .map(|h| h.text)
            .collect();
        got.sort();
        assert_eq!(got, texts, "{how:?}");
        assert_eq!(s.copies_for_book(id).await.unwrap().len(), 1, "{how:?}");
        let ids: Vec<String> = s
            .item_identifiers(id)
            .await
            .unwrap()
            .into_iter()
            .map(|i| i.value)
            .collect();
        assert!(
            ids.iter().any(|v| v.contains("10.5555/middlemarch")),
            "{how:?}: {ids:?}"
        );
    }
    for side in [(&d.a.0, &d.a.1), (&d.b.0, &d.b.1)] {
        assert!(outbox(side).await.changes.is_empty(), "{how:?}: converged");
    }
}

/// Recorded behaviour, not wanted behaviour: both devices hold Middlemarch and another book in
/// Recently deleted; one brings Middlemarch back, folds the other into it (keeping the other's
/// row), and removes it again knowing every fold, with nothing synced between. The other device,
/// catching up after a fold the first moved and before the removal's token, brings the book back
/// with a write that wins. Wanted: removed on both.
#[tokio::test]
async fn known_a_removal_after_folding_in_a_removed_book_cut_after_a_fold_shows_it() {
    shown_whole_when_cut_after_a_fold(Removal::AfterFoldingRemoved, false).await;
}

/// Recorded behaviour, not wanted behaviour: one device folds into Middlemarch a book holding a
/// fold of its own and removes it knowing every fold, while the other, not yet told, removed
/// it. The other device, catching up after a fold the first moved and before the removal's
/// token, brings the book back with a write that wins. Wanted: removed on both.
#[tokio::test]
async fn known_a_removal_after_folding_in_a_folded_book_crossing_one_elsewhere_shows_it() {
    shown_whole_when_cut_after_a_fold(Removal::AfterFoldingMarkedWhileRemovedThere, true).await;
}

/// Recorded behaviour, not wanted behaviour: one device folds a book into Middlemarch, collects
/// the fold for sending, as any pull does first, and removes Middlemarch knowing every fold,
/// while the other, not yet told, removed it. The other device, catching up after the fold and
/// before the removal's token, brings the book back with a write that wins. Wanted: removed on
/// both.
#[tokio::test]
async fn known_a_removal_after_a_collected_fold_crossing_one_elsewhere_shows_it() {
    shown_whole_when_cut_after_a_fold(Removal::AfterFoldingCollectedWhileRemovedThere, true).await;
}

/// A book removed knowing its folds is removed for good after its thirty days, as any book.
#[tokio::test]
async fn a_folded_book_removed_knowing_its_folds_is_removed_for_good() {
    use super::removed_for_good_tests::{library, pass, sync};

    let (server, devices) = library(2).await;
    let (a, b) = (&devices[0], &devices[1]);
    let save = async |title: &str| {
        a.engine
            .save_book(&Book {
                title: Some(title.into()),
                ..Default::default()
            })
            .await
            .unwrap()
            .id
            .unwrap()
    };
    let k = save("Middlemarch").await;
    let notes = save("Middlemarch, notes").await;
    a.engine.merge_books(notes, k).await.unwrap();
    sync(a, &server).await;
    sync(b, &server).await;
    let remains: i64 = sqlx::query_scalar("SELECT id FROM books")
        .fetch_one(a.engine.storage().pool())
        .await
        .unwrap();
    a.engine.remove_book(remains).await.unwrap();
    sync(a, &server).await;
    sync(b, &server).await;
    pass(a, 30);
    pass(b, 30);
    assert_eq!(sync(a, &server).await.removed_for_good.len(), 1);
    sync(b, &server).await;
    for d in [a, b] {
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM books")
            .fetch_one(d.engine.storage().pool())
            .await
            .unwrap();
        assert_eq!(left, 0);
        let marks: i64 = sqlx::query_scalar("SELECT count(*) FROM book_folds")
            .fetch_one(d.engine.storage().pool())
            .await
            .unwrap();
        assert_eq!(marks, 0, "its folds went with it");
    }
}

/// A mark made by an app this build does not name, with the label of its page, reaches the
/// other device whole: the words are kept as written, read as another app's, and a later
/// change to the reader's own annotation does not rewrite them.
#[tokio::test]
async fn a_mark_from_an_app_not_known_here_travels_whole() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let on_a = book(&a, "Middlemarch", None).await;
    sqlx::query(
        "INSERT INTO highlights (book_id, text, source, origin, origin_id, pos_kind, pos0, page,
                                 page_label, mark, identity_hash, created_at)
         VALUES (?, 'If we had a keen vision and feeling of all ordinary human life',
                 'another_app', 'another_app', 'KEY12345', 'another_unit', '{\"pageIndex\":193}',
                 194, 'xiv', 'squiggle', 'another-app-1', 0)",
    )
    .bind(on_a)
    .execute(a.pool())
    .await
    .unwrap();
    exchange((&ra, &a), (&rb, &b)).await;

    type Stored = (String, String, String, i64, String, String);
    const STORED: &str = "SELECT origin, pos_kind, pos0, page, page_label, mark FROM highlights";
    let stored: Stored = sqlx::query_as(STORED).fetch_one(b.pool()).await.unwrap();
    assert_eq!(
        stored,
        (
            "another_app".into(),
            "another_unit".into(),
            "{\"pageIndex\":193}".into(),
            194,
            "xiv".into(),
            "squiggle".into()
        )
    );
    let on_b: i64 = sqlx::query_scalar("SELECT id FROM books")
        .fetch_one(b.pool())
        .await
        .unwrap();
    let read = b.list_highlights(on_b).await.unwrap().remove(0);
    assert_eq!(
        read.origin,
        crate::HighlightOrigin::Unknown("another_app".into())
    );
    assert_eq!(
        read.pos_kind,
        Some(crate::PosKind::Unknown("another_unit".into()))
    );
    assert_eq!(read.mark, None);
    assert_eq!(read.page_label.as_deref(), Some("xiv"));

    b.set_annotation(read.id, Some("the roar on the other side of silence"))
        .await
        .unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        let after: Stored = sqlx::query_as(STORED).fetch_one(s.pool()).await.unwrap();
        assert_eq!(after, stored);
    }
    let annotation: Option<String> = sqlx::query_scalar("SELECT annotation FROM highlights")
        .fetch_one(a.pool())
        .await
        .unwrap();
    assert_eq!(
        annotation.as_deref(),
        Some("the roar on the other side of silence")
    );
}

/// Two devices each give a different item the same citation key before they sync: both rows
/// arrive, and the key then names both until the reader changes one.
#[tokio::test]
async fn one_citation_key_given_on_two_devices_names_both_items() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let middlemarch = book(&a, "Middlemarch", Some("9780141439549")).await;
    let romola = book(&b, "Romola", Some("9780140434705")).await;
    a.set_item_field(
        middlemarch,
        crate::citekey::FIELD,
        "eliot1871",
        Source::User,
    )
    .await
    .unwrap();
    b.set_item_field(romola, crate::citekey::FIELD, "@Eliot1871", Source::User)
        .await
        .unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        assert_eq!(s.books_cited_as("ELIOT1871").await.unwrap().len(), 2);
    }
    let romola_on_a: i64 = sqlx::query_scalar("SELECT id FROM books WHERE title = 'Romola'")
        .fetch_one(a.pool())
        .await
        .unwrap();
    assert_eq!(
        a.citation_key(romola_on_a).await.unwrap().as_deref(),
        Some("Eliot1871")
    );
    a.set_item_field(
        romola_on_a,
        crate::citekey::FIELD,
        "eliot1863",
        Source::User,
    )
    .await
    .unwrap();
    exchange((&ra, &a), (&rb, &b)).await;
    assert_eq!(b.books_cited_as("eliot1871").await.unwrap().len(), 1);
    assert_eq!(b.books_cited_as("eliot1863").await.unwrap().len(), 1);
}

/// A Zotero item's name syncs as an identifier of the item, and two items naming one Zotero
/// item stay two.
#[tokio::test]
async fn a_zotero_item_travels_as_an_identifier_and_joins_nothing() {
    let ((ra, a), (rb, b)) = installed_pair().await;
    let one = book(&a, "Middlemarch", None).await;
    let two = book(&a, "Middlemarch", None).await;
    for id in [one, two] {
        a.link_item_identifier(
            id,
            "zotero",
            "zotero://select/library/items/abcd2345",
            Source::User,
        )
        .await
        .unwrap();
    }
    exchange((&ra, &a), (&rb, &b)).await;
    for s in [&a, &b] {
        assert_eq!(
            s.books_for_identifier("zotero", "library/items/ABCD2345")
                .await
                .unwrap()
                .len(),
            2
        );
    }
}

/// A book removed again elsewhere in the second of its first removal, pulled so that the new
/// removal's token arrives in an apply of its own: the ask made here to remove the book now is
/// ended by it, and the 30 days begin again.
#[tokio::test]
async fn the_token_of_a_removal_in_the_same_second_arriving_alone_ends_an_ask() {
    use super::{receive, settle_clashes};

    let ((ra, a), (rb, b)) = installed_pair().await;
    let k = book(&a, "Middlemarch", None).await;
    a.remove_book(k, a.removal_now()).await.unwrap();
    sync_both((&ra, &a), (&rb, &b)).await;
    let on_b = by_title(&b, "Middlemarch").await;
    assert!(b.ask_removal_now(on_b, b.removal_now()).await.unwrap());
    let first: i64 = sqlx::query_scalar("SELECT removed_at FROM books WHERE id = ?")
        .bind(k)
        .fetch_one(a.pool())
        .await
        .unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    assert!(a.restore_book(k).await.unwrap());
    a.remove_book(k, a.removal_now()).await.unwrap();
    sqlx::query("UPDATE books SET removed_at = ? WHERE id = ?")
        .bind(first)
        .bind(k)
        .execute(a.pool())
        .await
        .unwrap();
    let out = outbox((&ra, &a)).await;
    let token = out
        .changes
        .iter()
        .position(|c| c.collection == "books" && c.field == "removal_token")
        .expect("the new removal's token is sent");
    let (before, rest) = out.changes.split_at(token);
    let (alone, after) = rest.split_at(1);
    for part in [before, alone, after] {
        if !part.is_empty() {
            receive(&b, &rb, part).await.unwrap();
            settle_clashes(&b, &rb).await.unwrap();
        }
    }

    assert!(is_removed(&b, on_b).await);
    let kept: (i64, i64) =
        sqlx::query_as("SELECT now_asked, restart FROM book_removals WHERE book_id = ?")
            .bind(on_b)
            .fetch_one(b.pool())
            .await
            .unwrap();
    assert_eq!(kept, (0, 0), "the ask outlived another removal");
}
