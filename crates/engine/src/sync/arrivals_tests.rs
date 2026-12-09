//! The mark a frontend watches to know a sync brought something in, between real engines
//! through [`TestServer`].

use super::Receiver;
use super::engine_tests::{converge, create, device, join, reopen, sync, sync_with};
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
