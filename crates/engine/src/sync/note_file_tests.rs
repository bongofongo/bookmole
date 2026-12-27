//! Notes' files on the receiving device: written from what another device sent, and never
//! written over, moved or removed unless they are that device's own unchanged copy.

use std::path::{Path, PathBuf};

use super::engine_tests::{Device, create, device, join, sync};
use super::test_server::TestServer;
use crate::config::EngineConfig;
use crate::notes::{frontmatter_and_body, parse_frontmatter};
use crate::storage::{NoteFileNoticeKind, NoteRecord, SearchSource};
use crate::{Book, Engine, NewNoteInput, SyncOutcome, UnwrittenReason};

const PRELUDE: &str = "Who that cares much to know the history of man has not dwelt on the life \
                       of Saint Theresa?";
const EDITED_THERE: &str = "Here and there is born a Saint Theresa, foundress of nothing.";
const EDITED_HERE: &str = "Her flame quickly burned up that light fuel.";

async fn pair(server: &TestServer) -> (Device, Device) {
    let (a, b) = (device().await, device().await);
    let code = create(&a, server).await;
    join(&b, server, &code).await;
    (a, b)
}

async fn middlemarch(d: &Device) -> i64 {
    let book = Book {
        title: Some("Middlemarch".into()),
        authors: vec!["George Eliot".into()],
        isbn_13: Some("9780141439549".into()),
        ..Default::default()
    };
    d.engine.storage().upsert_book(&book, None).await.unwrap()
}

/// A note on `a` with a book, page and location, synced to `b`; its row on each.
async fn shared_note(a: &Device, b: &Device, server: &TestServer) -> (NoteRecord, NoteRecord) {
    let book = middlemarch(a).await;
    let created = a
        .engine
        .create_note(NewNoteInput {
            book_id: Some(book),
            page: Some(3),
            location: Some("Prelude".into()),
            title: Some("Prelude".into()),
            body: PRELUDE.into(),
            ..Default::default()
        })
        .await
        .unwrap();
    sync(a, server).await;
    let got = sync(b, server).await;
    let on_a = a.engine.get_note(created.id).await.unwrap().unwrap();
    let on_b = note_at(b, &on_a.file_path).await.unwrap();
    let written = got.note_files.as_ref().map(|n| n.written.clone());
    assert_eq!(written, Some(vec![on_b.id]), "{got:?}");
    (on_a, on_b)
}

async fn note_at(d: &Device, path: &str) -> Option<NoteRecord> {
    d.engine.storage().note_by_path(path).await.unwrap()
}

fn file(d: &Device, rel: &str) -> PathBuf {
    d.engine.vault_dir().join(rel)
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn body_of(path: &Path) -> String {
    frontmatter_and_body(&read(path)).1.trim_end().to_string()
}

/// Every file under `dir`, relative to it.
fn files_under(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                walk(root, &path, out);
            } else {
                out.push(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

fn copy_beside(rel: &str) -> String {
    format!("{}.conflict.md", rel.strip_suffix(".md").unwrap())
}

async fn indexed_body(d: &Device, id: i64) -> String {
    d.engine
        .storage()
        .indexed_body(id)
        .await
        .unwrap()
        .unwrap_or_default()
        .trim_end()
        .to_string()
}

fn attention(o: &SyncOutcome) -> Vec<(NoteFileNoticeKind, String)> {
    o.note_files
        .iter()
        .flat_map(|n| &n.attention)
        .map(|n| (n.kind, n.file.clone()))
        .collect()
}

#[tokio::test]
async fn a_note_made_on_one_device_is_a_whole_file_on_the_other() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, on_b) = shared_note(&a, &b, &server).await;

    let there = read(&file(&a, &on_a.file_path));
    let here = read(&file(&b, &on_b.file_path));
    let (fm_a, body_a) = parse_frontmatter(&there);
    let (fm_b, body_b) = parse_frontmatter(&here);
    assert_eq!(body_a, body_b);
    let keys = |fm: &[(String, String)]| fm.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>();
    assert_eq!(keys(&fm_a), keys(&fm_b));
    for (k, v) in &fm_a {
        let theirs = &fm_b.iter().find(|(key, _)| key == k).unwrap().1;
        if k == "created" {
            let secs = |s: &str| {
                time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
                    .unwrap()
                    .unix_timestamp()
            };
            assert!((secs(v) - secs(theirs)).abs() <= 1, "{v} {theirs}");
        } else {
            assert_eq!(v, theirs, "{k}");
        }
    }
    assert_eq!(b.engine.note_body(&on_b).unwrap(), PRELUDE);

    b.engine.update_note_body(&on_b, EDITED_HERE).await.unwrap();
    assert_eq!(body_of(&file(&b, &on_b.file_path)), EDITED_HERE);
    b.engine.refresh_note_from_disk(&on_b).await.unwrap();
    sync(&b, &server).await;
    let got = sync(&a, &server).await;
    assert_eq!(body_of(&file(&a, &on_a.file_path)), EDITED_HERE);
    assert!(attention(&got).is_empty(), "{got:?}");
    assert_eq!(
        read(&file(&a, &on_a.file_path)),
        there.replace(PRELUDE, EDITED_HERE),
        "the header of the file there was kept"
    );
}

#[tokio::test]
async fn an_edit_elsewhere_updates_a_file_untouched_here_and_keeps_its_header() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, on_b) = shared_note(&a, &b, &server).await;
    let path = file(&b, &on_b.file_path);
    let before = read(&path);

    a.engine
        .update_note_body(&on_a, EDITED_THERE)
        .await
        .unwrap();
    sync(&a, &server).await;
    let got = sync(&b, &server).await;
    assert_eq!(
        got.note_files.as_ref().map(|n| n.written.clone()),
        Some(vec![on_b.id])
    );
    assert_eq!(read(&path), before.replace(PRELUDE, EDITED_THERE));
    assert!(attention(&got).is_empty());
    assert!(!file(&b, &copy_beside(&on_b.file_path)).exists());

    // Nothing arrives: the file is left alone and nothing is said.
    let quiet = sync(&b, &server).await;
    assert_eq!(quiet.note_files, None, "{quiet:?}");

    // A file the reader removed here is not made again by a later arrival.
    std::fs::remove_file(&path).unwrap();
    a.engine.update_note_body(&on_a, EDITED_HERE).await.unwrap();
    sync(&a, &server).await;
    sync(&b, &server).await;
    assert!(!path.exists());
    assert_eq!(indexed_body(&b, on_b.id).await, EDITED_HERE);
}

#[tokio::test]
async fn a_file_edited_here_is_kept_the_arrival_goes_beside_it_and_the_edit_is_sent() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, on_b) = shared_note(&a, &b, &server).await;
    let path = file(&b, &on_b.file_path);
    let edited = read(&path).replace(PRELUDE, EDITED_HERE);
    std::fs::write(&path, &edited).unwrap();

    a.engine
        .update_note_body(&on_a, EDITED_THERE)
        .await
        .unwrap();
    sync(&a, &server).await;
    let got = sync(&b, &server).await;

    assert_eq!(read(&path), edited, "the reader's file was written over");
    let copy = copy_beside(&on_b.file_path);
    assert_eq!(body_of(&file(&b, &copy)), EDITED_THERE);
    assert_eq!(
        attention(&got),
        [(NoteFileNoticeKind::Conflict, on_b.file_path.clone())]
    );
    let listed = b.engine.note_file_notices().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].copy.as_deref(), Some(copy.as_str()));
    assert_eq!(listed[0].note_id, Some(on_b.id));
    assert!(
        b.engine
            .search_marks("foundress", Some(SearchSource::Note), None, 10)
            .await
            .unwrap()
            .is_empty(),
        "a conflict copy was indexed"
    );

    // The reader's edit is the note's text again, and reaches the other device.
    sync(&b, &server).await;
    sync(&a, &server).await;
    assert_eq!(indexed_body(&a, on_a.id).await, EDITED_HERE);
    assert_eq!(body_of(&file(&a, &on_a.file_path)), EDITED_HERE);
    assert_eq!(read(&path), edited);

    // Removing the copy settles it.
    std::fs::remove_file(file(&b, &copy)).unwrap();
    assert!(b.engine.note_file_notices().await.unwrap().is_empty());
    // A second arrival over the reader's now-sent edit replaces the file: it was read in.
    a.engine
        .update_note_body(&on_a, EDITED_THERE)
        .await
        .unwrap();
    sync(&a, &server).await;
    let again = sync(&b, &server).await;
    assert!(attention(&again).is_empty(), "{again:?}");
    assert_eq!(body_of(&path), EDITED_THERE);
}

#[tokio::test]
async fn a_concurrent_edit_read_in_here_that_loses_to_the_other_device_keeps_its_file() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, on_b) = shared_note(&a, &b, &server).await;
    let path = file(&b, &on_b.file_path);
    let edited = read(&path).replace(PRELUDE, EDITED_HERE);
    std::fs::write(&path, &edited).unwrap();
    b.engine.refresh_note_from_disk(&on_b).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    a.engine
        .update_note_body(&on_a, EDITED_THERE)
        .await
        .unwrap();
    sync(&a, &server).await;
    let got = sync(&b, &server).await;
    assert!(
        got.conflicts
            .iter()
            .any(|c| c.row.collection == "note_bodies" && c.remote_won),
        "{got:?}"
    );
    assert_eq!(read(&path), edited);
    assert_eq!(
        body_of(&file(&b, &copy_beside(&on_b.file_path))),
        EDITED_THERE
    );
    assert_eq!(
        attention(&got),
        [(NoteFileNoticeKind::Conflict, on_b.file_path.clone())]
    );
    sync(&b, &server).await;
    sync(&a, &server).await;
    assert_eq!(indexed_body(&a, on_a.id).await, EDITED_HERE);
}

#[tokio::test]
async fn a_change_elsewhere_that_leaves_the_text_alone_never_touches_an_edited_file() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, on_b) = shared_note(&a, &b, &server).await;
    let path = file(&b, &on_b.file_path);
    let edited = read(&path).replace(PRELUDE, EDITED_HERE);
    std::fs::write(&path, &edited).unwrap();

    sqlx::query("UPDATE notes SET page = 5 WHERE id = ?")
        .bind(on_a.id)
        .execute(a.engine.storage().pool())
        .await
        .unwrap();
    sync(&a, &server).await;
    let got = sync(&b, &server).await;
    assert!(got.received);
    assert_eq!(got.note_files, None, "{got:?}");
    assert_eq!(read(&path), edited);
    assert!(!file(&b, &copy_beside(&on_b.file_path)).exists());
    assert_eq!(indexed_body(&b, on_b.id).await, PRELUDE);
}

async fn rename_on(d: &Device, note: &NoteRecord, to: &str) {
    sqlx::query("UPDATE notes SET file_path = ? WHERE id = ?")
        .bind(to)
        .bind(note.id)
        .execute(d.engine.storage().pool())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_move_elsewhere_moves_an_untouched_file_and_leaves_an_edited_one() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, on_b) = shared_note(&a, &b, &server).await;
    let old = file(&b, &on_b.file_path);
    let content = read(&old);

    rename_on(&a, &on_a, "eliot/prelude.md").await;
    sync(&a, &server).await;
    let got = sync(&b, &server).await;
    assert!(!old.exists(), "the own copy stayed behind");
    assert_eq!(read(&file(&b, "eliot/prelude.md")), content);
    assert!(attention(&got).is_empty(), "{got:?}");
    let moved = note_at(&b, "eliot/prelude.md").await.unwrap();
    assert_eq!(b.engine.note_body(&moved).unwrap(), PRELUDE);

    // Edited here, then moved there: the edited file stays, the note is written anew.
    let here = file(&b, "eliot/prelude.md");
    let edited = content.replace(PRELUDE, EDITED_HERE);
    std::fs::write(&here, &edited).unwrap();
    let on_a = a.engine.get_note(on_a.id).await.unwrap().unwrap();
    rename_on(&a, &on_a, "eliot/saint-theresa.md").await;
    sync(&a, &server).await;
    let got = sync(&b, &server).await;
    assert_eq!(read(&here), edited);
    assert_eq!(body_of(&file(&b, "eliot/saint-theresa.md")), PRELUDE);
    assert_eq!(
        attention(&got),
        [(
            NoteFileNoticeKind::LeftAfterMove,
            "eliot/prelude.md".to_string()
        )]
    );
    let listed = b.engine.note_file_notices().await.unwrap();
    assert_eq!(
        listed[0].moved_to.as_deref(),
        Some("eliot/saint-theresa.md")
    );
    std::fs::remove_file(&here).unwrap();
    assert!(b.engine.note_file_notices().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_delete_elsewhere_leaves_the_file_here_and_says_so() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, on_b) = shared_note(&a, &b, &server).await;
    let path = file(&b, &on_b.file_path);
    let content = read(&path);

    a.engine.delete_note(&on_a).await.unwrap();
    sync(&a, &server).await;
    let got = sync(&b, &server).await;
    assert_eq!(read(&path), content, "the file went with the note");
    assert!(note_at(&b, &on_b.file_path).await.is_none());
    assert_eq!(
        attention(&got),
        [(NoteFileNoticeKind::LeftAfterDelete, on_b.file_path.clone())]
    );
    let listed = b.engine.note_file_notices().await.unwrap();
    assert_eq!(listed[0].note_id, None);
    assert_eq!(listed[0].title, "Prelude");

    // A file left after a delete is never adopted again, edited or not.
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    std::fs::write(&path, content.replace(PRELUDE, EDITED_HERE)).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(later)
        .unwrap();
    b.engine.reconcile_vault().await.unwrap();
    let quiet = sync(&b, &server).await;
    assert_eq!(quiet.note_files, None, "{quiet:?}");
    assert!(note_at(&b, &on_b.file_path).await.is_none());
    assert!(
        b.engine
            .search_marks("light fuel", Some(SearchSource::Note), None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    sync(&a, &server).await;
    assert!(note_at(&a, &on_a.file_path).await.is_none());

    let id = listed[0].id;
    assert!(b.engine.dismiss_note_file_notice(id).await.unwrap());
    assert!(path.exists());
    assert!(b.engine.note_file_notices().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_file_already_at_the_path_that_this_device_never_wrote_is_kept() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let id = raw_note(&a, "eliot/prelude.md", PRELUDE).await;
    let path = file(&b, "eliot/prelude.md");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "the reader's own file\n").unwrap();
    let taken = file(&b, "eliot/prelude.conflict.md");
    std::fs::write(&taken, SENTINEL).unwrap();
    sync(&a, &server).await;
    let got = sync(&b, &server).await;
    assert_eq!(read(&path), "the reader's own file\n");
    assert_eq!(read(&taken), SENTINEL);
    assert_eq!(body_of(&file(&b, "eliot/prelude.conflict-2.md")), PRELUDE);
    assert_eq!(
        attention(&got),
        [(NoteFileNoticeKind::Conflict, "eliot/prelude.md".into())]
    );
    // Said once: a later sync with nothing new says nothing and writes no second copy.
    let quiet = sync(&b, &server).await;
    assert_eq!(quiet.note_files, None, "{quiet:?}");
    assert!(!file(&b, "eliot/prelude.conflict-3.md").exists());
    // The unknown file is not sent as the note's text.
    sync(&a, &server).await;
    assert_eq!(indexed_body(&a, id).await, PRELUDE);
}

async fn raw_note(d: &Device, file_path: &str, body: &str) -> i64 {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO notes (file_path, title, kind, created_at, last_modified)
         VALUES (?, 'Prelude', 'note', 1, 1) RETURNING id",
    )
    .bind(file_path)
    .fetch_one(d.engine.storage().pool())
    .await
    .unwrap();
    sqlx::query("INSERT INTO note_bodies (note_id, body) VALUES (?, ?)")
        .bind(id)
        .bind(body)
        .execute(d.engine.storage().pool())
        .await
        .unwrap();
    id
}

const SENTINEL: &str = "a file that is not the vault's";

#[cfg(unix)]
#[tokio::test]
async fn a_path_from_another_device_writes_nothing_outside_the_vault_or_over_a_file() {
    use std::os::unix::fs::symlink;

    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("x.md"), SENTINEL).unwrap();
    let vault = b.engine.vault_dir().to_path_buf();
    symlink(outside.path(), vault.join("outside")).unwrap();
    // A link inside the vault, at a folder and at a file a note names.
    std::fs::create_dir_all(vault.join("elsewhere")).unwrap();
    std::fs::write(vault.join("elsewhere/kept.md"), SENTINEL).unwrap();
    symlink(vault.join("elsewhere"), vault.join("linked")).unwrap();
    std::fs::create_dir_all(vault.join("eliot")).unwrap();
    symlink(
        vault.join("elsewhere/kept.md"),
        vault.join("eliot/linked.md"),
    )
    .unwrap();
    let before_outside = files_under(outside.path());
    let before_root = files_under(&b.root);

    let mut hostile = crate::notes::hostile_note_paths();
    hostile.push("outside/x.md".into());
    hostile.push("outside/new.md".into());
    for path in &hostile {
        raw_note(&a, path, "a body that came with the row").await;
    }
    raw_note(&a, "linked/new.md", "through a linked folder").await;
    raw_note(&a, "eliot/linked.md", "at a link").await;
    raw_note(
        &a,
        "eliot/middlemarch.md",
        "Miss Brooke had that kind of beauty",
    )
    .await;
    sync(&a, &server).await;
    let got = sync(&b, &server).await;

    assert_eq!(files_under(outside.path()), before_outside);
    assert_eq!(read(&outside.path().join("x.md")), SENTINEL);
    assert_eq!(read(&vault.join("elsewhere/kept.md")), SENTINEL);
    assert!(!vault.join("elsewhere/new.md").exists());
    let after_root = files_under(&b.root);
    let new: Vec<&String> = after_root
        .iter()
        .filter(|f| !before_root.contains(f))
        .filter(|f| f.starts_with("vault/"))
        .collect();
    assert_eq!(new, ["vault/eliot/middlemarch.md"], "{got:?}");
    let unwritten: Vec<(i64, UnwrittenReason)> = got
        .note_files
        .iter()
        .flat_map(|n| &n.unwritten)
        .map(|u| (u.note_id, u.reason))
        .collect();
    let folder_b = note_at(&b, "linked/new.md").await.unwrap().id;
    let link_b = note_at(&b, "eliot/linked.md").await.unwrap().id;
    assert!(
        unwritten.contains(&(folder_b, UnwrittenReason::NotAFile)),
        "{unwritten:?}"
    );
    assert!(
        unwritten.contains(&(link_b, UnwrittenReason::NotAFile)),
        "{unwritten:?}"
    );
    assert_eq!(got.refused_notes.len(), hostile.len(), "{got:?}");
    for id in &got.refused_notes {
        assert!(!unwritten.iter().any(|(u, _)| u == id));
    }
}

fn a_pool(d: &Device) -> &sqlx::SqlitePool {
    d.engine.storage().pool()
}

/// Whether the disk under `dir` takes two names differing only in case for one.
fn ignores_case(dir: &Path) -> bool {
    let probe = dir.join("Case-Probe");
    std::fs::write(&probe, "").unwrap();
    let same = dir.join("case-probe").exists();
    std::fs::remove_file(probe).unwrap();
    same
}

#[tokio::test]
async fn a_file_differing_only_in_case_is_never_written_over() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let vault = b.engine.vault_dir().to_path_buf();
    std::fs::create_dir_all(vault.join("eliot")).unwrap();
    std::fs::write(vault.join("eliot/Prelude.md"), SENTINEL).unwrap();
    raw_note(&a, "eliot/prelude.md", PRELUDE).await;
    raw_note(&a, "notes/finale.md", "the first of the twins").await;
    raw_note(&a, "Notes/Finale.md", "the second of the twins").await;
    sync(&a, &server).await;
    let got = sync(&b, &server).await;

    assert_eq!(read(&vault.join("eliot/Prelude.md")), SENTINEL);
    let twin = note_at(&b, "notes/finale.md").await.unwrap();
    assert_eq!(got.refused_notes, [twin.id], "{got:?}");
    let owner_file = vault.join("Notes/Finale.md");
    assert_eq!(body_of(&owner_file), "the second of the twins");
    if ignores_case(&vault) {
        assert_eq!(
            files_under(&vault.join("eliot")),
            ["Prelude.md", "prelude.conflict.md"]
        );
        assert_eq!(body_of(&vault.join("eliot/prelude.conflict.md")), PRELUDE);
        assert_eq!(files_under(&vault.join("notes")), ["Finale.md"]);
    } else {
        assert!(read(&vault.join("eliot/prelude.md")).contains(PRELUDE));
        assert!(!vault.join("notes/finale.md").exists());
    }
}

#[tokio::test]
async fn notes_that_arrived_before_files_were_written_get_theirs_at_the_next_open() {
    let server = TestServer::default();
    let (a, mut b) = pair(&server).await;
    let (_, on_b) = shared_note(&a, &b, &server).await;
    let path = file(&b, &on_b.file_path);
    let content = read(&path);
    std::fs::remove_file(&path).unwrap();
    for sql in ["DELETE FROM note_files", "DELETE FROM note_files_due"] {
        sqlx::query(sql).execute(a_pool(&b)).await.unwrap();
    }
    b.engine = Engine::open(EngineConfig::rooted_at(&b.root))
        .await
        .unwrap();
    assert_eq!(read(&path), content);
    assert_eq!(b.engine.note_body(&on_b).unwrap(), PRELUDE);

    // A file the earlier version wrote, holding the indexed body, is this device's own.
    sqlx::query("DELETE FROM note_files")
        .execute(a_pool(&b))
        .await
        .unwrap();
    let on_a = note_at(&a, &on_b.file_path).await.unwrap();
    a.engine
        .update_note_body(&on_a, EDITED_THERE)
        .await
        .unwrap();
    sync(&a, &server).await;
    let got = sync(&b, &server).await;
    assert!(attention(&got).is_empty(), "{got:?}");
    assert_eq!(body_of(&path), EDITED_THERE);
}

#[tokio::test]
async fn a_write_cut_short_leaves_no_file_that_is_read_as_a_note() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    raw_note(&a, "eliot/prelude.md", PRELUDE).await;
    sync(&a, &server).await;
    let vault = b.engine.vault_dir().to_path_buf();
    std::fs::create_dir_all(vault.join("eliot")).unwrap();
    let stale = vault.join("eliot/.bookmole-00000000deadbeef.tmp");
    std::fs::write(&stale, "---\nkind: note\n---\n\nWho that cares much").unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 3600);
    std::fs::File::options()
        .write(true)
        .open(&stale)
        .unwrap()
        .set_modified(old)
        .unwrap();
    let fresh = vault.join("eliot/.bookmole-00000000feedface.tmp");
    std::fs::write(&fresh, "a write still going on").unwrap();
    b.engine.reconcile_vault().await.unwrap();

    sync(&b, &server).await;
    assert_eq!(body_of(&vault.join("eliot/prelude.md")), PRELUDE);
    assert!(!stale.exists(), "a temp left by a cut-short write stayed");
    assert!(fresh.exists(), "a temp still being written was removed");
    b.engine.reconcile_vault().await.unwrap();
    assert!(
        b.engine
            .search_marks("still going", Some(SearchSource::Note), None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        files_under(&vault.join("eliot"))
            .iter()
            .filter(|f| f.ends_with(".md"))
            .count(),
        1
    );
}

#[tokio::test]
async fn a_body_longer_than_a_note_may_be_is_neither_taken_nor_written() {
    let d = device().await;
    let long = "x".repeat(crate::notes::NOTE_BODY_MAX + 1);
    assert!(
        d.engine
            .create_note(NewNoteInput {
                body: long.clone(),
                ..Default::default()
            })
            .await
            .is_err()
    );
    let id = raw_note(&d, "eliot/long.md", &long).await;
    sqlx::query("INSERT INTO note_files_due (note_id) VALUES (?)")
        .bind(id)
        .execute(a_pool(&d))
        .await
        .unwrap();
    let got = crate::note_files::bring_in(d.engine.storage(), d.engine.vault_dir())
        .await
        .unwrap();
    assert_eq!(
        got.unwritten,
        [crate::NoteFileUnwritten {
            note_id: id,
            reason: UnwrittenReason::TooLarge
        }]
    );
    assert!(!file(&d, "eliot/long.md").exists());
    let note = d.engine.get_note(id).await.unwrap().unwrap();
    std::fs::create_dir_all(file(&d, "eliot")).unwrap();
    std::fs::write(file(&d, "eliot/long.md"), "short\n").unwrap();
    assert!(
        d.engine
            .update_note_body(&note, &format!("{long} more"))
            .await
            .is_err()
    );
    assert_eq!(read(&file(&d, "eliot/long.md")), "short\n");
}

async fn reopen(d: &Device) -> Engine {
    Engine::open(EngineConfig::rooted_at(&d.root))
        .await
        .unwrap()
}

/// B reads in an edit of its own; A then edits the same note, so A's edit wins the conflict.
async fn contested_setup(
    a: &Device,
    b: &Device,
    server: &TestServer,
) -> (NoteRecord, NoteRecord, PathBuf, String) {
    let (on_a, on_b) = shared_note(a, b, server).await;
    let path = file(b, &on_b.file_path);
    let edited = read(&path).replace(PRELUDE, EDITED_HERE);
    std::fs::write(&path, &edited).unwrap();
    b.engine.refresh_note_from_disk(&on_b).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    a.engine
        .update_note_body(&on_a, EDITED_THERE)
        .await
        .unwrap();
    sync(a, server).await;
    (on_a, on_b, path, edited)
}

#[tokio::test]
async fn a_lost_conflict_keeps_its_file_across_a_sync_that_stops_before_its_files_and_a_restart() {
    let server = TestServer::default();
    let (a, mut b) = pair(&server).await;
    let (on_a, on_b, path, edited) = contested_setup(&a, &b, &server).await;
    let mut failing = super::Receiver::default();
    failing.faults.fail_after_rounds = true;
    assert!(
        super::engine_tests::sync_with(&b, &server, failing)
            .await
            .is_err()
    );
    b.engine = reopen(&b).await;
    sync(&b, &server).await;
    assert_eq!(read(&path), edited, "the edit made here was written over");
    assert_eq!(
        body_of(&file(&b, &copy_beside(&on_b.file_path))),
        EDITED_THERE
    );
    sync(&a, &server).await;
    assert_eq!(indexed_body(&a, on_a.id).await, EDITED_HERE);
}

#[tokio::test]
async fn a_lost_conflict_keeps_its_file_when_another_engine_opens_before_the_sync_finishes() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (_, on_b, path, edited) = contested_setup(&a, &b, &server).await;
    let mut failing = super::Receiver::default();
    failing.faults.fail_after_rounds = true;
    assert!(
        super::engine_tests::sync_with(&b, &server, failing)
            .await
            .is_err()
    );
    let other = reopen(&b).await;
    assert_eq!(read(&path), edited, "an open wrote over the edit made here");
    assert_eq!(
        body_of(&file(&b, &copy_beside(&on_b.file_path))),
        EDITED_THERE
    );
    drop(other);
    let got = sync(&b, &server).await;
    assert_eq!(read(&path), edited);
    assert!(
        b.engine
            .note_file_notices()
            .await
            .unwrap()
            .iter()
            .any(|n| n.kind == NoteFileNoticeKind::Conflict),
        "{got:?}"
    );
}

#[tokio::test]
async fn an_edit_of_the_header_alone_takes_the_arriving_body_and_sends_nothing_back() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, on_b) = shared_note(&a, &b, &server).await;
    let path = file(&b, &on_b.file_path);
    let tagged = read(&path).replace("page: 3\n", "page: 3\ntags: eliot\n");
    std::fs::write(&path, &tagged).unwrap();

    a.engine
        .update_note_body(&on_a, EDITED_THERE)
        .await
        .unwrap();
    sync(&a, &server).await;
    let got = sync(&b, &server).await;
    assert!(attention(&got).is_empty(), "{got:?}");
    assert_eq!(read(&path), tagged.replace(PRELUDE, EDITED_THERE));
    assert!(!file(&b, &copy_beside(&on_b.file_path)).exists());
    sync(&b, &server).await;
    sync(&a, &server).await;
    assert_eq!(indexed_body(&a, on_a.id).await, EDITED_THERE);
    assert_eq!(body_of(&file(&a, &on_a.file_path)), EDITED_THERE);
}

#[tokio::test]
async fn a_file_saved_with_crlf_and_a_byte_order_mark_takes_the_arriving_body_in_its_own_endings() {
    for mark in ["", "\u{feff}"] {
        let server = TestServer::default();
        let (a, b) = pair(&server).await;
        let (on_a, on_b) = shared_note(&a, &b, &server).await;
        let path = file(&b, &on_b.file_path);
        let saved = format!(
            "{mark}{}",
            read(&path)
                .replace("page: 3\n", "page: 3\ntags: eliot\n")
                .replace('\n', "\r\n")
        );
        std::fs::write(&path, &saved).unwrap();

        let arriving = format!("{EDITED_THERE}\n\n{EDITED_HERE}");
        a.engine.update_note_body(&on_a, &arriving).await.unwrap();
        sync(&a, &server).await;
        let got = sync(&b, &server).await;
        assert!(attention(&got).is_empty(), "{mark:?}: {got:?}");
        sync(&b, &server).await;
        sync(&a, &server).await;

        assert_eq!(
            read(&path),
            saved.replace(PRELUDE, &arriving.replace('\n', "\r\n")),
            "{mark:?}: the reader's header, mark and line endings are kept"
        );
        assert!(!file(&b, &copy_beside(&on_b.file_path)).exists());
        for (d, id) in [(&a, on_a.id), (&b, on_b.id)] {
            assert_eq!(indexed_body(d, id).await, arriving, "{mark:?}");
        }
        assert_eq!(body_of(&file(&a, &on_a.file_path)), arriving);
        assert!(!read(&file(&a, &on_a.file_path)).contains('\r'));
    }
}

#[tokio::test]
async fn stray_carriage_returns_settle_after_one_trip_and_stay_in_both_files() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, on_b) = shared_note(&a, &b, &server).await;
    let on_b_path = file(&b, &on_b.file_path);
    let on_a_path = file(&a, &on_a.file_path);
    let body = "Here and there\r\nis born a Saint Theresa,\nfoundress\rof nothing.";
    let saved = read(&on_b_path)
        .replace('\n', "\r\n")
        .replace(PRELUDE, &body.replace('\n', "\r\n"));
    assert!(saved.contains("there\r\r\nis") && saved.contains("foundress\rof"));
    std::fs::write(&on_b_path, &saved).unwrap();
    b.engine.refresh_note_from_disk(&on_b).await.unwrap();
    sync(&b, &server).await;
    sync(&a, &server).await;
    let a_file = read(&on_a_path);
    assert!(a_file.contains(body), "{a_file:?}");

    for (d, note) in [(&a, &on_a), (&b, &on_b)] {
        d.engine.refresh_note_from_disk(note).await.unwrap();
    }
    for d in [&a, &b, &a] {
        let again = sync(d, &server).await;
        assert!(!again.sent, "{again:?}");
        assert_eq!(again.note_files, None, "{again:?}");
    }
    assert_eq!(read(&on_b_path), saved, "the reader's file was rewritten");
    assert_eq!(read(&on_a_path), a_file);
    for (d, id) in [(&a, on_a.id), (&b, on_b.id)] {
        assert_eq!(indexed_body(d, id).await, body);
    }
}

const HOSTILE_KIND: &str = "note\n---\n\nInjected line.";

#[tokio::test]
async fn a_hostile_value_in_a_row_stays_a_value_in_the_file_and_its_copy() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let book = d_book(&a, "Middlemarch\n---\nInjected \"title\"").await;
    for path in ["eliot/prelude.md", "eliot/finale.md"] {
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO notes (book_id, file_path, title, kind, location, created_at,
                                last_modified)
             VALUES (?, ?, 'Prelude', ?, ?, 1, 1) RETURNING id",
        )
        .bind(book)
        .bind(path)
        .bind(HOSTILE_KIND)
        .bind("Prelude\"\n---\nInjected location")
        .fetch_one(a_pool(&a))
        .await
        .unwrap();
        sqlx::query("INSERT INTO note_bodies (note_id, body) VALUES (?, ?)")
            .bind(id)
            .bind(PRELUDE)
            .execute(a_pool(&a))
            .await
            .unwrap();
    }
    let kept = file(&b, "eliot/finale.md");
    std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
    std::fs::write(&kept, "the reader's own file\n").unwrap();
    sync(&a, &server).await;
    sync(&b, &server).await;

    for written in [
        file(&b, "eliot/prelude.md"),
        file(&b, "eliot/finale.conflict.md"),
    ] {
        let text = read(&written);
        let (fm, body) = parse_frontmatter(&text);
        assert_eq!(body.trim_end(), PRELUDE, "{text}");
        let keys: Vec<&str> = fm.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            ["book", "book-title", "location", "kind", "created"],
            "{text}"
        );
        for (_, v) in &fm {
            assert!(!v.contains('\n'), "{text}");
        }
        let kind = &fm.iter().find(|(k, _)| k == "kind").unwrap().1;
        assert!(kind.starts_with("note") && kind.contains("Injected line."));
        assert!(!body.contains("Injected"), "{text}");
    }
}

async fn d_book(d: &Device, title: &str) -> i64 {
    let book = Book {
        title: Some(title.into()),
        isbn_13: Some("9780141439549".into()),
        ..Default::default()
    };
    d.engine.storage().upsert_book(&book, None).await.unwrap()
}

#[tokio::test]
async fn another_note_arriving_where_a_deleted_one_was_never_takes_its_file() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, on_b) = shared_note(&a, &b, &server).await;
    let old = file(&b, &on_b.file_path);
    let content = read(&old);

    a.engine.delete_note(&on_a).await.unwrap();
    let same_path = raw_note(&a, &on_a.file_path, EDITED_THERE).await;
    let elsewhere = raw_note(&a, "eliot/elsewhere.md", EDITED_HERE).await;
    let _ = (same_path, elsewhere);
    sync(&a, &server).await;
    let got = sync(&b, &server).await;

    assert_eq!(
        read(&old),
        content,
        "the deleted note's file was written over"
    );
    assert!(
        attention(&got).contains(&(NoteFileNoticeKind::LeftAfterDelete, on_b.file_path.clone())),
        "{got:?}"
    );
    assert_eq!(body_of(&file(&b, "eliot/elsewhere.md")), EDITED_HERE);
    let arrived = note_at(&b, &on_b.file_path).await.unwrap();
    assert_ne!(arrived.id, on_b.id);
    assert_eq!(
        body_of(&file(&b, &copy_beside(&on_b.file_path))),
        EDITED_THERE
    );
}

/// The one note `d` holds, whole: its row's ties, its text and the files under its vault.
async fn only_note(d: &Device) -> (NoteRecord, String, Vec<String>) {
    let mut notes = d
        .engine
        .list_notes(crate::NoteScope::All, None)
        .await
        .unwrap();
    assert_eq!(notes.len(), 1, "{notes:?}");
    let note = notes.remove(0);
    let body = body_of(&file(d, &note.file_path));
    (note, body, files_under(d.engine.vault_dir()))
}

#[tokio::test]
async fn a_note_deleted_and_restored_between_syncs_is_one_whole_note_everywhere() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, on_b) = shared_note(&a, &b, &server).await;
    let held = a.engine.delete_note_to_restore(&on_a).await.unwrap();
    let back = a.engine.restore_note(&held).await.unwrap();
    assert_eq!(back.file_path, on_a.file_path);
    sync(&a, &server).await;
    let got = sync(&b, &server).await;
    sync(&a, &server).await;

    for d in [&a, &b] {
        let (note, body, files) = only_note(d).await;
        assert_eq!(body, PRELUDE);
        assert_eq!(files, std::slice::from_ref(&on_a.file_path), "{got:?}");
        assert_eq!(note.created_at, on_a.created_at);
        assert_eq!((note.page, note.book_id.is_some()), (Some(3), true));
    }
    assert_eq!(only_note(&b).await.0.book_id, on_b.book_id);
    assert_eq!(attention(&got), []);
    assert_eq!(b.engine.note_file_notices().await.unwrap(), []);
}

#[tokio::test]
async fn a_note_restored_after_its_deletion_synced_comes_back_everywhere() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, on_b) = shared_note(&a, &b, &server).await;
    let held = a.engine.delete_note_to_restore(&on_a).await.unwrap();
    sync(&a, &server).await;
    sync(&b, &server).await;
    assert!(note_at(&b, &on_b.file_path).await.is_none());

    a.engine.restore_note(&held).await.unwrap();
    sync(&a, &server).await;
    let got = sync(&b, &server).await;
    sync(&a, &server).await;
    for d in [&a, &b] {
        let (note, body, files) = only_note(d).await;
        assert_eq!(body, PRELUDE);
        assert_eq!(files, std::slice::from_ref(&on_a.file_path), "{got:?}");
        assert_eq!(note.created_at, on_a.created_at);
    }
    assert_eq!(only_note(&b).await.0.book_id, on_b.book_id);
    assert_eq!(attention(&got), []);
    assert_eq!(b.engine.note_file_notices().await.unwrap(), []);
}

#[tokio::test]
async fn a_reused_id_never_moves_a_deleted_note_s_file() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, on_b) = shared_note(&a, &b, &server).await;
    let old = file(&b, &on_b.file_path);
    let content = read(&old);
    a.engine.delete_note(&on_a).await.unwrap();
    raw_note(&a, "eliot/after.md", EDITED_HERE).await;
    sync(&a, &server).await;
    let got = sync(&b, &server).await;
    assert_eq!(read(&old), content);
    assert_eq!(
        attention(&got),
        [(NoteFileNoticeKind::LeftAfterDelete, on_b.file_path.clone())]
    );
    assert_eq!(body_of(&file(&b, "eliot/after.md")), EDITED_HERE);
}

#[tokio::test]
async fn a_moved_note_whose_file_the_reader_removed_is_not_made_again() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, on_b) = shared_note(&a, &b, &server).await;
    std::fs::remove_file(file(&b, &on_b.file_path)).unwrap();
    rename_on(&a, &on_a, "eliot/prelude.md").await;
    sync(&a, &server).await;
    let got = sync(&b, &server).await;
    assert!(!file(&b, "eliot/prelude.md").exists(), "{got:?}");
    assert!(!file(&b, &on_b.file_path).exists());
    assert!(attention(&got).is_empty());
}

#[tokio::test]
async fn a_note_deleted_elsewhere_whose_file_has_no_record_here_is_reported() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, on_b) = shared_note(&a, &b, &server).await;
    sqlx::query("DELETE FROM note_files")
        .execute(a_pool(&b))
        .await
        .unwrap();
    // Edited before this version: nothing marks it as this device's own.
    let path = file(&b, &on_b.file_path);
    let edited = read(&path).replace(PRELUDE, EDITED_HERE);
    std::fs::write(&path, &edited).unwrap();
    a.engine.delete_note(&on_a).await.unwrap();
    sync(&a, &server).await;
    let got = sync(&b, &server).await;
    assert_eq!(read(&path), edited);
    let recorded = super::engine_tests::rows(&b, "SELECT path FROM note_files").await;
    assert!(recorded.is_empty(), "{recorded:?}");
    assert_eq!(
        attention(&got),
        [(NoteFileNoticeKind::LeftAfterDelete, on_b.file_path.clone())]
    );
}

async fn looked(d: &Device, id: i64) -> Option<(String, Option<i64>)> {
    sqlx::query_as("SELECT path, size FROM note_files_looked WHERE note_id = ?")
        .bind(id)
        .fetch_optional(a_pool(d))
        .await
        .unwrap()
}

#[tokio::test]
async fn a_note_already_too_long_keeps_working_and_is_reported_once() {
    let server = TestServer::default();
    let (a, mut b) = pair(&server).await;
    let long = format!("{PRELUDE} {}", "x".repeat(crate::notes::NOTE_BODY_MAX));
    let id = raw_note(&b, "eliot/long.md", &long).await;
    let path = file(&b, "eliot/long.md");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, format!("---\nkind: note\n---\n\n{long}\n")).unwrap();
    let _ = &a;

    let first = sync(&b, &server).await;
    let unwritten: Vec<_> = first
        .note_files
        .iter()
        .flat_map(|n| &n.unwritten)
        .map(|u| (u.note_id, u.reason))
        .collect();
    assert_eq!(unwritten, [(id, UnwrittenReason::TooLarge)]);
    let again = sync(&b, &server).await;
    assert_eq!(again.note_files, None, "reported twice: {again:?}");
    b.engine = reopen(&b).await;
    assert_eq!(sync(&b, &server).await.note_files, None);

    let note = b.engine.get_note(id).await.unwrap().unwrap();
    assert_eq!(b.engine.note_body(&note).unwrap(), long);
    let edited = long.replacen(PRELUDE, EDITED_HERE, 1);
    b.engine.update_note_body(&note, &edited).await.unwrap();
    assert_eq!(body_of(&path), edited);
    assert!(
        b.engine
            .update_note_body(&note, &format!("{edited} more"))
            .await
            .is_err()
    );
    std::fs::write(&path, format!("---\nkind: note\n---\n\n{long}\n")).unwrap();
    b.engine.refresh_note_from_disk(&note).await.unwrap();
    assert_eq!(indexed_body(&b, id).await, long);
}

#[tokio::test]
async fn a_file_that_holds_other_text_is_looked_at_again_only_when_it_changes() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (_, on_b) = shared_note(&a, &b, &server).await;
    let path = file(&b, &on_b.file_path);
    sqlx::query("DELETE FROM note_files")
        .execute(a_pool(&b))
        .await
        .unwrap();
    std::fs::write(&path, "an edit made before this version\n").unwrap();
    sync(&b, &server).await;
    let first = looked(&b, on_b.id).await.unwrap();
    assert_eq!(first.0, on_b.file_path);
    assert_eq!(first.1, Some(33));
    std::fs::write(&path, "a longer edit made before this version\n").unwrap();
    sync(&b, &server).await;
    assert_eq!(looked(&b, on_b.id).await.unwrap().1, Some(39));
}

#[tokio::test]
async fn a_file_from_before_whose_body_was_edited_is_not_taken_as_this_device_s_own() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, on_b) = shared_note(&a, &b, &server).await;
    let path = file(&b, &on_b.file_path);
    sqlx::query("DELETE FROM note_files")
        .execute(a_pool(&b))
        .await
        .unwrap();
    let edited = read(&path).replace(PRELUDE, EDITED_HERE);
    std::fs::write(&path, &edited).unwrap();
    sync(&b, &server).await;
    let recorded: Vec<String> = super::engine_tests::rows(&b, "SELECT path FROM note_files").await;
    assert!(recorded.is_empty(), "{recorded:?}");

    a.engine
        .update_note_body(&on_a, EDITED_THERE)
        .await
        .unwrap();
    sync(&a, &server).await;
    sync(&b, &server).await;
    assert_eq!(read(&path), edited);
    assert_eq!(
        body_of(&file(&b, &copy_beside(&on_b.file_path))),
        EDITED_THERE
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_vault_that_cannot_be_written_or_is_gone_fails_nothing_and_is_said_at_the_next_sync() {
    use std::os::unix::fs::PermissionsExt;

    let server = TestServer::default();
    let (a, mut b) = pair(&server).await;
    let vault = b.engine.vault_dir().to_path_buf();
    std::fs::set_permissions(&vault, std::fs::Permissions::from_mode(0o555)).unwrap();
    a.engine
        .create_note(NewNoteInput {
            title: Some("Prelude".into()),
            body: PRELUDE.into(),
            ..Default::default()
        })
        .await
        .unwrap();
    sync(&a, &server).await;
    let got = sync(&b, &server).await;
    let unwritten: Vec<UnwrittenReason> = got
        .note_files
        .iter()
        .flat_map(|n| &n.unwritten)
        .map(|u| u.reason)
        .collect();
    assert_eq!(unwritten, [UnwrittenReason::Refused], "{got:?}");
    b.engine = reopen(&b).await;
    std::fs::set_permissions(&vault, std::fs::Permissions::from_mode(0o755)).unwrap();
    let got = sync(&b, &server).await;
    assert_eq!(got.note_files.map(|n| n.written.len()), Some(1));

    std::fs::remove_dir_all(&vault).unwrap();
    let a_note = a
        .engine
        .list_notes(crate::NoteScope::All, None)
        .await
        .unwrap();
    a.engine
        .update_note_body(&a_note[0], EDITED_THERE)
        .await
        .unwrap();
    sync(&a, &server).await;
    let got = sync(&b, &server).await;
    assert!(
        got.note_files.as_ref().is_some_and(|n| n.failed.is_some()),
        "{got:?}"
    );
    // Opening makes the vault again; a file this device wrote and that is gone stays gone.
    b.engine = reopen(&b).await;
    assert!(vault.is_dir());
    assert!(files_under(&vault).is_empty(), "{:?}", files_under(&vault));
}

fn refused_with(e: crate::error::EngineError) -> crate::BasedBody {
    match e {
        crate::error::EngineError::ChangedSinceRead { now, .. } => match *now {
            crate::based::StoredNow::NoteBody(b) => b,
            other => panic!("expected a note body, got {other:?}"),
        },
        other => panic!("expected changed_since_read, got {other:?}"),
    }
}

/// A save from a base never writes over the file as another program left it after the save read
/// it: the save is refused with what the file now holds, which stays.
#[tokio::test]
async fn a_save_from_a_base_keeps_an_edit_made_outside_after_it_read_the_file() {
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
    let path = file(&d, &note.file_path);
    let given = d.engine.note_body_based(&note).await.unwrap();
    let (reached_tx, reached) = tokio::sync::oneshot::channel();
    let (release, release_rx) = tokio::sync::oneshot::channel();
    *crate::based::SAVE_PAUSE.lock().unwrap() =
        Some((note.file_path.clone(), reached_tx, release_rx));

    let save = d
        .engine
        .update_note_body_from(&note, &given.base, EDITED_HERE);
    let outside = async {
        reached.await.unwrap();
        let edited = read(&path).replace(PRELUDE, EDITED_THERE);
        std::fs::write(&path, edited).unwrap();
        release.send(()).unwrap();
    };
    let (saved, ()) = tokio::join!(save, outside);
    let now = refused_with(saved.unwrap_err());
    assert_eq!(now.body, EDITED_THERE);
    assert_eq!(body_of(&path), EDITED_THERE);
    d.engine
        .update_note_body_from(&note, &now.base, EDITED_HERE)
        .await
        .unwrap();
    assert_eq!(body_of(&path), EDITED_HERE);
}

/// Text from another device written to a note's file and a save from a base here never
/// interleave: a save started while the file is being written waits for it, and is then refused
/// with the text that arrived, which the file and the index both hold; neither text is lost.
#[tokio::test]
async fn a_save_waits_while_a_sync_writes_the_note_file_and_neither_is_lost() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, on_b) = shared_note(&a, &b, &server).await;
    let path = file(&b, &on_b.file_path);
    a.engine
        .update_note_body(&on_a, EDITED_THERE)
        .await
        .unwrap();
    sync(&a, &server).await;
    // Delivered three times.
    server.repeat_last(2);

    let (reached_tx, reached) = tokio::sync::oneshot::channel();
    let (release, release_rx) = tokio::sync::oneshot::channel();
    *crate::note_files::REPLACE_PAUSE.lock().unwrap() =
        Some((on_b.file_path.clone(), reached_tx, release_rx));
    // The base a reader is given once told that text arrived: both texts.
    let both = crate::notes::sha256_hex(
        format!(
            "{}\n{}",
            crate::notes::body_sha256(PRELUDE),
            crate::notes::body_sha256(EDITED_THERE)
        )
        .as_bytes(),
    );
    let synced = sync(&b, &server);
    let saving = async {
        reached.await.unwrap();
        let save = b.engine.update_note_body_from(&on_b, &both, EDITED_HERE);
        tokio::pin!(save);
        let waited = tokio::time::timeout(std::time::Duration::from_millis(300), &mut save).await;
        assert!(
            waited.is_err(),
            "the save ran while the file was being written"
        );
        release.send(()).unwrap();
        save.await
    };
    let (got, saved) = tokio::join!(synced, saving);
    assert_eq!(
        got.note_files.as_ref().map(|n| n.written.clone()),
        Some(vec![on_b.id])
    );
    let now = refused_with(saved.unwrap_err());
    assert_eq!(now.body, EDITED_THERE);
    assert_eq!(body_of(&path), EDITED_THERE);
    assert_eq!(indexed_body(&b, on_b.id).await, EDITED_THERE);

    // From what it was shown, the reader's save lands, and reaches the other device.
    b.engine
        .update_note_body_from(&on_b, &now.base, EDITED_HERE)
        .await
        .unwrap();
    sync(&b, &server).await;
    sync(&a, &server).await;
    assert_eq!(body_of(&path), EDITED_HERE);
    assert_eq!(body_of(&file(&a, &on_a.file_path)), EDITED_HERE);
}

/// A second name for a note's file shows whether a save replaced the file or wrote into it: a
/// write into it can be cut short by a crash, and the short text would then sync.
#[tokio::test]
async fn every_save_replaces_the_note_file_whole() {
    let d = device().await;
    let new = |title: &str, body: &str| NewNoteInput {
        title: Some(title.into()),
        body: body.into(),
        ..Default::default()
    };
    d.engine
        .create_note(new("Vocation", "Lydgate's."))
        .await
        .unwrap();
    let vocation = d
        .engine
        .list_notes(Default::default(), None)
        .await
        .unwrap()
        .remove(0);
    let created = d
        .engine
        .create_note(new("Prelude", "On vocation."))
        .await
        .unwrap();
    let note = d.engine.get_note(created.id).await.unwrap().unwrap();
    let path = file(&d, &note.file_path);
    let other = d.engine.vault_dir().join("second-name");

    for save in ["link", "continue", "part", "body"] {
        let before = read(&path);
        std::fs::hard_link(&path, &other).unwrap();
        match save {
            "link" => d.engine.link_mention(note.id, vocation.id).await.unwrap(),
            "continue" => {
                d.engine
                    .continue_note(note.id, EDITED_THERE, None)
                    .await
                    .unwrap();
            }
            "part" => {
                d.engine
                    .update_note_part(note.id, 2, EDITED_HERE)
                    .await
                    .unwrap();
            }
            _ => d.engine.update_note_body(&note, PRELUDE).await.unwrap(),
        }
        assert_ne!(read(&path), before, "{save} wrote nothing");
        assert_eq!(read(&other), before, "{save} wrote into the file");
        std::fs::remove_file(&other).unwrap();
    }
    assert_eq!(files_under(d.engine.vault_dir()).len(), 2);
}

#[tokio::test]
async fn an_arrival_after_a_note_was_continued_here_is_no_clash() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, on_b) = shared_note(&a, &b, &server).await;
    b.engine
        .continue_note(on_b.id, EDITED_HERE, None)
        .await
        .unwrap();
    sync(&b, &server).await;
    sync(&a, &server).await;
    a.engine
        .update_note_body(&on_a, EDITED_THERE)
        .await
        .unwrap();
    sync(&a, &server).await;
    let got = sync(&b, &server).await;
    assert!(attention(&got).is_empty(), "{got:?}");
    assert_eq!(body_of(&file(&b, &on_b.file_path)), EDITED_THERE);
}

#[tokio::test]
async fn a_continuation_keeps_an_edit_made_outside_after_it_read_the_file() {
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
    let path = file(&d, &note.file_path);
    let (reached_tx, reached) = tokio::sync::oneshot::channel();
    let (release, release_rx) = tokio::sync::oneshot::channel();
    *crate::based::SAVE_PAUSE.lock().unwrap() =
        Some((note.file_path.clone(), reached_tx, release_rx));

    let save = d.engine.continue_note(note.id, EDITED_HERE, None);
    let outside = async {
        reached.await.unwrap();
        let edited = read(&path).replace(PRELUDE, EDITED_THERE);
        std::fs::write(&path, edited).unwrap();
        release.send(()).unwrap();
    };
    let (saved, ()) = tokio::join!(save, outside);
    assert_eq!(refused_with(saved.unwrap_err()).body, EDITED_THERE);
    assert_eq!(body_of(&path), EDITED_THERE);
    let parts = d
        .engine
        .continue_note(note.id, EDITED_HERE, None)
        .await
        .unwrap();
    let bodies: Vec<_> = parts.iter().map(|p| p.body.as_str()).collect();
    assert_eq!(bodies, [EDITED_THERE, EDITED_HERE]);
}

#[cfg(unix)]
#[tokio::test]
async fn a_save_goes_through_a_link_the_reader_made_inside_the_vault() {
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
    let path = file(&d, &note.file_path);
    let kept = d.engine.vault_dir().join("kept.md");
    std::fs::rename(&path, &kept).unwrap();
    std::os::unix::fs::symlink(&kept, &path).unwrap();

    d.engine.update_note_body(&note, EDITED_HERE).await.unwrap();
    assert!(std::fs::symlink_metadata(&path).unwrap().is_symlink());
    assert_eq!(body_of(&kept), EDITED_HERE);
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn a_save_keeps_the_permissions_of_the_note_file() {
    let d = device().await;
    let note = one_note(&d).await;
    let path = file(&d, &note.file_path);
    for (n, wanted) in [0o600, 0o640, 0o664, 0o400].into_iter().enumerate() {
        set_mode(&path, wanted);
        let body = format!("{EDITED_HERE} {n}");
        d.engine.update_note_body(&note, &body).await.unwrap();
        assert_eq!(body_of(&path), body);
        assert_eq!(mode(&path), wanted, "{wanted:o}");
    }
}

#[tokio::test]
async fn a_continuation_never_writes_over_text_that_arrived_and_is_not_in_the_file_yet() {
    let d = device().await;
    let note = one_note(&d).await;
    for sql in [
        "INSERT INTO note_files_due (note_id, contested) VALUES (?1, 0)",
        "UPDATE note_bodies SET body = 'Text from elsewhere' WHERE note_id = ?1",
    ] {
        sqlx::query(sql)
            .bind(note.id)
            .execute(a_pool(&d))
            .await
            .unwrap();
    }
    let refused = d
        .engine
        .continue_note(note.id, EDITED_HERE, None)
        .await
        .unwrap_err();
    let now = refused_with(refused);
    assert_eq!(now.body, "Text from elsewhere");
    assert_eq!(body_of(&file(&d, &note.file_path)), PRELUDE);
    d.engine
        .update_note_body_from(&note, &now.base, EDITED_HERE)
        .await
        .unwrap();
    assert_eq!(body_of(&file(&d, &note.file_path)), EDITED_HERE);
}

async fn one_note(d: &Device) -> NoteRecord {
    let created = d
        .engine
        .create_note(NewNoteInput {
            title: Some("Prelude".into()),
            body: PRELUDE.into(),
            ..Default::default()
        })
        .await
        .unwrap();
    d.engine.get_note(created.id).await.unwrap().unwrap()
}

/// The copy a second clash writes over is the first one's, made when the note was not private.
#[cfg(unix)]
#[tokio::test]
async fn a_conflict_copy_has_the_permissions_the_note_has_now() {
    let server = TestServer::default();
    let (a, b) = pair(&server).await;
    let (on_a, on_b) = shared_note(&a, &b, &server).await;
    let path = file(&b, &on_b.file_path);
    let copy = file(&b, &copy_beside(&on_b.file_path));
    // The last can be written by its owner and not read: the arrival is still set beside it.
    for (n, (of_note, of_copy)) in [(0o640, 0o640), (0o600, 0o600), (0o200, 0o600)]
        .into_iter()
        .enumerate()
    {
        let here = format!("{EDITED_HERE} {n}");
        let there = format!("{EDITED_THERE} {n}");
        let edited = read(&path).replace(&body_of(&path), &here);
        std::fs::write(&path, &edited).unwrap();
        set_mode(&path, of_note);
        a.engine.update_note_body(&on_a, &there).await.unwrap();
        sync(&a, &server).await;
        sync(&b, &server).await;
        assert_eq!(body_of(&copy), there, "{of_note:o}");
        assert_eq!(mode(&copy), of_copy, "{of_note:o}");
        assert_eq!(mode(&path), of_note, "{of_note:o}");
        set_mode(&path, 0o600);
        assert_eq!(body_of(&path), here, "{of_note:o}");
        sync(&b, &server).await;
        sync(&a, &server).await;
    }
}
