//! Words a newer build writes into synced columns arrive by sync, and so does a stamp an earlier
//! build kept as it read it: the row is stored, listed and kept, never held back by a check or an
//! index of this build's.

use super::engine_tests::{Device, add_book, converge, create, device, join};
use super::test_server::TestServer;
use crate::copies::{CopyForm, Tenure};
use crate::highlight_origin::{HighlightOrigin, PosKind};

async fn pair(server: &TestServer) -> (Device, Device) {
    let (a, b) = (device().await, device().await);
    let code = create(&a, server).await;
    join(&b, server, &code).await;
    (a, b)
}

#[tokio::test]
async fn a_newer_builds_highlight_and_copy_arrive_and_are_kept() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let book = add_book(&a, "Middlemarch").await;
    let storage = a.engine.storage();
    storage
        .write_as_newer_build(&format!(
            "INSERT INTO highlights
                (book_id, text, page, pos0, source, identity_hash, created_at, origin, pos_kind)
             VALUES ({book}, 'Who can quit young lives after being long in company with them?',
                     838, 'q1:0.1,0.2', 'scanned_margin', 'newer-1', 1, 'scanned_margin',
                     'pdf_quad')"
        ))
        .await
        .unwrap();
    storage
        .write_as_newer_build(&format!(
            "INSERT INTO copies (book_id, form, tenure, learned_from, created_at, updated_at)
             VALUES ({book}, 'audio', 'library_loan', 'user', 0, 0)"
        ))
        .await
        .unwrap();
    converge(&[&a, &b], &server).await;

    let there: i64 = sqlx::query_scalar("SELECT id FROM books WHERE title = 'Middlemarch'")
        .fetch_one(b.engine.storage().pool())
        .await
        .unwrap();
    let listed = b.engine.list_highlights(there).await.unwrap();
    assert_eq!(listed.len(), 1, "the highlight is stored and listed");
    assert_eq!(
        listed[0].origin,
        HighlightOrigin::Unknown("scanned_margin".into())
    );
    assert_eq!(
        listed[0].pos_kind,
        Some(PosKind::Unknown("pdf_quad".into()))
    );
    let at = b.engine.highlight_positions(there).await.unwrap().remove(0);
    assert_eq!(at.pos0.as_deref(), Some("q1:0.1,0.2"));
    let copies = b.engine.copies_for_book(there).await.unwrap();
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0].form, Some(CopyForm::Unknown("audio".into())));
    assert_eq!(copies[0].tenure, Tenure::Unknown("library_loan".into()));
}

#[tokio::test]
async fn an_earlier_builds_stamp_that_is_no_date_arrives_and_is_kept() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let book = add_book(&a, "Middlemarch").await;
    // A stands in for a build before the index, which stored the stamp as it read it.
    sqlx::query("DROP INDEX idx_highlights_marked")
        .execute(a.engine.storage().pool())
        .await
        .unwrap();
    sqlx::query(&format!(
        "INSERT INTO highlights (book_id, text, page, source, ko_datetime, identity_hash,
                                 created_at, origin)
         VALUES ({book}, 'Who can quit young lives after being long in company with them?',
                 838, 'koreader', 'now', 'earlier-1', 1, 'koreader')"
    ))
    .execute(a.engine.storage().pool())
    .await
    .unwrap();
    converge(&[&a, &b], &server).await;

    let there: i64 = sqlx::query_scalar("SELECT id FROM books WHERE title = 'Middlemarch'")
        .fetch_one(b.engine.storage().pool())
        .await
        .unwrap();
    assert_eq!(b.engine.list_highlights(there).await.unwrap().len(), 1);
    let stamp: Option<String> = sqlx::query_scalar("SELECT ko_datetime FROM highlights")
        .fetch_one(b.engine.storage().pool())
        .await
        .unwrap();
    assert_eq!(stamp.as_deref(), Some("now"));
}
