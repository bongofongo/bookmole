//! What a sync told, kept until shown, and saves from a base an editor was given, with real
//! engines syncing through [`TestServer`].

use super::Receiver;
use super::engine_tests::{Device, add_book, create, device, join, reopen, sync, synced_pair};
use super::test_server::TestServer;
use super::{
    FileRefusal, FilesOutcome, SYNC_NOTICES_PER_KIND as KEPT_PER_KIND, SyncConflict, SyncIfDue,
    SyncOutcome, SyncRow, SyncRowPlace, SyncTitled, SyncTold,
};
use crate::error::EngineError;
use crate::storage::NoteRecord;
use crate::{Book, NewNoteInput, StoredNow};

const PRELUDE: &str = "Who that cares much to know the history of man has not dwelt on the life \
                       of Saint Theresa?";
const THERE: &str = "Here and there is born a Saint Theresa, foundress of nothing.";
const TYPED_HERE: &str = "Her flame quickly burned up that light fuel.";

async fn rewrite(d: &Device, body: &str) {
    sqlx::query("UPDATE note_bodies SET body = ?")
        .bind(body)
        .execute(d.engine.storage().pool())
        .await
        .unwrap();
}

/// Both devices rewrite the shared note at once, `b` first; `a`'s newer edit reaches the server
/// first, so `b`'s next sync finds the conflict.
async fn clash(a: &Device, b: &Device, server: &TestServer) {
    rewrite(b, TYPED_HERE).await;
    rewrite(a, THERE).await;
    assert!(sync(a, server).await.sent);
}

async fn noted_pair(server: &TestServer) -> (Device, Device, NoteRecord) {
    let (a, b) = (device().await, device().await);
    let code = create(&a, server).await;
    join(&b, server, &code).await;
    let (_, on_b) = shared_note(&a, &b, server).await;
    (a, b, on_b)
}

fn is_body_conflict(told: &SyncTold) -> bool {
    matches!(told, SyncTold::Conflict { row, field, .. }
        if row.collection == "note_bodies" && field == "body")
}

/// An automatic sync, due because the schedule's clock is far ahead.
async fn automatic(d: &Device, server: &TestServer) -> SyncOutcome {
    let far = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    *d.engine.sync.auto.clock.lock().unwrap() =
        Some(i64::try_from(far).unwrap() + 30 * 24 * 3_600_000);
    match d
        .engine
        .sync_if_due_with(|_| Ok(server.clone()), Receiver::default())
        .await
        .unwrap()
    {
        SyncIfDue::Ran(outcome) => *outcome,
        other => panic!("expected an automatic sync, got {other:?}"),
    }
}

#[tokio::test]
async fn a_conflict_an_automatic_sync_found_is_listed_after_a_restart_until_marked_seen() {
    let server = TestServer::default();
    let (a, b, note) = noted_pair(&server).await;
    clash(&a, &b, &server).await;

    let outcome = automatic(&b, &server).await;
    assert!(!outcome.conflicts.is_empty(), "{outcome:?}");
    assert_eq!(
        outcome.notices.len(),
        outcome.conflicts.len(),
        "{outcome:?}"
    );

    let b = reopen(b).await;
    let listed = b.engine.sync_notices().await.unwrap();
    let ids: Vec<i64> = listed.iter().map(|n| n.id).collect();
    let mut told = outcome.notices.clone();
    told.sort_unstable();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, told);
    let told = listed
        .iter()
        .find(|n| is_body_conflict(&n.told))
        .expect("the body conflict is listed");
    assert_eq!(told.place.note.as_ref().map(|t| t.id), Some(note.id));
    assert_eq!(
        told.place.book.as_ref().and_then(|t| t.title.as_deref()),
        Some("Middlemarch")
    );
    assert!(listed.iter().all(|n| !n.place_removed));

    // Told again by a later sync, the same conflict keeps its id.
    rewrite(&b, "Again, here.").await;
    rewrite(&a, "Again, there.").await;
    assert!(sync(&a, &server).await.sent);
    let again = sync(&b, &server).await;
    assert!(!again.conflicts.is_empty());
    assert!(again.notices.iter().all(|id| ids.contains(id)), "{again:?}");

    b.engine.mark_sync_notices_seen(&ids).await.unwrap();
    let b = reopen(b).await;
    assert!(b.engine.sync_notices().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_conflict_whose_note_was_removed_is_still_told_with_its_title_then() {
    let server = TestServer::default();
    let (a, b, note) = noted_pair(&server).await;
    clash(&a, &b, &server).await;
    assert!(!sync(&b, &server).await.conflicts.is_empty());
    b.engine.delete_note(&note).await.unwrap();

    let listed = b.engine.sync_notices().await.unwrap();
    let removed = listed
        .iter()
        .find(|n| is_body_conflict(&n.told))
        .expect("the conflict is still told");
    assert!(removed.place_removed);
    assert_eq!(
        removed
            .place
            .note
            .as_ref()
            .map(|t| (t.id, t.title.as_deref())),
        Some((note.id, Some("Prelude")))
    );
}

fn conflict(n: usize) -> SyncConflict {
    SyncConflict {
        row: SyncRow {
            collection: "books".into(),
            key: Some(format!("[{n}]")),
        },
        field: "title".into(),
        remote_won: true,
        place: SyncRowPlace {
            book: Some(SyncTitled {
                id: i64::try_from(n).unwrap(),
                title: Some("Middlemarch".into()),
            }),
            note: None,
        },
    }
}

#[tokio::test]
async fn each_kind_keeps_its_newest_notices_and_a_flood_of_one_never_pushes_out_another() {
    let d = device().await;
    let storage = d.engine.storage();
    let copied = SyncOutcome {
        copied_here: true,
        ..Default::default()
    };
    storage.keep_sync_notices(&copied, 100).await.unwrap();
    let many = usize::try_from(KEPT_PER_KIND).unwrap() + 30;
    let flood = SyncOutcome {
        conflicts: (0..many).map(conflict).collect(),
        ..Default::default()
    };
    storage.keep_sync_notices(&flood, 200).await.unwrap();
    let newer = SyncOutcome {
        conflicts: (many..many + 5).map(conflict).collect(),
        ..Default::default()
    };
    storage.keep_sync_notices(&newer, 300).await.unwrap();

    let listed = d.engine.sync_notices().await.unwrap();
    let conflicts: Vec<&SyncRow> = listed
        .iter()
        .filter_map(|n| match &n.told {
            SyncTold::Conflict { row, .. } => Some(row),
            _ => None,
        })
        .collect();
    assert_eq!(conflicts.len(), usize::try_from(KEPT_PER_KIND).unwrap());
    let newest = format!("[{}]", many + 4);
    assert_eq!(conflicts[0].key.as_deref(), Some(newest.as_str()));
    assert!(
        conflicts.iter().all(|r| r.key.as_deref() != Some("[0]")),
        "the oldest conflict was kept"
    );
    assert!(listed.iter().any(|n| n.told == SyncTold::CopiedHere));

    d.engine.mark_all_sync_notices_seen().await.unwrap();
    assert!(d.engine.sync_notices().await.unwrap().is_empty());
}

#[tokio::test]
async fn what_a_sync_found_standing_is_read_after_a_restart_and_forgotten_on_leave() {
    let server = TestServer::default();
    let (a, _b) = synced_pair(&server).await;
    let outcome = SyncOutcome {
        needs_update: true,
        copied_here: true,
        files: Some(FilesOutcome {
            stopped: Some(FileRefusal::OverAllowance),
            ..Default::default()
        }),
        ..Default::default()
    };
    a.engine
        .storage()
        .keep_sync_notices(&outcome, 500)
        .await
        .unwrap();

    let a = reopen(a).await;
    let stops = a.engine.sync_stops().await.unwrap().expect("kept");
    assert!(stops.needs_update && !stops.blocked);
    assert_eq!(stops.files_stopped, Some(FileRefusal::OverAllowance));
    assert_eq!(stops.covers_stopped, None);
    assert!(!a.engine.sync_notices().await.unwrap().is_empty());

    a.engine.leave_sync_library().await.unwrap();
    assert!(a.engine.sync_notices().await.unwrap().is_empty());
    assert_eq!(a.engine.sync_stops().await.unwrap(), None);
}

async fn shared_note(a: &Device, b: &Device, server: &TestServer) -> (NoteRecord, NoteRecord) {
    let book = a
        .engine
        .storage()
        .upsert_book(
            &Book {
                title: Some("Middlemarch".into()),
                authors: vec!["George Eliot".into()],
                isbn_13: Some("9780141439549".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let created = a
        .engine
        .create_note(NewNoteInput {
            book_id: Some(book),
            title: Some("Prelude".into()),
            body: PRELUDE.into(),
            ..Default::default()
        })
        .await
        .unwrap();
    sync(a, server).await;
    sync(b, server).await;
    let on_a = a.engine.get_note(created.id).await.unwrap().unwrap();
    let on_b = b
        .engine
        .storage()
        .note_by_path(&on_a.file_path)
        .await
        .unwrap()
        .unwrap();
    (on_a, on_b)
}

fn stored_body(e: EngineError) -> crate::BasedBody {
    match e {
        EngineError::ChangedSinceRead { now, .. } => match *now {
            StoredNow::NoteBody(b) => b,
            other => panic!("expected a note body, got {other:?}"),
        },
        other => panic!("expected changed_since_read, got {other:?}"),
    }
}

#[tokio::test]
async fn a_save_from_a_base_a_sync_changed_is_refused_writes_nothing_and_succeeds_from_the_new_base()
 {
    let server = TestServer::default();
    let (a, b) = (device().await, device().await);
    let code = create(&a, &server).await;
    join(&b, &server, &code).await;
    let (on_a, on_b) = shared_note(&a, &b, &server).await;

    // An editor opens the note here; meanwhile the other device's edit arrives.
    let given = b.engine.note_body_based(&on_b).await.unwrap();
    assert_eq!(given.body, PRELUDE);
    a.engine.update_note_body(&on_a, THERE).await.unwrap();
    sync(&a, &server).await;
    sync(&b, &server).await;

    let typed = format!("{PRELUDE}\n\n{TYPED_HERE}");
    let refused = b
        .engine
        .update_note_body_from(&on_b, &given.base, &typed)
        .await
        .unwrap_err();
    let now = stored_body(refused);
    assert_eq!(now.body, THERE);
    assert_eq!(b.engine.note_body(&on_b).unwrap(), THERE);
    let indexed = b.engine.storage().indexed_body(on_b.id).await.unwrap();
    assert_eq!(indexed.as_deref().map(str::trim_end), Some(THERE));

    // A part saved from the old base is refused the same way.
    let part = b
        .engine
        .update_note_part_from(on_b.id, 1, &given.base, TYPED_HERE)
        .await
        .unwrap_err();
    assert_eq!(stored_body(part).base, now.base);

    // Saved from the base the refusal gave, the reader's merge lands, and reaches `a`.
    let merged = format!("{THERE}\n\n{TYPED_HERE}");
    let saved = b
        .engine
        .update_note_body_from(&on_b, &now.base, &merged)
        .await
        .unwrap();
    assert_eq!(saved.body, merged);
    assert_eq!(saved, b.engine.note_body_based(&on_b).await.unwrap());
    sync(&b, &server).await;
    sync(&a, &server).await;
    assert_eq!(a.engine.note_body(&on_a).unwrap(), merged);

    // The base a save answers is the one to save from next.
    let (parts, base) = b
        .engine
        .update_note_part_from(on_b.id, 1, &saved.base, TYPED_HERE)
        .await
        .unwrap();
    assert_eq!(parts.len(), 1);
    assert_eq!(base, b.engine.note_body_based(&on_b).await.unwrap().base);
}

#[tokio::test]
async fn an_annotation_is_saved_only_over_the_one_the_editor_was_given() {
    let d = device().await;
    let book = add_book(&d, "Middlemarch").await;
    let highlight = d
        .engine
        .storage()
        .insert_highlight(
            book,
            &crate::storage::NewHighlight {
                text: "a Saint Theresa, foundress of nothing".into(),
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
        .unwrap()
        .expect("inserted");
    d.engine
        .set_annotation(highlight, Some("written elsewhere"))
        .await
        .unwrap();

    let refused = d
        .engine
        .set_annotation_from(highlight, None, Some("typed here"))
        .await
        .unwrap_err();
    assert!(
        matches!(
            refused,
            EngineError::ChangedSinceRead { ref now, .. }
                if **now == StoredNow::Annotation(Some("written elsewhere".into()))
        ),
        "{refused:?}"
    );
    d.engine
        .set_annotation_from(highlight, Some("written elsewhere"), Some("typed here"))
        .await
        .unwrap();
    let stored: Option<String> =
        sqlx::query_scalar("SELECT annotation FROM highlights WHERE id = ?")
            .bind(highlight)
            .fetch_one(d.engine.storage().pool())
            .await
            .unwrap();
    assert_eq!(stored.as_deref(), Some("typed here"));
}
