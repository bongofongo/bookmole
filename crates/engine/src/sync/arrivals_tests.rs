//! The mark a frontend watches to know a sync brought something in, between real engines
//! through [`TestServer`].

use super::Receiver;
use super::engine_tests::{
    a_reflection_freed_here, converge, create, device, join, reopen, sync, sync_with,
};
use super::test_server::TestServer;
use crate::Book;

fn book(title: &str, isbn_13: &str) -> Book {
    Book {
        title: Some(title.into()),
        authors: vec!["George Eliot".into()],
        isbn_13: Some(isbn_13.into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn the_mark_moves_when_a_sync_brings_rows_in_and_only_then() {
    let server = TestServer::default();
    let (a, b) = (device().await, device().await);
    assert_eq!(a.engine.sync_arrivals(), crate::SyncArrivals::default());
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    converge(&[&a, &b], &server).await;
    let before = b.engine.sync_arrivals();

    a.engine
        .save_book(&book("Middlemarch", "9780141439549"))
        .await
        .unwrap();
    let sent = sync(&a, &server).await;
    assert!(sent.sent && !sent.received, "{sent:?}");
    let on_a = a.engine.sync_arrivals();
    assert!(sync(&b, &server).await.received);
    let arrived = b.engine.sync_arrivals();
    assert!(arrived.mark.is_some() && arrived.at.is_some());
    assert_ne!(arrived.mark, before.mark);

    assert!(!sync(&b, &server).await.received);
    assert_eq!(b.engine.sync_arrivals(), arrived);
    b.engine
        .save_book(&book("Romola", "9780140434705"))
        .await
        .unwrap();
    assert!(sync(&b, &server).await.sent);
    assert_eq!(b.engine.sync_arrivals(), arrived, "sending is no arrival");
    assert_eq!(
        a.engine.sync_arrivals(),
        on_a,
        "nor was A's own sync of what it wrote"
    );

    let b = reopen(b).await;
    assert_eq!(b.engine.sync_arrivals(), arrived, "kept across a restart");
    sync(&a, &server).await;
    assert_ne!(a.engine.sync_arrivals(), on_a);
}

#[tokio::test]
async fn a_sync_that_fails_after_writing_rows_moves_the_mark() {
    let server = TestServer::default();
    let (a, b) = (device().await, device().await);
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    converge(&[&a, &b], &server).await;
    let before = b.engine.sync_arrivals();

    a.engine
        .save_book(&book("Middlemarch", "9780141439549"))
        .await
        .unwrap();
    sync(&a, &server).await;
    let mut failing = Receiver::default();
    failing.faults.fail_caught_up = true;
    assert!(sync_with(&b, &server, failing).await.is_err());
    let titles: Vec<String> = sqlx::query_scalar("SELECT title FROM books")
        .fetch_all(b.engine.storage().pool())
        .await
        .unwrap();
    assert_eq!(titles, ["Middlemarch"], "the failed sync's rows stayed");
    assert_ne!(b.engine.sync_arrivals().mark, before.mark);
}

#[tokio::test]
async fn leaving_forgets_the_mark() {
    let server = TestServer::default();
    let (a, b) = (device().await, device().await);
    let code = create(&a, &server).await;
    a.engine
        .save_book(&book("Middlemarch", "9780141439549"))
        .await
        .unwrap();
    sync(&a, &server).await;
    join(&b, &server, &code).await;
    sync(&b, &server).await;
    assert!(b.engine.sync_arrivals().mark.is_some());
    b.engine.leave_sync_library().await.unwrap();
    assert_eq!(b.engine.sync_arrivals(), crate::SyncArrivals::default());
}

/// A sync stopped once its first rows were committed, its future dropped as the daemon drops a
/// sync under way when it stops: the rows are here, so the mark has moved, and it had moved
/// already while the sync was still running, as a killed process would have left it.
#[tokio::test]
async fn a_sync_dropped_after_its_rows_were_committed_has_moved_the_mark() {
    let server = TestServer::default();
    let (a, b) = (device().await, device().await);
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    converge(&[&a, &b], &server).await;
    let before = b.engine.sync_arrivals();

    a.engine
        .save_book(&book("Middlemarch", "9780141439549"))
        .await
        .unwrap();
    sync(&a, &server).await;
    let (parked, mut park) = tokio::sync::oneshot::channel();
    let mut receiver = Receiver::default();
    receiver.faults.in_first_apply = Some(Box::new(|| {}));
    receiver.faults.after_first_apply = Some(Box::pin(async move {
        parked.send(()).unwrap();
        std::future::pending::<()>().await;
    }));
    let running = {
        let syncing = sync_with(&b, &server, receiver);
        tokio::pin!(syncing);
        tokio::select! {
            ended = &mut syncing => panic!("the sync ended: {ended:?}"),
            parked = &mut park => parked.unwrap(),
        }
        b.engine.sync_arrivals()
    };
    let titles: Vec<String> = sqlx::query_scalar("SELECT title FROM books")
        .fetch_all(b.engine.storage().pool())
        .await
        .unwrap();
    assert_eq!(titles, ["Middlemarch"], "the dropped sync's rows stayed");
    assert_ne!(
        running.mark, before.mark,
        "moved when the rows were written"
    );
    let dropped = b.engine.sync_arrivals();
    assert_ne!(dropped.mark, before.mark);
    assert_ne!(dropped.mark, running.mark, "and again once they were here");
}

/// A passage that arrives before its book is held back and shows nothing: the receiver does
/// not count it as written, so it moves no mark, though the kernel took its changes in. The
/// book arriving after it writes both.
#[tokio::test]
async fn a_row_that_arrives_and_is_held_back_is_not_counted_as_written() {
    use fongo_sync_client::Apply;
    use sqlx::Connection;

    use super::removed_for_good_tests::passage;
    use super::tests::{installed_pair, outbox};

    let ((ra, a), (rb, b)) = installed_pair().await;
    let on_a = a
        .upsert_book(&book("Middlemarch", "9780141439549"), None)
        .await
        .unwrap();
    a.insert_highlight(on_a, &passage("Marked in Middlemarch."))
        .await
        .unwrap();
    let out = outbox((&ra, &a)).await;
    let (passages, rest): (Vec<_>, Vec<_>) = out
        .changes
        .iter()
        .cloned()
        .partition(|c| c.collection == "highlights");
    assert!(!passages.is_empty() && !rest.is_empty());

    let mut receiver = Receiver::default();
    let mut conn = b.pool().acquire().await.unwrap();
    for (part, held) in [(passages, true), (rest, false)] {
        let mut tx = conn.begin().await.unwrap();
        let applied = receiver.apply(&mut tx, &rb, &part).await.unwrap();
        tx.commit().await.unwrap();
        assert!(applied.accepted > 0, "{applied:?}");
        let shown: i64 = sqlx::query_scalar("SELECT count(*) FROM highlights")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        assert_eq!(shown == 0, held, "{applied:?}");
        assert_eq!(receiver.wrote.any(), !held, "{applied:?}");
    }
}

/// Rows only the sync's first step writes, a held row the reader's edits freed, move the mark
/// though the sync fails later and nothing else arrives.
#[tokio::test]
async fn a_row_a_step_of_a_failed_sync_wrote_moves_the_mark() {
    let server = TestServer::default();
    let (a, _waiting) = a_reflection_freed_here(&server).await;
    let before = a.engine.sync_arrivals();
    let mut failing = Receiver::default();
    failing.faults.fail_after_rounds = true;
    assert!(sync_with(&a, &server, failing).await.is_err());
    assert_ne!(a.engine.sync_arrivals().mark, before.mark);
}

/// Two books here are found to be one only once a pull has read the whole log, in a sync that
/// brings nothing more and fails after that: the page shows one book where it showed two, so
/// the mark has moved.
#[tokio::test]
async fn books_made_one_once_the_whole_log_is_read_move_the_mark_of_a_sync_that_then_fails() {
    let server = TestServer::default();
    let (a, b) = (device().await, device().await);
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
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
    converge(&[&a, &b], &server).await;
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
    a.engine
        .link_item_identifier(on_a, "doi", "10.5555/middlemarch")
        .await
        .unwrap();
    sync(&a, &server).await;
    b.engine
        .link_item_identifier(other, "doi", "10.5555/middlemarch")
        .await
        .unwrap();
    let books = async || -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM books")
            .fetch_one(b.engine.storage().pool())
            .await
            .unwrap()
    };

    let mut failing = Receiver::default();
    failing.faults.fail_caught_up = true;
    assert!(sync_with(&b, &server, failing).await.is_err());
    assert_eq!(
        books().await,
        2,
        "the identifier arrived; nothing is joined"
    );
    let before = b.engine.sync_arrivals();
    let mut failing = Receiver::default();
    failing.faults.fail_after_rounds = true;
    assert!(sync_with(&b, &server, failing).await.is_err());
    assert_eq!(books().await, 1);
    assert_ne!(b.engine.sync_arrivals().mark, before.mark);
}

/// A sync or a file pass of another process, under way when the library was left, writes its
/// mark after the leave removed the file: it is a mark of the library left, and is not shown,
/// now or once the device joins again.
#[tokio::test]
async fn a_mark_written_after_leaving_is_never_shown() {
    use super::identity::Stored;

    let server = TestServer::default();
    let (a, b) = (device().await, device().await);
    let code = create(&a, &server).await;
    a.engine
        .save_book(&book("Middlemarch", "9780141439549"))
        .await
        .unwrap();
    sync(&a, &server).await;
    join(&b, &server, &code).await;
    sync(&b, &server).await;
    let Stored::Found(header) = b.engine.identities().peek().unwrap() else {
        panic!("no identity");
    };
    let device = header.device.to_hex();
    let dir = b.engine.data_dir().to_path_buf();

    b.engine.leave_sync_library().await.unwrap();
    super::report::arrived(&dir, &device);
    assert_eq!(b.engine.sync_arrivals(), crate::SyncArrivals::default());
    join(&b, &server, &code).await;
    assert_eq!(b.engine.sync_arrivals(), crate::SyncArrivals::default());
}
