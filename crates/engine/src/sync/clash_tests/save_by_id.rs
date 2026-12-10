//! A client's records of two books saved again by their ids, on every device, after one device
//! made the two books one, delivered in any order and in any pages, some twice, and a new book
//! then took the id of the row that went. The two become one in whichever row a device kept
//! (which follows the ids sync gives the rows): every record of either book is saved into that
//! row, and none into the book that took the id of the row that went, whose own record is saved
//! into it. A book that took the id in the very second the book that went was made could be the
//! one either record is of, and neither is saved into it or into the row kept.

use rand_chacha::ChaCha8Rng;
use rand_core::SeedableRng;

use super::{Net, pick, random_orders, set_up};
use crate::book::Book;
use crate::storage::Storage;

const KEPT: &str = "Middlemarch";
const FOLDED: &str = "Middlemarch, a study";
const LATER: &str = "Felix Holt";

async fn id_of(s: &Storage, title: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM books WHERE title = ?")
        .bind(title)
        .fetch_one(s.pool())
        .await
        .unwrap()
}

/// Every book on a device: its id, title and page count.
async fn books(s: &Storage) -> Vec<(i64, String, Option<i64>)> {
    sqlx::query_as("SELECT id, coalesce(title, ''), page_count FROM books ORDER BY id")
        .fetch_all(s.pool())
        .await
        .unwrap()
}

/// Both books on every device, the one to be folded dated before the other where `folded_older`
/// and after it otherwise: the book that remains keeps the earlier date.
async fn library(n: usize, folded_older: bool) -> Net {
    let name = if folded_older {
        "save by id, the folded book older"
    } else {
        "save by id, the folded book newer"
    };
    set_up(name, n, |n| async move {
        let net = Net::new(n).await;
        for (title, made) in [
            (KEPT, 2_000),
            (FOLDED, if folded_older { 1_000 } else { 3_000 }),
        ] {
            let id = net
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
            sqlx::query("UPDATE books SET created_at = ? WHERE id = ?")
                .bind(made)
                .bind(id)
                .execute(net.s(0).pool())
                .await
                .unwrap();
        }
        net
    })
    .await
}

/// What each device's client read before the fold: its record of each book.
async fn held(net: &Net) -> Vec<[Book; 2]> {
    let mut held = Vec::new();
    for d in 0..net.devices.len() {
        let s = net.s(d);
        let read = async |title: &str| s.get_book(id_of(s, title).await).await.unwrap().unwrap();
        held.push([read(KEPT).await, read(FOLDED).await]);
    }
    held
}

/// Device 1 folds the second book into the first, and sends it.
async fn folded(n: usize, folded_older: bool) -> (Net, Vec<[Book; 2]>) {
    let mut net = library(n, folded_older).await;
    let held = held(&net).await;
    let s = net.s(1);
    s.merge_books(id_of(s, FOLDED).await, id_of(s, KEPT).await)
        .await
        .unwrap();
    net.publish_all().await;
    (net, held)
}

/// Each device in `order` receives, one change to a page and each page twice, what the others
/// sent, and settles.
async fn change_by_change(net: &mut Net, order: &[usize]) {
    for &to in order {
        for from in (0..net.devices.len()).filter(|&f| f != to) {
            while net.pending(from, to) > 0 {
                net.deliver(from, to, 1).await;
                let done = net.got[to][from];
                net.redeliver(from, to, done - 1, done).await;
            }
        }
        net.settle(to).await;
    }
}

/// Settles and sends on every device until none has anything more to send, then on each device
/// adds a book with the id of the row that went, made in the second the book that went was made
/// where `same_second`, and saves the client's records again, each with a page count of its own.
async fn finish(mut net: Net, held: &[[Book; 2]], same_second: bool) {
    let n = net.devices.len();
    let mut rounds = 0;
    loop {
        for to in 0..n {
            for from in (0..n).filter(|&f| f != to) {
                net.deliver_all(from, to).await;
            }
            net.settle(to).await;
        }
        let mut sent = 0;
        for d in 0..n {
            sent += net.publish(d).await;
        }
        if sent == 0 {
            break;
        }
        rounds += 1;
        assert!(rounds < 8, "the devices kept sending changes");
    }
    for (d, records) in held.iter().enumerate() {
        let s = net.s(d);
        let before = books(s).await;
        let [(stays, _, _)] = before[..] else {
            panic!("device {d} holds {before:?}");
        };
        let gone = records
            .iter()
            .find(|r| r.id != Some(stays))
            .unwrap_or_else(|| panic!("device {d} kept both rows' ids: {before:?}"));
        let made = gone.created_at.unwrap().unix_timestamp();
        // SQLite gives a new row the id of the row that went where that was the highest; given
        // here wherever it went.
        let later: i64 = sqlx::query_scalar(
            "INSERT INTO books (id, title, created_at, last_modified)
             VALUES (?1, ?2, CASE WHEN ?3 THEN ?4 ELSE unixepoch() END, unixepoch()) RETURNING id",
        )
        .bind(gone.id)
        .bind(LATER)
        .bind(same_second)
        .bind(made)
        .fetch_one(s.pool())
        .await
        .unwrap();
        let save = async |record: &Book, pages: i64| {
            let mut sent = record.clone();
            sent.page_count = Some(pages);
            s.save_book_attributed(&sent, &[]).await.unwrap()
        };
        let fresh = s.get_book(later).await.unwrap().unwrap();

        let mut expected = vec![(stays, None), (later, None)];
        for (record, pages) in records.iter().zip([880, 881]) {
            let saved = save(record, pages).await;
            if record.id == Some(stays) || !same_second {
                assert_eq!(saved, stays, "device {d}: {record:?}");
                expected[0].1 = Some(pages);
            } else {
                assert!(
                    saved != stays && saved != later,
                    "device {d}: {record:?} saved into {saved}"
                );
                expected.push((saved, Some(pages)));
            }
        }
        let saved = save(&fresh, 900).await;
        if same_second {
            assert!(saved != stays && saved != later, "device {d}: {saved}");
            expected.push((saved, Some(900)));
        } else {
            assert_eq!(saved, later, "device {d}");
            expected[1].1 = Some(900);
        }
        expected.sort();
        let after: Vec<(i64, Option<i64>)> = books(s)
            .await
            .into_iter()
            .map(|(id, _, pages)| (id, pages))
            .collect();
        assert_eq!(after, expected, "device {d}");
    }
}

/// [`super::Net::shuffle`] with each page sometimes delivered again.
async fn shuffled(net: &mut Net, rng: &mut ChaCha8Rng) {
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
        if pick(rng, 3) == 0 {
            let done = net.got[to][from];
            net.redeliver(from, to, pick(rng, done), done).await;
        }
        if net.caught_up(to) && pick(rng, 2) == 0 {
            net.settle(to).await;
        }
        if pick(rng, 3) == 0 {
            net.publish(pick(rng, n)).await;
        }
    }
}

#[tokio::test]
async fn a_record_saved_by_id_after_a_fold_finds_its_own_book_on_two_devices() {
    for folded_older in [false, true] {
        for order in [[0, 1], [1, 0]] {
            let (mut net, held) = folded(2, folded_older).await;
            change_by_change(&mut net, &order).await;
            finish(net, &held, false).await;
        }
    }
}

#[tokio::test]
async fn a_record_that_could_be_of_two_books_is_saved_into_neither() {
    for folded_older in [false, true] {
        let (mut net, held) = folded(2, folded_older).await;
        change_by_change(&mut net, &[1, 0]).await;
        finish(net, &held, true).await;
    }
}

#[tokio::test]
async fn a_record_saved_by_id_after_a_fold_finds_its_own_book_on_three_devices_in_any_order() {
    for folded_older in [false, true] {
        for order in [[0, 1, 2], [2, 1, 0], [1, 2, 0]] {
            let (mut net, held) = folded(3, folded_older).await;
            change_by_change(&mut net, &order).await;
            finish(net, &held, false).await;
        }
        for seed in 0..random_orders() {
            let (mut net, held) = folded(3, folded_older).await;
            shuffled(&mut net, &mut ChaCha8Rng::seed_from_u64(seed)).await;
            finish(net, &held, false).await;
        }
    }
}
