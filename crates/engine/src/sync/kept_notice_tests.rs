//! What a sync told, kept until shown, and saves from a base an editor was given, with real
//! engines syncing through [`TestServer`].

use super::Receiver;
use super::engine_tests::{Device, add_book, create, device, join, reopen, sync, synced_pair};
use super::test_server::TestServer;
use super::{
    FileRefusal, FilesOutcome, SYNC_NOTICES_PER_KIND as KEPT_PER_KIND, SyncConflict, SyncIfDue,
    SyncNoticeMark, SyncOutcome, SyncRow, SyncRowPlace, SyncTitled, SyncTold,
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
    let shown: Vec<SyncNoticeMark> = listed
        .iter()
        .map(|n| SyncNoticeMark {
            id: n.id,
            rev: n.rev,
        })
        .collect();
    let mut told = outcome.notices.clone();
    told.sort_by_key(|m| m.id);
    let mut sorted = shown.clone();
    sorted.sort_by_key(|m| m.id);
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

    // Told again by a later sync, the same conflict keeps its id with a greater rev, so marking
    // the earlier listing seen leaves it.
    rewrite(&b, "Again, here.").await;
    rewrite(&a, "Again, there.").await;
    assert!(sync(&a, &server).await.sent);
    let again = sync(&b, &server).await;
    assert!(!again.conflicts.is_empty());
    assert!(!again.notices.is_empty(), "{again:?}");
    for m in &again.notices {
        let before = shown.iter().find(|s| s.id == m.id).expect("the same id");
        assert!(m.rev > before.rev, "{m:?} {before:?}");
    }
    b.engine.mark_sync_notices_seen(&shown).await.unwrap();
    let left = b.engine.sync_notices().await.unwrap();
    assert_eq!(left.len(), again.notices.len(), "{left:?}");

    b.engine
        .mark_sync_notices_seen(&again.notices)
        .await
        .unwrap();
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
    storage
        .keep_sync_notices(&copied, 100, false)
        .await
        .unwrap();
    let many = usize::try_from(KEPT_PER_KIND).unwrap() + 30;
    let flood = SyncOutcome {
        conflicts: (0..many).map(conflict).collect(),
        ..Default::default()
    };
    let kept = storage
        .keep_sync_notices(&flood, 200, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept.len(), usize::try_from(KEPT_PER_KIND).unwrap());
    let listed_ids: Vec<i64> = d
        .engine
        .sync_notices()
        .await
        .unwrap()
        .iter()
        .map(|n| n.id)
        .collect();
    assert!(kept.iter().all(|m| listed_ids.contains(&m.id)));
    let newer = SyncOutcome {
        conflicts: (many..many + 5).map(conflict).collect(),
        ..Default::default()
    };
    storage.keep_sync_notices(&newer, 300, false).await.unwrap();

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

    // Marking all seen up to what was listed leaves what a later sync told.
    let up_to = listed.iter().map(|n| n.rev).max().unwrap();
    let later = SyncOutcome {
        copied_elsewhere: true,
        ..Default::default()
    };
    storage.keep_sync_notices(&later, 400, false).await.unwrap();
    d.engine.mark_all_sync_notices_seen(up_to).await.unwrap();
    let left = d.engine.sync_notices().await.unwrap();
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0].told, SyncTold::CopiedElsewhere);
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
        .keep_sync_notices(&outcome, 500, true)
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
    let before = mark(&b).await;
    let refused = b
        .engine
        .update_note_body_from(&on_b, &given.base, &typed)
        .await
        .unwrap_err();
    assert_eq!(
        unsent_since(&b, &before).await,
        None,
        "a refused save left a change to send"
    );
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

async fn mark(d: &Device) -> fongo_sync_sqlite::Mark {
    let mut conn = d.engine.storage().pool().acquire().await.unwrap();
    super::replica().unwrap().mark(&mut conn).await.unwrap()
}

/// When the first and last local writes since `mark` that no collect has taken were made.
async fn unsent_since(d: &Device, mark: &fongo_sync_sqlite::Mark) -> Option<(i64, i64)> {
    let mut conn = d.engine.storage().pool().acquire().await.unwrap();
    super::replica()
        .unwrap()
        .unsent_since(&mut conn, mark)
        .await
        .unwrap()
}

/// A note whose file holds PRELUDE while another device's THERE has been applied and is not yet
/// written to the file, as between a sync's apply and its file pass.
async fn arrived_not_written(d: &Device) -> NoteRecord {
    let created = d
        .engine
        .create_note(NewNoteInput {
            title: Some("Prelude".into()),
            body: PRELUDE.into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let note = d.engine.get_note(created.id).await.unwrap().unwrap();
    let pool = d.engine.storage().pool();
    sqlx::query("UPDATE note_bodies SET body = ? WHERE note_id = ?")
        .bind(THERE)
        .bind(note.id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO note_files_due (note_id, contested) VALUES (?, 0)")
        .bind(note.id)
        .execute(pool)
        .await
        .unwrap();
    note
}

#[tokio::test]
async fn text_arrived_and_not_yet_in_the_file_is_shown_before_a_save_can_replace_it() {
    let d = device().await;
    let note = arrived_not_written(&d).await;

    let given = d.engine.note_body_based(&note).await.unwrap();
    assert_eq!(given.body, d.engine.note_body(&note).unwrap());
    let typed = format!("{}\n\n{TYPED_HERE}", given.body);
    let now = stored_body(
        d.engine
            .update_note_body_from(&note, &given.base, &typed)
            .await
            .unwrap_err(),
    );
    assert_eq!(now.body, THERE);
    assert_eq!(d.engine.note_body(&note).unwrap(), PRELUDE);

    let merged = format!("{THERE}\n\n{TYPED_HERE}");
    d.engine
        .update_note_body_from(&note, &now.base, &merged)
        .await
        .unwrap();
    assert_eq!(d.engine.note_body(&note).unwrap(), merged);
    assert_eq!(d.engine.note_body_based(&note).await.unwrap().body, merged);
    assert_eq!(
        d.engine.storage().note_file_due(note.id).await.unwrap(),
        None,
        "the reader settled it"
    );
}

#[tokio::test]
async fn an_outside_edit_while_text_arrived_is_shown_before_anything_replaces_it() {
    let d = device().await;
    let note = arrived_not_written(&d).await;
    let given = d.engine.note_body_based(&note).await.unwrap();
    let path = d.engine.note_path(&note).unwrap();
    let content = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, content.replace(PRELUDE, "Edited outside the app.")).unwrap();

    let typed = format!("{}\n\n{TYPED_HERE}", given.body);
    let first = stored_body(
        d.engine
            .update_note_body_from(&note, &given.base, &typed)
            .await
            .unwrap_err(),
    );
    assert_eq!(first.body, "Edited outside the app.");
    let second = stored_body(
        d.engine
            .update_note_body_from(&note, &first.base, &typed)
            .await
            .unwrap_err(),
    );
    assert_eq!(second.body, THERE);
    let file = d.engine.note_body(&note).unwrap();
    assert!(file.contains("Edited outside the app."), "{file}");

    let merged = format!("Edited outside the app.\n\n{THERE}");
    d.engine
        .update_note_body_from(&note, &second.base, &merged)
        .await
        .unwrap();
    assert_eq!(d.engine.note_body(&note).unwrap(), merged);
}

#[tokio::test]
async fn a_write_of_the_index_waits_while_a_based_save_holds_its_check() {
    let d = device().await;
    let created = d
        .engine
        .create_note(NewNoteInput {
            title: Some("Prelude".into()),
            body: PRELUDE.into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let note = d.engine.get_note(created.id).await.unwrap().unwrap();
    let given = d.engine.note_body_based(&note).await.unwrap();
    let (reached_tx, reached) = tokio::sync::oneshot::channel();
    let (release, release_rx) = tokio::sync::oneshot::channel();
    *crate::based::SAVE_PAUSE.lock().unwrap() =
        Some((note.file_path.clone(), reached_tx, release_rx));

    let typed = format!("{PRELUDE}\n\n{TYPED_HERE}");
    let save = d.engine.update_note_body_from(&note, &given.base, &typed);
    let meanwhile = async {
        reached.await.unwrap();
        // What a sync's apply would write: it cannot land inside the save.
        let pool = d.engine.storage().pool().clone();
        let apply = tokio::spawn(async move {
            sqlx::query("UPDATE note_bodies SET body = ? WHERE note_id = ?")
                .bind(THERE)
                .bind(created.id)
                .execute(&pool)
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!apply.is_finished(), "a write landed inside the save");
        release.send(()).unwrap();
        apply.await
    };
    let (saved, applied) = tokio::join!(save, meanwhile);
    saved.unwrap();
    applied.unwrap().unwrap();
    let indexed = d.engine.storage().indexed_body(note.id).await.unwrap();
    assert_eq!(
        indexed.as_deref(),
        Some(THERE),
        "the later write landed after"
    );
}

#[tokio::test]
async fn a_sync_that_fails_keeps_no_notice_and_its_conflict_is_kept_by_the_next() {
    use super::test_server::RefusalCode;

    let server = TestServer::default();
    let (a, b, _) = noted_pair(&server).await;
    clash(&a, &b, &server).await;

    server.refuse_appends(Some(RefusalCode::NotEntitled));
    assert!(
        super::engine_tests::sync_with(&b, &server, Receiver::default())
            .await
            .is_err()
    );
    assert!(b.engine.sync_notices().await.unwrap().is_empty());
    server.refuse_appends(None);

    let got = sync(&b, &server).await;
    assert!(!got.conflicts.is_empty(), "{got:?}");
    let listed = b.engine.sync_notices().await.unwrap();
    assert!(
        listed.iter().any(|n| is_body_conflict(&n.told)),
        "{listed:?}"
    );
}
