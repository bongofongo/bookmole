//! Files of no book, each dated where a device learned it was left, while two books holding the
//! same bytes are removed for good on one device and made one on another, delivered in any
//! order and in any pages, some twice. The kernel makes two records of the same bytes under one
//! book one record, and which of the two it keeps follows their ids, so each case runs with
//! either book removed, which gives the removed book's record the lower id in one run and the
//! higher in the other.

use std::collections::HashMap;

use rand_chacha::ChaCha8Rng;
use rand_core::SeedableRng;

use super::{Net, pick, random_orders, set_up};
use crate::book::Book;
use crate::storage::Storage;

/// A date given to every dated file before the exchange, so that a file dated again by it reads
/// as dated now.
const LONG_AGO: i64 = 1_000;

const SHARED: &str = "5ed5ed5ed5ed5ed5ed5ed5ed5ed5ed5ed5ed5ed5ed5ed5ed5ed5ed5ed5ed5ed5";
const LATE: &str = "1a7e1a7e1a7e1a7e1a7e1a7e1a7e1a7e1a7e1a7e1a7e1a7e1a7e1a7e1a7e1a7e";

const BOOKS: [(&str, &str); 2] = [
    (
        "Middlemarch",
        "0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a",
    ),
    (
        "Middlemarch, a study",
        "0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b",
    ),
];

type Row = (i64, Option<i64>, String, Option<i64>);

async fn rows(s: &Storage) -> Vec<Row> {
    sqlx::query_as("SELECT id, book_id, sha256, unreferenced_since FROM store_files ORDER BY id")
        .fetch_all(s.pool())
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

async fn add_file(s: &Storage, book: i64, sha: &str) {
    sqlx::query(
        "INSERT INTO store_files (book_id, format, sha256, size, added_at)
         VALUES (?, 'epub', ?, 5, 1)",
    )
    .bind(book)
    .bind(sha)
    .execute(s.pool())
    .await
    .unwrap();
}

/// Both books on every device, each holding the shared bytes and bytes of its own.
async fn library(n: usize) -> Net {
    set_up("files of no book", n, |n| async move {
        let net = Net::new(n).await;
        for (title, own) in BOOKS {
            let book = net
                .s(0)
                .upsert_book(
                    &Book {
                        title: Some(title.into()),
                        ..Default::default()
                    },
                    None,
                )
                .await
                .unwrap();
            add_file(net.s(0), book, SHARED).await;
            add_file(net.s(0), book, own).await;
        }
        net
    })
    .await
}

/// Device 0 removes book `gone` of [`BOOKS`] for good. Then device 1 makes the two books one,
/// keeping the other book, or `gone` where `into_gone`, and device 2, where there is one, adds a
/// file to `gone`. Every date is then set [`LONG_AGO`], and each device sends what it wrote.
async fn removed_and_folded(n: usize, gone: usize, into_gone: bool) -> (Net, Dates) {
    let mut net = library(n).await;
    let (gone, kept) = (BOOKS[gone].0, BOOKS[1 - gone].0);
    let on_0 = id_of(net.s(0), gone).await;
    net.s(0).delete_book(on_0).await.unwrap();
    // The fold is written later than the removal, so that its write of a file's book wins.
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let (gone_1, kept_1) = (id_of(net.s(1), gone).await, id_of(net.s(1), kept).await);
    if into_gone {
        net.s(1).merge_books(kept_1, gone_1).await.unwrap();
    } else {
        net.s(1).merge_books(gone_1, kept_1).await.unwrap();
    }
    if n == 3 {
        let gone_2 = id_of(net.s(2), gone).await;
        add_file(net.s(2), gone_2, LATE).await;
    }
    let mut dates = Dates::default();
    for d in 0..n {
        sqlx::query(
            "UPDATE store_files SET unreferenced_since = ?
              WHERE unreferenced_since IS NOT NULL",
        )
        .bind(LONG_AGO)
        .execute(net.s(d).pool())
        .await
        .unwrap();
        dates.check(&net, d, "the local writes").await;
    }
    net.publish_all().await;
    (net, dates)
}

/// The bytes and the date each device shows for each of its records of no book.
#[derive(Default)]
struct Dates(HashMap<(usize, i64), (String, i64)>);

impl Dates {
    /// No file of a book on device `d` is dated, every file of no book is, and no record of no
    /// book is dated again while it stays one: neither when an apply touches it nor when one
    /// makes it one record with another of the same bytes, where the record that stays a file of
    /// no book, or becomes one, takes the earliest date of those of its bytes that went.
    async fn check(&mut self, net: &Net, d: usize, when: &str) {
        let all = rows(net.s(d)).await;
        let mut went: HashMap<String, i64> = HashMap::new();
        self.0.retain(|&(on, id), (sha, at)| {
            let stays = on != d || all.iter().any(|(i, book, ..)| *i == id && book.is_none());
            if !stays {
                let earliest = went.entry(sha.clone()).or_insert(*at);
                *earliest = (*earliest).min(*at);
            }
            stays
        });
        for (id, book, sha, since) in &all {
            match (book, since) {
                (Some(_), Some(_)) => {
                    panic!("{when}: device {d} dates file {id} of a book: {all:?}")
                }
                (None, None) => panic!("{when}: device {d} leaves file {id} undated: {all:?}"),
                (None, Some(at)) => {
                    let carried = went.get(sha).copied().unwrap_or(*at);
                    let (_, first) = self.0.entry((d, *id)).or_insert((sha.clone(), carried));
                    assert_eq!(
                        at, first,
                        "{when}: device {d} dated file {id} again: {all:?}"
                    );
                }
                (Some(_), None) => {}
            }
        }
    }
}

/// Settles and sends on every device, checking each, until none has anything more to send.
async fn finish(net: &mut Net, dates: &mut Dates) {
    let n = net.devices.len();
    for _ in 0..8 {
        for to in 0..n {
            for from in (0..n).filter(|&f| f != to) {
                net.deliver_all(from, to).await;
                dates.check(net, to, "a pull").await;
            }
            net.settle(to).await;
            dates.check(net, to, "a settle").await;
        }
        let mut sent = 0;
        for d in 0..n {
            sent += net.publish(d).await;
        }
        if sent == 0 {
            let first: Vec<(bool, String)> = shape(net.s(0)).await;
            for d in 1..n {
                assert_eq!(shape(net.s(d)).await, first, "device {d} differs");
            }
            return;
        }
    }
    panic!("the devices kept sending changes");
}

async fn shape(s: &Storage) -> Vec<(bool, String)> {
    let mut shape: Vec<(bool, String)> = rows(s)
        .await
        .into_iter()
        .map(|(_, book, sha, _)| (book.is_some(), sha))
        .collect();
    shape.sort();
    shape
}

/// Each device in `order` receives, one change to a page and each page twice, what the others
/// sent, and settles.
async fn change_by_change(net: &mut Net, dates: &mut Dates, order: &[usize]) {
    for &to in order {
        for from in (0..net.devices.len()).filter(|&f| f != to) {
            while net.pending(from, to) > 0 {
                net.deliver(from, to, 1).await;
                dates.check(net, to, "a change").await;
                let done = net.got[to][from];
                net.redeliver(from, to, done - 1, done).await;
                dates.check(net, to, "a change again").await;
            }
        }
        net.settle(to).await;
        dates.check(net, to, "a settle").await;
    }
}

/// [`super::Net::shuffle`], checking each device after each page and settle.
async fn shuffled(net: &mut Net, dates: &mut Dates, rng: &mut ChaCha8Rng) {
    let n = net.devices.len();
    loop {
        let pairs: Vec<(usize, usize)> = (0..n)
            .flat_map(|from| (0..n).map(move |to| (from, to)))
            .filter(|&(from, to)| from != to && net.pending(from, to) > 0)
            .collect();
        if pairs.is_empty() {
            return;
        }
        let (from, to) = pairs[pick(rng, pairs.len())];
        let page = 1 + pick(rng, net.pending(from, to));
        net.deliver(from, to, page).await;
        dates.check(net, to, "a page").await;
        if pick(rng, 3) == 0 {
            let done = net.got[to][from];
            net.redeliver(from, to, pick(rng, done), done).await;
            dates.check(net, to, "a page again").await;
        }
        if net.caught_up(to) && pick(rng, 2) == 0 {
            net.settle(to).await;
            dates.check(net, to, "a settle").await;
        }
        if pick(rng, 3) == 0 {
            net.publish(pick(rng, n)).await;
        }
    }
}

#[tokio::test]
async fn files_of_no_book_keep_their_dates_on_two_devices_whichever_pulls_first() {
    for gone in 0..2 {
        for into_gone in [false, true] {
            for order in [[0, 1], [1, 0]] {
                let (mut net, mut dates) = removed_and_folded(2, gone, into_gone).await;
                change_by_change(&mut net, &mut dates, &order).await;
                finish(&mut net, &mut dates).await;
            }
        }
    }
}

/// Every case on three devices, the third adding a file to the book removed: some orders in
/// which each device takes one change at a time, and random orders.
async fn three_devices(gone: usize) {
    for into_gone in [false, true] {
        for order in [[0, 1, 2], [2, 1, 0], [1, 2, 0]] {
            let (mut net, mut dates) = removed_and_folded(3, gone, into_gone).await;
            change_by_change(&mut net, &mut dates, &order).await;
            finish(&mut net, &mut dates).await;
        }
        for seed in 0..random_orders() {
            let (mut net, mut dates) = removed_and_folded(3, gone, into_gone).await;
            shuffled(&mut net, &mut dates, &mut ChaCha8Rng::seed_from_u64(seed)).await;
            finish(&mut net, &mut dates).await;
        }
    }
}

#[tokio::test]
async fn files_of_no_book_keep_their_dates_on_three_devices_in_any_order_the_first_removed() {
    three_devices(0).await;
}

#[tokio::test]
async fn files_of_no_book_keep_their_dates_on_three_devices_in_any_order_the_second_removed() {
    three_devices(1).await;
}
