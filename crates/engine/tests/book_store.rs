//! The book store: Bookmole holding a library's files in readable folders, on one device.

use std::path::{Path, PathBuf};

use bookmole::book_store::MARKER;
use bookmole::{
    AddOutcome, AdoptRefusal, Adoption, Book, CalibreCopyOutcome, CopyForm, Engine, EngineConfig,
    EngineError, FileHome, LearnedFrom, MoveOutcome, NewCopy, NewPlace, PlaceFile, PlaceKind,
    Presence, Source, StoreState, Tenure,
};

mod common;
use common::write_isbnless_epub_by;

/// Data under `data/`, so the temp folder's other children are outside the library.
async fn engine() -> (tempfile::TempDir, Engine) {
    let tmp = tempfile::tempdir().unwrap();
    let engine = Engine::open(EngineConfig::in_memory(tmp.path().join("data")))
        .await
        .unwrap();
    (tmp, engine)
}

async fn book(engine: &Engine, title: &str, author: &str) -> i64 {
    engine
        .save_book(&Book {
            title: Some(title.into()),
            authors: vec![author.into()],
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap()
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

fn files_under(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(root, &p, out);
            } else if p.file_name().is_some_and(|n| n != MARKER) {
                out.push(
                    p.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    walk(root, root, &mut out);
    out.sort();
    out
}

async fn store_root(engine: &Engine, tmp: &Path) -> PathBuf {
    let root = tmp.join("chosen books");
    std::fs::create_dir_all(&root).unwrap();
    engine.set_store_location(Some(&root), false).await.unwrap();
    root
}

#[tokio::test]
async fn a_new_library_keeps_calibre_as_home_and_a_default_folder_beside_the_vault() {
    let (tmp, engine) = engine().await;
    let home = engine.file_home().await.unwrap();
    assert_eq!(home.home, FileHome::Calibre);
    let location = engine.store_location().await.unwrap();
    assert!(location.is_default);
    assert_eq!(location.root, tmp.path().join("data/books"));
    assert_eq!(
        location.root.parent(),
        engine.vault_dir().parent(),
        "beside the vault"
    );
    assert_eq!(location.state, StoreState::NotCreated);
    assert!(!location.root.exists(), "opening makes no folder");
}

#[tokio::test]
async fn an_added_file_sits_in_a_readable_folder_with_its_hash_and_size() {
    let (tmp, engine) = engine().await;
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    let src = write(
        &tmp.path().join("in"),
        "download (3).epub",
        b"middlemarch bytes",
    );

    let added = engine.add_stored_file(id, &src).await.unwrap();
    assert_eq!(added.outcome, AddOutcome::Added);
    let file = added.file;
    assert_eq!(
        file.rel_path.as_deref(),
        Some("George Eliot/Middlemarch/Middlemarch.epub")
    );
    assert_eq!(file.size, 17);
    assert_eq!(file.sha256, bookmole::files::sha256_of(&src).unwrap());
    assert_eq!(file.format, "epub");
    assert_eq!(file.original_name.as_deref(), Some("download (3).epub"));
    assert_eq!(file.presence, Presence::Present);
    assert_eq!(file.planned_path, None);

    let root = tmp.path().join("data/books");
    assert_eq!(
        files_under(&root),
        ["George Eliot/Middlemarch/Middlemarch.epub"],
        "the default folder was made, and nothing is left in .incoming"
    );
    assert_eq!(
        std::fs::read(&src).unwrap(),
        b"middlemarch bytes",
        "the source is left"
    );
}

#[tokio::test]
async fn adding_the_same_bytes_to_the_same_book_again_writes_nothing() {
    let (tmp, engine) = engine().await;
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    let src = write(&tmp.path().join("in"), "a.epub", b"same");
    let first = engine.add_stored_file(id, &src).await.unwrap();
    let second = engine.add_stored_file(id, &src).await.unwrap();
    assert_eq!(second.outcome, AddOutcome::AlreadyHeld);
    assert_eq!(second.file.id, first.file.id);
    assert_eq!(engine.stored_files(id).await.unwrap().len(), 1);
    assert_eq!(files_under(&tmp.path().join("data/books")).len(), 1);
}

#[tokio::test]
async fn a_lost_file_is_put_back_by_adding_it_again() {
    let (tmp, engine) = engine().await;
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    let src = write(&tmp.path().join("in"), "a.epub", b"same");
    let first = engine.add_stored_file(id, &src).await.unwrap();
    std::fs::remove_file(first.file.path.as_ref().unwrap()).unwrap();
    assert_eq!(
        engine.stored_files(id).await.unwrap()[0].presence,
        Presence::Missing
    );
    let again = engine.add_stored_file(id, &src).await.unwrap();
    assert_eq!(again.outcome, AddOutcome::Restored);
    assert_eq!(again.file.id, first.file.id);
    assert_eq!(again.file.rel_path, first.file.rel_path);
    assert_eq!(again.file.presence, Presence::Present);
}

#[tokio::test]
async fn the_same_bytes_under_two_books_are_two_files() {
    let (tmp, engine) = engine().await;
    let a = book(&engine, "Middlemarch", "George Eliot").await;
    let b = book(&engine, "Romola", "George Eliot").await;
    let src = write(&tmp.path().join("in"), "a.epub", b"one set of bytes");
    let fa = engine.add_stored_file(a, &src).await.unwrap().file;
    let fb = engine.add_stored_file(b, &src).await.unwrap().file;
    assert_ne!(fa.id, fb.id);
    assert_eq!(fa.sha256, fb.sha256);
    assert_eq!(
        files_under(&tmp.path().join("data/books")),
        [
            "George Eliot/Middlemarch/Middlemarch.epub",
            "George Eliot/Romola/Romola.epub"
        ]
    );
}

#[tokio::test]
async fn two_books_whose_folders_differ_only_by_case_never_share_one() {
    let (tmp, engine) = engine().await;
    let a = book(&engine, "Middlemarch", "George Eliot").await;
    let b = book(&engine, "MIDDLEMARCH", "george eliot").await;
    let fa = engine
        .add_stored_file(a, &write(&tmp.path().join("in"), "a.epub", b"first"))
        .await
        .unwrap()
        .file;
    let fb = engine
        .add_stored_file(b, &write(&tmp.path().join("in"), "b.epub", b"second"))
        .await
        .unwrap()
        .file;
    assert_eq!(
        fa.rel_path.as_deref(),
        Some("George Eliot/Middlemarch/Middlemarch.epub")
    );
    assert_eq!(
        fb.rel_path,
        Some(format!("george eliot/MIDDLEMARCH ({b})/MIDDLEMARCH.epub")),
        "the later book's folder takes its id"
    );
    assert_eq!(std::fs::read(fa.path.unwrap()).unwrap(), b"first");
    assert_eq!(std::fs::read(fb.path.unwrap()).unwrap(), b"second");
}

#[tokio::test]
async fn two_formats_share_the_book_folder_and_two_editions_take_their_hash() {
    let (tmp, engine) = engine().await;
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    let dir = tmp.path().join("in");
    engine
        .add_stored_file(id, &write(&dir, "m.epub", b"epub one"))
        .await
        .unwrap();
    engine
        .add_stored_file(id, &write(&dir, "m.pdf", b"pdf"))
        .await
        .unwrap();
    let second = engine
        .add_stored_file(id, &write(&dir, "m2.epub", b"epub two"))
        .await
        .unwrap()
        .file;
    let short = &second.sha256[..8];
    assert_eq!(
        second.rel_path,
        Some(format!(
            "George Eliot/Middlemarch/Middlemarch ({short}).epub"
        ))
    );
    assert_eq!(files_under(&tmp.path().join("data/books")).len(), 3);
}

#[tokio::test]
async fn a_reader_renaming_a_book_moves_its_folder() {
    let (tmp, engine) = engine().await;
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    let dir = tmp.path().join("in");
    engine
        .add_stored_file(id, &write(&dir, "m.epub", b"epub"))
        .await
        .unwrap();
    engine
        .add_stored_file(id, &write(&dir, "m.pdf", b"pdf"))
        .await
        .unwrap();

    engine
        .set_book_fields(
            id,
            &Book {
                title: Some("Middlemarch: A Study of Provincial Life".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let root = tmp.path().join("data/books");
    assert_eq!(
        files_under(&root),
        [
            "George Eliot/Middlemarch_ A Study of Provincial Life/Middlemarch_ A Study of Provincial Life.epub",
            "George Eliot/Middlemarch_ A Study of Provincial Life/Middlemarch_ A Study of Provincial Life.pdf",
        ]
    );
    assert!(
        !root.join("George Eliot/Middlemarch").exists(),
        "the emptied folder is gone"
    );
    for f in engine.stored_files(id).await.unwrap() {
        assert_eq!(f.presence, Presence::Present);
        assert_eq!(f.planned_path, None);
    }
}

#[tokio::test]
async fn a_change_the_reader_did_not_make_moves_nothing_until_they_tidy() {
    let (tmp, engine) = engine().await;
    let id = engine
        .save_book(&Book {
            title: Some("Middlemarch".into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap();
    engine
        .add_stored_file(id, &write(&tmp.path().join("in"), "m.epub", b"epub"))
        .await
        .unwrap();
    engine
        .storage()
        .enrich_book(
            id,
            &Book {
                authors: vec!["George Eliot".into()],
                ..Default::default()
            },
            Some(Source::OpenLibrary),
        )
        .await
        .unwrap();
    let file = engine.stored_files(id).await.unwrap().remove(0);
    assert_eq!(
        file.rel_path.as_deref(),
        Some("Unknown Author/Middlemarch/Middlemarch.epub"),
        "a provider's change leaves the folder"
    );
    assert_eq!(
        file.planned_path.as_deref(),
        Some("George Eliot/Middlemarch/Middlemarch.epub")
    );

    let preview = engine.tidy_stored_files(true).await.unwrap();
    assert_eq!(preview.len(), 1);
    assert_eq!(preview[0].outcome, MoveOutcome::WouldMove);
    assert!(
        tmp.path()
            .join("data/books/Unknown Author/Middlemarch/Middlemarch.epub")
            .is_file()
    );

    let moved = engine.tidy_stored_files(false).await.unwrap();
    assert_eq!(moved[0].outcome, MoveOutcome::Moved);
    assert_eq!(
        files_under(&tmp.path().join("data/books")),
        ["George Eliot/Middlemarch/Middlemarch.epub"]
    );
    assert!(!tmp.path().join("data/books/Unknown Author").exists());
    assert!(engine.tidy_stored_files(false).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_chosen_folder_that_is_missing_is_reported_never_created_and_never_taken_for_deletion() {
    let (tmp, engine) = engine().await;
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    let root = store_root(&engine, tmp.path()).await;
    engine
        .add_stored_file(id, &write(&tmp.path().join("in"), "m.epub", b"epub"))
        .await
        .unwrap();

    let unplugged = tmp.path().join("unplugged");
    std::fs::rename(&root, &unplugged).unwrap();
    let location = engine.store_location().await.unwrap();
    assert_eq!(location.state, StoreState::Missing);
    assert!(!location.is_default);
    let listed = engine.stored_files(id).await.unwrap();
    assert_eq!(listed[0].presence, Presence::Unavailable);
    assert_eq!(
        engine.verify_stored_files(None).await.unwrap()[0].presence,
        Presence::Unavailable
    );
    let err = engine
        .add_stored_file(id, &write(&tmp.path().join("in"), "n.pdf", b"pdf"))
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            EngineError::StoreUnavailable {
                state: StoreState::Missing,
                ..
            }
        ),
        "{err:?}"
    );
    assert!(!root.exists(), "a missing chosen folder is never made");

    std::fs::rename(&unplugged, &root).unwrap();
    assert_eq!(
        engine.stored_files(id).await.unwrap()[0].presence,
        Presence::Present,
        "back when the drive is"
    );
}

#[tokio::test]
async fn a_moved_folder_is_found_again_when_the_reader_points_at_it() {
    let (tmp, engine) = engine().await;
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    let root = store_root(&engine, tmp.path()).await;
    engine
        .add_stored_file(id, &write(&tmp.path().join("in"), "m.epub", b"epub"))
        .await
        .unwrap();
    let moved = tmp.path().join("elsewhere");
    std::fs::rename(&root, &moved).unwrap();
    let location = engine
        .set_store_location(Some(&moved), false)
        .await
        .unwrap();
    assert_eq!(location.state, StoreState::Ready);
    let f = &engine.stored_files(id).await.unwrap()[0];
    assert_eq!(f.presence, Presence::Present);
    assert_eq!(
        f.path.as_deref(),
        Some(
            moved
                .join("George Eliot/Middlemarch/Middlemarch.epub")
                .as_path()
        )
    );
}

#[tokio::test]
async fn a_location_must_be_absolute_and_apart_from_the_vault() {
    let (_tmp, engine) = engine().await;
    assert!(matches!(
        engine
            .set_store_location(Some(Path::new("books")), false)
            .await,
        Err(EngineError::InvalidInput(_))
    ));
    let inside = engine.vault_dir().join("books");
    assert!(matches!(
        engine.set_store_location(Some(&inside), false).await,
        Err(EngineError::InvalidInput(_))
    ));
    let location = engine.set_store_location(None, false).await.unwrap();
    assert!(location.is_default);
}

#[cfg(unix)]
#[tokio::test]
async fn a_read_only_folder_takes_no_file() {
    use std::os::unix::fs::PermissionsExt;
    let (tmp, engine) = engine().await;
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    let root = store_root(&engine, tmp.path()).await;
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555)).unwrap();
    let err = engine
        .add_stored_file(id, &write(&tmp.path().join("in"), "m.epub", b"epub"))
        .await;
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        matches!(
            err,
            Err(EngineError::StoreUnavailable {
                state: StoreState::ReadOnly,
                ..
            })
        ),
        "{err:?}"
    );
    assert!(engine.stored_files(id).await.unwrap().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_inside_the_store_is_never_followed_out_of_it() {
    let (tmp, engine) = engine().await;
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    let root = store_root(&engine, tmp.path()).await;
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("George Eliot")).unwrap();

    let err = engine
        .add_stored_file(id, &write(&tmp.path().join("in"), "m.epub", b"epub"))
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::InvalidInput(_)), "{err:?}");
    assert!(
        std::fs::read_dir(&outside).unwrap().next().is_none(),
        "nothing was written through the link"
    );
    assert!(engine.stored_files(id).await.unwrap().is_empty());
    assert!(
        files_under(&root.join(".incoming")).is_empty(),
        "the copy was not left behind"
    );
}

#[tokio::test]
async fn removing_a_book_leaves_its_file_and_lists_it_as_unreferenced() {
    let (tmp, engine) = engine().await;
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    let file = engine
        .add_stored_file(id, &write(&tmp.path().join("in"), "m.epub", b"epub"))
        .await
        .unwrap()
        .file;
    engine.delete_book(id).await.unwrap();
    assert!(file.path.as_ref().unwrap().is_file(), "nothing is deleted");
    let orphans = engine.unreferenced_stored_files().await.unwrap();
    assert_eq!(orphans.len(), 1);
    assert_eq!(orphans[0].id, file.id);
    assert_eq!(orphans[0].book_id, None);
    assert!(orphans[0].unreferenced_since.is_some());
    assert_eq!(orphans[0].presence, Presence::Present);
}

#[tokio::test]
async fn verify_finds_changed_bytes_and_clears_once_they_match_again() {
    let (tmp, engine) = engine().await;
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    let file = engine
        .add_stored_file(id, &write(&tmp.path().join("in"), "m.epub", b"good"))
        .await
        .unwrap()
        .file;
    let path = file.path.unwrap();
    assert_eq!(file.verified_at, None, "adding does not count as verifying");

    std::fs::write(&path, b"evil").unwrap();
    assert_eq!(
        engine.stored_files(id).await.unwrap()[0].presence,
        Presence::Present,
        "listing does not hash"
    );
    let checked = engine.verify_stored_files(Some(id)).await.unwrap();
    assert_eq!(checked[0].presence, Presence::Damaged);
    assert!(checked[0].verified_at.is_some());
    assert!(checked[0].damaged_at.is_some());

    std::fs::write(&path, b"good").unwrap();
    let checked = engine.verify_stored_files(None).await.unwrap();
    assert_eq!(checked[0].presence, Presence::Present);
    assert_eq!(checked[0].damaged_at, None);
}

#[tokio::test]
async fn a_book_is_read_from_the_store_when_bookmole_is_the_home_and_still_when_calibre_is() {
    let (tmp, engine) = engine().await;
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    let src = tmp.path().join("in/m.epub");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    write_isbnless_epub_by(&src, "Middlemarch", "George Eliot");
    let file = engine.add_stored_file(id, &src).await.unwrap().file;
    std::fs::remove_file(&src).unwrap();

    engine.set_file_home(FileHome::Bookmole).await.unwrap();
    let toc = engine
        .table_of_contents(id)
        .await
        .unwrap()
        .expect("read from the store");
    assert_eq!(toc.sha256, file.sha256);

    engine.set_file_home(FileHome::Calibre).await.unwrap();
    let toc = engine
        .table_of_contents(id)
        .await
        .unwrap()
        .expect("still found");
    assert_eq!(toc.sha256, file.sha256);

    std::fs::remove_file(file.path.unwrap()).unwrap();
    assert!(engine.table_of_contents(id).await.unwrap().is_none());
}

#[tokio::test]
async fn folding_two_books_keeps_both_files_under_the_book_that_remains() {
    let (tmp, engine) = engine().await;
    let a = book(&engine, "Middlemarch", "George Eliot").await;
    let b = book(&engine, "Middlemarch (Penguin)", "George Eliot").await;
    let dir = tmp.path().join("in");
    engine
        .add_stored_file(a, &write(&dir, "a.epub", b"one"))
        .await
        .unwrap();
    engine
        .add_stored_file(b, &write(&dir, "b.pdf", b"two"))
        .await
        .unwrap();
    let report = engine.merge_books(b, a).await.unwrap();
    let files = engine.stored_files(report.remains).await.unwrap();
    assert_eq!(files.len(), 2);
    assert!(files.iter().all(|f| f.presence == Presence::Present));
    let folders: std::collections::BTreeSet<_> = files
        .iter()
        .map(|f| {
            f.rel_path
                .clone()
                .unwrap()
                .rsplit_once('/')
                .unwrap()
                .0
                .to_string()
        })
        .collect();
    assert_eq!(folders.len(), 1, "one book, one folder: {folders:?}");
    assert!(engine.unreferenced_stored_files().await.unwrap().is_empty());
}

async fn calibre_book(engine: &Engine, title: &str, uuid: &str, files: &[(&str, PathBuf)]) -> i64 {
    let id = book(engine, title, "George Eliot").await;
    let s = engine.storage();
    let copy = s
        .create_copy(&NewCopy::new(
            id,
            Some(CopyForm::File),
            Tenure::Own,
            LearnedFrom::Calibre,
        ))
        .await
        .unwrap();
    s.attach_place(copy.id, &NewPlace::new(PlaceKind::Calibre, uuid))
        .await
        .unwrap();
    let recorded: Vec<PlaceFile> = files
        .iter()
        .map(|(format, path)| PlaceFile {
            format: (*format).into(),
            path: path.clone(),
        })
        .collect();
    if !recorded.is_empty() {
        s.set_place_files(PlaceKind::Calibre, uuid, &recorded)
            .await
            .unwrap();
    }
    id
}

#[expect(clippy::too_many_lines)]
#[tokio::test]
async fn the_copy_from_calibre_happens_once_leaves_calibre_untouched_and_resumes() {
    let (tmp, engine) = engine().await;
    let cal = tmp.path().join("Calibre Library");
    let m = write(
        &cal.join("George Eliot/Middlemarch (1)"),
        "Middlemarch - George Eliot.epub",
        b"m",
    );
    let r = write(
        &cal.join("George Eliot/Romola (2)"),
        "Romola - George Eliot.epub",
        b"r",
    );
    let gone = cal.join("George Eliot/Adam Bede (3)/Adam Bede - George Eliot.epub");
    let mid = calibre_book(&engine, "Middlemarch", "uuid-m", &[("epub", m.clone())]).await;
    let rom = calibre_book(&engine, "Romola", "uuid-r", &[("epub", r.clone())]).await;
    let adam = calibre_book(&engine, "Adam Bede", "uuid-a", &[("epub", gone.clone())]).await;
    let silas = calibre_book(&engine, "Silas Marner", "uuid-s", &[]).await;

    assert!(matches!(
        engine.copy_from_calibre(false).await,
        Err(EngineError::InvalidInput(_))
    ));

    let home = engine.set_file_home(FileHome::Bookmole).await.unwrap();
    assert!(home.calibre_copy_owed_since.is_some());

    let preview = engine.copy_from_calibre(true).await.unwrap();
    assert!(preview.dry_run && preview.done_at.is_none());
    let outcome = |book: i64, r: &bookmole::CalibreCopyReport| {
        r.entries
            .iter()
            .find(|e| e.book_id == book)
            .map(|e| e.outcome.clone())
            .unwrap()
    };
    assert_eq!(outcome(mid, &preview), CalibreCopyOutcome::WouldCopy);
    assert_eq!(outcome(silas, &preview), CalibreCopyOutcome::NotRecorded);
    assert_eq!(
        (preview.total_files, preview.total_bytes),
        (2, Some(2)),
        "Middlemarch and Romola would be copied; Adam Bede is not on disk"
    );
    assert!(
        !tmp.path().join("data/books").exists(),
        "a preview writes nothing"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&r, std::fs::Permissions::from_mode(0o000)).unwrap();
        let stopped = engine.copy_from_calibre(false).await.unwrap();
        std::fs::set_permissions(&r, std::fs::Permissions::from_mode(0o644)).unwrap();
        if std::fs::File::open(&r).is_ok()
            && matches!(outcome(rom, &stopped), CalibreCopyOutcome::Failed(_))
        {
            assert_eq!(stopped.done_at, None, "a failed file keeps the copy owed");
            assert_eq!(outcome(mid, &stopped), CalibreCopyOutcome::Copied);
            assert!(
                files_under(&tmp.path().join("data/books/.incoming")).is_empty(),
                "no half-written file is left"
            );
        }
    }

    let owed = engine.copy_from_calibre(false).await.unwrap();
    assert_eq!(
        owed.done_at, None,
        "a file calibre does not have now, or never recorded, keeps the copy owed"
    );
    assert!(matches!(
        outcome(mid, &owed),
        CalibreCopyOutcome::Copied | CalibreCopyOutcome::AlreadyHeld
    ));
    assert_eq!(outcome(rom, &owed), CalibreCopyOutcome::Copied);
    assert_eq!(outcome(adam, &owed), CalibreCopyOutcome::SourceMissing);
    assert_eq!(outcome(silas, &owed), CalibreCopyOutcome::NotRecorded);
    assert_eq!(engine.file_home().await.unwrap().calibre_copy_done_at, None);

    write(
        gone.parent().unwrap(),
        "Adam Bede - George Eliot.epub",
        b"a",
    );
    let s = write(
        &cal.join("George Eliot/Silas Marner (4)"),
        "Silas Marner - George Eliot.epub",
        b"s",
    );
    engine
        .storage()
        .set_place_files(
            PlaceKind::Calibre,
            "uuid-s",
            &[PlaceFile {
                format: "epub".into(),
                path: s,
            }],
        )
        .await
        .unwrap();
    let done = engine.copy_from_calibre(false).await.unwrap();
    assert!(done.done_at.is_some(), "{:?}", done.entries);
    assert_eq!(outcome(adam, &done), CalibreCopyOutcome::Copied);
    assert_eq!(outcome(silas, &done), CalibreCopyOutcome::Copied);
    assert_eq!(outcome(rom, &done), CalibreCopyOutcome::AlreadyHeld);
    assert_eq!(
        (done.total_files, done.total_bytes),
        (2, Some(2)),
        "what this run copied, not what earlier runs did"
    );
    assert_eq!(
        files_under(&tmp.path().join("data/books")),
        [
            "George Eliot/Adam Bede/Adam Bede.epub",
            "George Eliot/Middlemarch/Middlemarch.epub",
            "George Eliot/Romola/Romola.epub",
            "George Eliot/Silas Marner/Silas Marner.epub",
        ]
    );
    assert_eq!(std::fs::read(&m).unwrap(), b"m", "calibre's files stay");
    assert_eq!(std::fs::read(&r).unwrap(), b"r");

    std::fs::write(&m, b"changed in calibre").unwrap();
    let after = engine.copy_from_calibre(false).await.unwrap();
    assert!(
        after.entries.is_empty(),
        "calibre is not followed once the copy is done"
    );
    assert_eq!(after.done_at, done.done_at);
    assert_eq!((after.total_files, after.total_bytes), (0, Some(0)));
    let held = &engine.stored_files(mid).await.unwrap()[0];
    assert_eq!(std::fs::read(held.path.as_ref().unwrap()).unwrap(), b"m");

    let back = engine.set_file_home(FileHome::Calibre).await.unwrap();
    assert_eq!(back.home, FileHome::Calibre);
    assert_eq!(
        engine.stored_files(mid).await.unwrap()[0].presence,
        Presence::Present,
        "the store's copies stay and are listed"
    );
}

#[tokio::test]
async fn an_interrupted_move_is_finished_when_the_library_opens_again() {
    let tmp = tempfile::tempdir().unwrap();
    let config = || {
        let mut c = EngineConfig::rooted_at(tmp.path());
        c.google_api_key = None;
        c
    };
    let engine = Engine::open(config()).await.unwrap();
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    let file = engine
        .add_stored_file(id, &write(&tmp.path().join("in"), "m.epub", b"epub"))
        .await
        .unwrap()
        .file;
    let old = file.path.clone().unwrap();
    let new_rel = "George Eliot/Middlemarch Renamed/Middlemarch Renamed.epub";
    engine
        .storage()
        .enrich_book(
            id,
            &Book {
                title: Some("Middlemarch Renamed".into()),
                ..Default::default()
            },
            Some(Source::User),
        )
        .await
        .unwrap();
    // As if the process stopped after recording the move and before renaming.
    engine
        .storage()
        .set_store_pending(file.id, Some(new_rel))
        .await
        .unwrap();
    drop(engine);

    let engine = Engine::open(config()).await.unwrap();
    let f = &engine.stored_files(id).await.unwrap()[0];
    assert_eq!(f.rel_path.as_deref(), Some(new_rel));
    assert_eq!(f.presence, Presence::Present);
    assert!(!old.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_planted_at_the_incoming_folder_or_the_final_name_is_never_written_through() {
    let (tmp, engine) = engine().await;
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    let root = store_root(&engine, tmp.path()).await;
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let theirs = write(&outside, "theirs.epub", b"theirs");

    std::os::unix::fs::symlink(&outside, root.join(".incoming")).unwrap();
    let err = engine
        .add_stored_file(id, &write(&tmp.path().join("in"), "m.epub", b"ours"))
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::InvalidInput(_)), "{err:?}");
    std::fs::remove_file(root.join(".incoming")).unwrap();

    let folder = root.join("George Eliot/Middlemarch");
    std::fs::create_dir_all(&folder).unwrap();
    std::os::unix::fs::symlink(&theirs, folder.join("Middlemarch.epub")).unwrap();
    let added = engine
        .add_stored_file(id, &write(&tmp.path().join("in"), "m.epub", b"ours"))
        .await
        .unwrap()
        .file;
    assert_ne!(
        added.rel_path.as_deref(),
        Some("George Eliot/Middlemarch/Middlemarch.epub"),
        "the planted name is passed over"
    );
    assert_eq!(std::fs::read(added.path.unwrap()).unwrap(), b"ours");

    assert_eq!(std::fs::read(&theirs).unwrap(), b"theirs");
    let mut there: Vec<_> = std::fs::read_dir(&outside)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    there.sort();
    assert_eq!(
        there,
        ["theirs.epub"],
        "nothing was written outside the store"
    );
}

fn rooted(dir: &Path) -> EngineConfig {
    let mut c = EngineConfig::rooted_at(dir);
    c.google_api_key = None;
    c
}

#[cfg(unix)]
fn folder_state(dir: &Path) -> (i128, Vec<String>) {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(dir).unwrap();
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    (
        m.mtime() as i128 * 1_000_000_000 + m.mtime_nsec() as i128,
        names,
    )
}

#[cfg(unix)]
#[tokio::test]
async fn opening_listing_and_status_write_nothing_into_the_store() {
    let tmp = tempfile::tempdir().unwrap();
    let engine = Engine::open(rooted(&tmp.path().join("data")))
        .await
        .unwrap();
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    engine
        .add_stored_file(id, &write(&tmp.path().join("in"), "m.epub", b"epub"))
        .await
        .unwrap();
    drop(engine);
    let root = tmp.path().join("data/books");
    assert!(
        !root.join(".incoming").exists(),
        "an empty .incoming is removed"
    );
    let before = folder_state(&root);
    std::thread::sleep(std::time::Duration::from_millis(20));

    let engine = Engine::open(rooted(&tmp.path().join("data")))
        .await
        .unwrap();
    engine.stored_files(id).await.unwrap();
    engine.unreferenced_stored_files().await.unwrap();
    assert_eq!(
        engine.store_location().await.unwrap().state,
        StoreState::Ready
    );
    engine.file_home().await.unwrap();
    engine.copy_from_calibre(true).await.unwrap();
    engine.tidy_stored_files(true).await.unwrap();
    engine.table_of_contents(id).await.ok();
    assert_eq!(
        folder_state(&root),
        before,
        "the store's folder was written to"
    );
}

#[tokio::test]
async fn a_folder_left_empty_where_the_store_was_is_never_written_to() {
    let (tmp, engine) = engine().await;
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    let root = store_root(&engine, tmp.path()).await;
    engine
        .add_stored_file(id, &write(&tmp.path().join("in"), "m.epub", b"epub"))
        .await
        .unwrap();
    std::fs::rename(&root, tmp.path().join("on the drive")).unwrap();
    std::fs::create_dir(&root).unwrap();

    assert_eq!(
        engine.store_location().await.unwrap().state,
        StoreState::NotThisStore
    );
    assert_eq!(
        engine.stored_files(id).await.unwrap()[0].presence,
        Presence::Unavailable,
        "an empty mount point is not files gone"
    );
    let err = engine
        .add_stored_file(id, &write(&tmp.path().join("in"), "n.pdf", b"pdf"))
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            EngineError::StoreUnavailable {
                state: StoreState::NotThisStore,
                ..
            }
        ),
        "{err:?}"
    );
    assert!(engine.tidy_stored_files(false).await.unwrap().is_empty());
    assert_eq!(
        std::fs::read_dir(&root).unwrap().count(),
        0,
        "nothing was written"
    );
}

fn needs_adopting(r: bookmole::Result<bookmole::StoreLocation>) -> AdoptRefusal {
    match r {
        Err(EngineError::StoreNeedsAdopting { reason, .. }) => reason,
        other => panic!("expected a refusal that needs adopting, got {other:?}"),
    }
}

#[tokio::test]
async fn only_an_empty_folder_or_this_librarys_store_can_be_chosen_without_adopting() {
    let (tmp, engine) = engine().await;
    let busy = tmp.path().join("Documents");
    write(&busy, "letter.txt", b"dear reader");
    assert_eq!(
        needs_adopting(engine.set_store_location(Some(&busy), false).await),
        AdoptRefusal::OtherFiles
    );
    assert!(!busy.join(MARKER).exists());

    let theirs = tmp.path().join("Another Library");
    write(&theirs, MARKER, b"fedcba9876543210fedcba9876543210");
    assert_eq!(
        needs_adopting(engine.set_store_location(Some(&theirs), false).await),
        AdoptRefusal::RecordsRestored
    );
    assert_eq!(
        engine.file_home().await.unwrap().store_id,
        None,
        "a refused call wrote nothing to the database"
    );

    assert!(matches!(
        engine
            .set_store_location(Some(&tmp.path().join("not yet")), false)
            .await,
        Err(EngineError::InvalidInput(_))
    ));
    assert!(
        !tmp.path().join("not yet").exists(),
        "a chosen folder is never made"
    );

    let empty = tmp.path().join("Books");
    for system in [
        ".DS_Store",
        "desktop.ini",
        "Thumbs.db",
        "Icon\r",
        ".localized",
    ] {
        write(&empty, system, b"");
    }
    let location = engine
        .set_store_location(Some(&empty), false)
        .await
        .unwrap();
    assert_eq!(
        location.state,
        StoreState::Ready,
        "system files do not count"
    );
    assert!(location.adoption.is_none());
    assert!(
        empty.join(MARKER).is_file(),
        "choosing writes the marker, and only that"
    );
    assert_eq!(std::fs::read_dir(&empty).unwrap().count(), 6);
    assert_eq!(
        needs_adopting(engine.set_store_location(Some(&theirs), false).await),
        AdoptRefusal::OtherLibrary
    );
}

#[tokio::test]
async fn a_lost_marker_is_taken_back_only_on_the_readers_word_and_says_what_it_found() {
    let (tmp, engine) = engine().await;
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    let root = store_root(&engine, tmp.path()).await;
    engine
        .add_stored_file(id, &write(&tmp.path().join("in"), "m.epub", b"epub"))
        .await
        .unwrap();
    let store_id = engine.file_home().await.unwrap().store_id;
    std::fs::rename(
        root.join(MARKER),
        root.join(".bookmole-store (conflicted copy)"),
    )
    .unwrap();
    assert_eq!(
        engine.store_location().await.unwrap().state,
        StoreState::NotThisStore
    );

    assert_eq!(
        needs_adopting(engine.set_store_location(Some(&root), false).await),
        AdoptRefusal::MarkerMissing
    );
    assert!(!root.join(MARKER).exists(), "a refusal writes nothing");
    assert_eq!(engine.file_home().await.unwrap().store_id, store_id);

    let location = engine.set_store_location(Some(&root), true).await.unwrap();
    assert_eq!(location.state, StoreState::Ready);
    assert_eq!(
        location.adoption,
        Some(Adoption {
            present: 1,
            missing: 0,
            unknown: 1,
            other_library: false,
        }),
        "the conflicted copy of the marker is a file the records do not know"
    );
    assert_eq!(engine.file_home().await.unwrap().store_id, store_id);
    assert_eq!(
        engine.stored_files(id).await.unwrap()[0].presence,
        Presence::Present
    );
}

#[tokio::test]
async fn the_default_folder_is_taken_back_the_same_way() {
    let (tmp, engine) = engine().await;
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    engine
        .add_stored_file(id, &write(&tmp.path().join("in"), "m.epub", b"epub"))
        .await
        .unwrap();
    let root = tmp.path().join("data/books");
    std::fs::remove_file(root.join(MARKER)).unwrap();
    assert_eq!(
        engine.store_location().await.unwrap().state,
        StoreState::NotThisStore
    );
    let location = engine.set_store_location(None, true).await.unwrap();
    assert_eq!(location.state, StoreState::Ready);
    assert_eq!(location.adoption.map(|a| a.present), Some(1));
}

/// Once the library has a store, its default folder gone is away, as a chosen one is: nothing makes
/// it anew, so files are not put into an empty folder in its place, until the reader takes the
/// default folder back, which makes it again with the same marker. Records restored on a computer
/// that never had the folder come back the same way.
#[tokio::test]
async fn a_default_folder_made_and_then_lost_is_away_until_it_is_taken_back() {
    let (tmp, engine) = engine().await;
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    engine
        .add_stored_file(id, &write(&tmp.path().join("in"), "m.epub", b"epub"))
        .await
        .unwrap();
    let store_id = engine.file_home().await.unwrap().store_id;
    assert!(store_id.is_some());
    let root = tmp.path().join("data/books");
    std::fs::remove_dir_all(&root).unwrap();

    assert_eq!(
        engine.store_location().await.unwrap().state,
        StoreState::Missing
    );
    let romola = book(&engine, "Romola", "George Eliot").await;
    let added = engine
        .add_stored_file(romola, &write(&tmp.path().join("in"), "r.epub", b"romola"))
        .await;
    assert!(
        matches!(
            added,
            Err(EngineError::StoreUnavailable {
                state: StoreState::Missing,
                ..
            })
        ),
        "{added:?}"
    );
    engine.check_store_location(None).await.unwrap();
    engine.set_store_location(None, false).await.unwrap();
    assert!(!root.exists(), "nothing makes the folder anew unasked");

    let location = engine.set_store_location(None, true).await.unwrap();
    assert_eq!(location.state, StoreState::Ready);
    assert_eq!(engine.file_home().await.unwrap().store_id, store_id);
    assert_eq!(
        std::fs::read_to_string(root.join(MARKER)).ok(),
        store_id,
        "the folder gets the library's own marker again"
    );
    assert_ne!(
        engine.stored_files(id).await.unwrap()[0].presence,
        Presence::Present
    );
    engine
        .add_stored_file(romola, &write(&tmp.path().join("in"), "r.epub", b"romola"))
        .await
        .unwrap();
}

#[tokio::test]
async fn records_restored_without_the_store_adopt_it_and_see_what_they_do_not_know() {
    let (tmp, first) = engine().await;
    let id = book(&first, "Middlemarch", "George Eliot").await;
    let root = store_root(&first, tmp.path()).await;
    first
        .add_stored_file(id, &write(&tmp.path().join("in"), "m.epub", b"epub"))
        .await
        .unwrap();
    let marker = std::fs::read_to_string(root.join(MARKER)).unwrap();

    let restored_dir = tempfile::tempdir().unwrap();
    let restored = Engine::open(EngineConfig::in_memory(restored_dir.path()))
        .await
        .unwrap();
    assert_eq!(
        needs_adopting(restored.set_store_location(Some(&root), false).await),
        AdoptRefusal::RecordsRestored
    );
    assert_eq!(restored.file_home().await.unwrap().store_id, None);

    let location = restored
        .set_store_location(Some(&root), true)
        .await
        .unwrap();
    assert_eq!(location.state, StoreState::Ready);
    assert_eq!(
        location.adoption,
        Some(Adoption {
            present: 0,
            missing: 0,
            unknown: 1,
            other_library: false,
        })
    );
    assert_eq!(
        restored.file_home().await.unwrap().store_id.as_deref(),
        Some(marker.as_str()),
        "the folder keeps its marker"
    );

    let other_dir = tempfile::tempdir().unwrap();
    let other = Engine::open(EngineConfig::in_memory(other_dir.path()))
        .await
        .unwrap();
    let own = tmp.path().join("Other Books");
    std::fs::create_dir(&own).unwrap();
    other.set_store_location(Some(&own), false).await.unwrap();
    assert_eq!(
        needs_adopting(other.set_store_location(Some(&root), false).await),
        AdoptRefusal::OtherLibrary
    );
    assert_eq!(std::fs::read_to_string(root.join(MARKER)).unwrap(), marker);
    other.set_store_location(Some(&root), true).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join(MARKER)).unwrap(),
        other.file_home().await.unwrap().store_id.unwrap(),
        "adopting marks the folder as this library's"
    );
}

#[tokio::test]
async fn a_location_inside_the_librarys_own_folders_is_refused_however_it_is_spelled() {
    let tmp = tempfile::tempdir().unwrap();
    let engine = Engine::open(rooted(&tmp.path().join("data")))
        .await
        .unwrap();
    for dir in ["database/books", "logs", "vault/books", "x"] {
        std::fs::create_dir_all(tmp.path().join("data").join(dir)).unwrap();
    }
    for p in [
        tmp.path().join("data/x/../vault/books"),
        tmp.path().join("data/database/books"),
        tmp.path().join("data/database"),
        tmp.path().join("data/logs"),
        tmp.path().join("data/vault/books"),
        tmp.path().join("data/x"),
        tmp.path().join("data"),
        tmp.path().to_path_buf(),
    ] {
        assert!(
            matches!(
                engine.set_store_location(Some(&p), false).await,
                Err(EngineError::InvalidInput(_))
            ),
            "{} was accepted",
            p.display()
        );
    }
    std::fs::create_dir_all(tmp.path().join("data/books")).unwrap();
    let location = engine
        .set_store_location(Some(&tmp.path().join("data/books")), false)
        .await
        .unwrap();
    assert_eq!(location.state, StoreState::Ready);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drive_ejected_during_an_add_is_never_recreated() {
    let tmp = tempfile::tempdir().unwrap();
    let engine = Engine::open(rooted(&tmp.path().join("data")))
        .await
        .unwrap();
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    let drive = tmp.path().join("Volumes/Books");
    std::fs::create_dir_all(&drive).unwrap();
    engine
        .set_store_location(Some(&drive), false)
        .await
        .unwrap();
    let src = tmp.path().join("big.epub");
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&src).unwrap();
        let chunk = vec![7u8; 1 << 20];
        for _ in 0..64 {
            f.write_all(&chunk).unwrap();
        }
    }
    let (watched, ejected) = (drive.clone(), tmp.path().join("ejected"));
    let eject = std::thread::spawn(move || {
        let start = std::time::Instant::now();
        while !std::fs::read_dir(watched.join(".incoming")).is_ok_and(|mut r| r.next().is_some()) {
            if start.elapsed().as_secs() > 30 {
                return;
            }
        }
        std::fs::rename(&watched, &ejected).unwrap();
    });
    let added = engine.add_stored_file(id, &src).await;
    eject.join().unwrap();

    assert!(
        !drive.exists(),
        "the chosen folder was made again on the local disk"
    );
    let files = engine.stored_files(id).await.unwrap();
    for f in &files {
        assert!(
            !f.rel_path.as_deref().unwrap_or("").starts_with(".incoming"),
            "a record was left at a temp path: {f:?}"
        );
    }
    if added.is_err() {
        assert!(files.is_empty(), "an abandoned add leaves no record");
    }
    let again = engine.add_stored_file(id, &src).await;
    assert!(
        matches!(again, Err(EngineError::StoreUnavailable { .. })),
        "{again:?}"
    );
    assert!(!drive.exists());
}

#[tokio::test]
async fn re_adding_over_a_folder_where_the_file_was_leaves_it_and_keeps_the_record_until_placed() {
    let (tmp, engine) = engine().await;
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    let src = write(&tmp.path().join("in"), "m.epub", b"epub");
    let first = engine.add_stored_file(id, &src).await.unwrap().file;
    let at = first.path.clone().unwrap();
    std::fs::remove_file(&at).unwrap();
    std::fs::create_dir(&at).unwrap();
    let beside = at.with_file_name(format!("Middlemarch ({}).epub", &first.sha256[..8]));
    std::fs::create_dir(&beside).unwrap();
    assert!(engine.add_stored_file(id, &src).await.is_err());
    let now = &engine.stored_files(id).await.unwrap()[0];
    assert_eq!(now.rel_path, first.rel_path, "the old place is kept");
    assert!(!tmp.path().join("data/books/.incoming").exists());

    std::fs::remove_dir(&beside).unwrap();
    let again = engine.add_stored_file(id, &src).await.unwrap().file;
    assert!(at.is_dir(), "what sits at the old path is left as it is");
    assert_eq!(again.path.as_deref(), Some(beside.as_path()));
    assert_eq!(again.presence, Presence::Present);
}

#[tokio::test]
async fn a_file_imported_while_bookmole_is_the_home_is_copied_into_the_store() {
    let (tmp, engine) = engine().await;
    engine.set_file_home(FileHome::Bookmole).await.unwrap();
    let src = tmp.path().join("in/Middlemarch.epub");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    write_isbnless_epub_by(&src, "Middlemarch", "George Eliot");
    let report = engine
        .import_file(&src, bookmole::FileImportOptions { new: true })
        .await
        .unwrap();
    let stored = report.store_file.expect("copied into the store");
    assert_eq!(stored.presence, Presence::Present);
    assert!(stored.rel_path.unwrap().ends_with("/Middlemarch.epub"));
    assert!(src.is_file(), "the original stays where it was");

    let id = report.book_id.unwrap();
    let pdf = write(&tmp.path().join("in"), "m.pdf", b"%PDF-1.4 not much");
    let attached = engine.add_file_to_book(id, &pdf).await.unwrap();
    assert!(attached.store_file.is_some() || attached.store_error.is_some());
    assert_eq!(engine.stored_files(id).await.unwrap().len(), 2);
}

#[tokio::test]
async fn keeping_a_copy_while_bookmole_is_the_home_uses_the_store() {
    let (tmp, engine) = engine().await;
    let src = tmp.path().join("in/Middlemarch.epub");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    write_isbnless_epub_by(&src, "Middlemarch", "George Eliot");
    let report = engine
        .import_file(&src, bookmole::FileImportOptions { new: true })
        .await
        .unwrap();
    assert!(
        report.store_file.is_none(),
        "calibre is the home: nothing copied"
    );
    let id = report.book_id.unwrap();
    engine.set_file_home(FileHome::Bookmole).await.unwrap();
    let at = std::path::absolute(&src).unwrap().display().to_string();
    let copy = engine
        .copy_for_place(PlaceKind::Path, &at)
        .await
        .unwrap()
        .unwrap();
    let kept = engine.keep_copy_here(copy.id).await.unwrap();
    assert_eq!(kept.attached, None);
    assert!(kept.stored_path.starts_with(tmp.path().join("data/books")));
    assert_eq!(engine.stored_files(id).await.unwrap().len(), 1);
    assert!(
        engine.book_files(id).await.unwrap().is_empty(),
        "not the older store"
    );
    let copy = engine.get_copy(copy.id).await.unwrap().unwrap();
    assert!(!engine.copy_facts(&copy).await.unwrap().can_keep_here);
}

#[tokio::test]
async fn a_store_inside_a_synced_folder_is_allowed() {
    let (tmp, engine) = engine().await;
    let icloud = tmp
        .path()
        .join("Library/Mobile Documents/com~apple~CloudDocs/Books");
    std::fs::create_dir_all(&icloud).unwrap();
    let location = engine
        .set_store_location(Some(&icloud), false)
        .await
        .unwrap();
    assert_eq!(location.state, StoreState::Ready, "allowed, with a warning");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_folder_left_in_its_old_case_is_found_and_tidied_on_a_disk_that_heeds_case() {
    let (tmp, engine) = engine().await;
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    let file = engine
        .add_stored_file(id, &write(&tmp.path().join("in"), "m.epub", b"epub"))
        .await
        .unwrap()
        .file;
    let root = tmp.path().join("data/books");
    std::fs::rename(root.join("George Eliot"), root.join("george eliot")).unwrap();
    assert_eq!(
        engine.stored_files(id).await.unwrap()[0].presence,
        Presence::Missing
    );
    let moves = engine.tidy_stored_files(false).await.unwrap();
    assert_eq!(moves.len(), 1, "{moves:?}");
    assert_eq!(moves[0].outcome, MoveOutcome::Moved);
    let now = &engine.stored_files(id).await.unwrap()[0];
    assert_eq!(now.rel_path, file.rel_path);
    assert_eq!(now.presence, Presence::Present);
}

#[tokio::test]
async fn adopting_a_folder_another_library_still_uses_never_overwrites_its_files() {
    let a_dir = tempfile::tempdir().unwrap();
    let a = Engine::open(EngineConfig::in_memory(a_dir.path().join("data")))
        .await
        .unwrap();
    let a_book = book(&a, "Middlemarch", "George Eliot").await;
    let shared = a_dir.path().join("Shared Books");
    std::fs::create_dir(&shared).unwrap();
    a.set_store_location(Some(&shared), false).await.unwrap();
    let a_file = a
        .add_stored_file(
            a_book,
            &write(&a_dir.path().join("in"), "a.epub", b"A's longer bytes"),
        )
        .await
        .unwrap()
        .file;

    let b_dir = tempfile::tempdir().unwrap();
    let b = Engine::open(EngineConfig::in_memory(b_dir.path().join("data")))
        .await
        .unwrap();
    let b_book = book(&b, "Middlemarch", "George Eliot").await;
    let b_src = write(&b_dir.path().join("in"), "b.epub", b"B's");
    let b_own = b_dir.path().join("B Books");
    std::fs::create_dir(&b_own).unwrap();
    b.set_store_location(Some(&b_own), false).await.unwrap();
    b.add_stored_file(b_book, &b_src).await.unwrap();

    assert_eq!(
        needs_adopting(b.set_store_location(Some(&shared), false).await),
        AdoptRefusal::OtherLibrary
    );
    let taken = b.set_store_location(Some(&shared), true).await.unwrap();
    assert!(
        taken.adoption.unwrap().other_library,
        "the report says whose it was"
    );

    let listed = &b.stored_files(b_book).await.unwrap()[0];
    assert_eq!(listed.rel_path, a_file.rel_path);
    assert_eq!(
        listed.presence,
        Presence::Differs,
        "a size alone is not damage"
    );
    assert_eq!(
        b.verify_stored_files(Some(b_book)).await.unwrap()[0].presence,
        Presence::Damaged,
        "B's own verify finds A's bytes where its record points"
    );

    let again = b.add_stored_file(b_book, &b_src).await.unwrap();
    assert_eq!(again.outcome, AddOutcome::Restored);
    let a_path = a_file.path.clone().unwrap();
    assert_eq!(
        std::fs::read(&a_path).unwrap(),
        b"A's longer bytes",
        "A's file is untouched"
    );
    let b_at = again.file.path.unwrap();
    assert_ne!(b_at, a_path);
    assert_eq!(std::fs::read(&b_at).unwrap(), b"B's");
    assert!(
        again
            .file
            .rel_path
            .unwrap()
            .contains(&again.file.sha256[..8])
    );

    assert_eq!(
        needs_adopting(a.set_store_location(Some(&shared), false).await),
        AdoptRefusal::OtherLibrary
    );
    a.set_store_location(Some(&shared), true).await.unwrap();
    assert_eq!(
        a.stored_files(a_book).await.unwrap()[0].presence,
        Presence::Present
    );
}

#[tokio::test]
async fn a_damaged_file_is_never_replaced_and_a_good_copy_goes_beside_it() {
    let (tmp, engine) = engine().await;
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    let src = write(&tmp.path().join("in"), "m.epub", b"good");
    let file = engine.add_stored_file(id, &src).await.unwrap().file;
    let at = file.path.unwrap();
    std::fs::write(&at, b"evil").unwrap();
    assert_eq!(
        engine.verify_stored_files(Some(id)).await.unwrap()[0].presence,
        Presence::Damaged
    );
    let again = engine.add_stored_file(id, &src).await.unwrap();
    assert_eq!(again.outcome, AddOutcome::Restored);
    assert_ne!(again.file.rel_path, file.rel_path, "stored beside");
    assert_eq!(again.file.presence, Presence::Present);
    assert_eq!(std::fs::read(again.file.path.unwrap()).unwrap(), b"good");
    assert_eq!(
        std::fs::read(&at).unwrap(),
        b"evil",
        "the damaged file is left"
    );

    let left = engine.unreferenced_stored_files().await.unwrap();
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0].rel_path, file.rel_path);
    assert_eq!(left[0].book_id, None);
    assert_eq!(left[0].size, 4);

    let unchanged = engine.add_stored_file(id, &src).await.unwrap();
    assert_eq!(
        unchanged.outcome,
        AddOutcome::AlreadyHeld,
        "the good bytes are already there"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_folder_that_cannot_take_the_marker_leaves_the_database_as_it_was() {
    use std::os::unix::fs::PermissionsExt;
    let (tmp, engine) = engine().await;
    let ro = tmp.path().join("Read Only");
    std::fs::create_dir(&ro).unwrap();
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
    let chosen = engine.set_store_location(Some(&ro), false).await;
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(chosen.is_err(), "{chosen:?}");
    let home = engine.file_home().await.unwrap();
    assert_eq!(
        home.store_id, None,
        "no id was saved for a marker never written"
    );
    assert_eq!(home.root, None);
    assert_eq!(std::fs::read_dir(&ro).unwrap().count(), 0);
}

#[tokio::test]
async fn a_folder_in_the_data_folder_is_refused_unless_the_disk_makes_it_the_default_one() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let engine = Engine::open(rooted(&data)).await.unwrap();
    let other_case = data.join("Books");
    std::fs::create_dir_all(&other_case).unwrap();
    let same_folder = data.join("books").is_dir();
    let chosen = engine.set_store_location(Some(&other_case), false).await;
    if same_folder {
        assert_eq!(
            chosen.unwrap().state,
            StoreState::Ready,
            "on a disk that ignores case this is the default `books` folder"
        );
    } else {
        assert!(
            matches!(chosen, Err(EngineError::InvalidInput(_))),
            "on a disk that heeds case this is another folder inside the data folder: {chosen:?}"
        );
    }
    let link = tmp.path().join("link to data");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&data, &link).unwrap();
        std::fs::create_dir_all(data.join("Store")).unwrap();
        assert!(
            matches!(
                engine
                    .set_store_location(Some(&link.join("Store")), false)
                    .await,
                Err(EngineError::InvalidInput(_))
            ),
            "a link into the data folder is seen through"
        );
        assert!(
            matches!(
                engine
                    .set_store_location(Some(&link.join("not made yet")), false)
                    .await,
                Err(EngineError::InvalidInput(_))
            ),
            "and so is a folder below it that does not exist yet"
        );
    }
}

#[tokio::test]
async fn every_listing_puts_missing_then_damaged_then_differing_files_first() {
    let (tmp, engine) = engine().await;
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    let mut added = Vec::new();
    for name in ["a", "b", "c", "d", "e"] {
        let src = write(
            &tmp.path().join("in"),
            &format!("{name}.epub"),
            name.repeat(4).as_bytes(),
        );
        added.push(engine.add_stored_file(id, &src).await.unwrap().file);
    }
    let [a, b, c, d, e] = &added[..] else {
        unreachable!()
    };
    std::fs::write(d.path.as_ref().unwrap(), b"DDDD").unwrap();
    engine.verify_stored_files(Some(id)).await.unwrap();
    std::fs::remove_file(b.path.as_ref().unwrap()).unwrap();
    std::fs::write(c.path.as_ref().unwrap(), b"longer than it was").unwrap();

    let ids = |files: &[bookmole::StoredFile]| files.iter().map(|f| f.id).collect::<Vec<_>>();
    let expected = vec![b.id, d.id, c.id, a.id, e.id];
    let listed = engine.stored_files(id).await.unwrap();
    assert_eq!(ids(&listed), expected);
    assert_eq!(
        listed.iter().map(|f| f.presence).collect::<Vec<_>>(),
        [
            Presence::Missing,
            Presence::Damaged,
            Presence::Differs,
            Presence::Present,
            Presence::Present
        ]
    );
    let synced = engine.stored_file_sync(None).await.unwrap().files;
    assert_eq!(
        synced.iter().map(|f| f.file.id).collect::<Vec<_>>(),
        expected
    );

    let verified = engine.verify_stored_files(None).await.unwrap();
    assert_eq!(
        ids(&verified),
        [b.id, c.id, d.id, a.id, e.id],
        "a verify finds the differing file damaged, and damaged files keep their order"
    );

    engine.delete_book(id).await.unwrap();
    assert_eq!(
        ids(&engine.unreferenced_stored_files().await.unwrap()),
        [b.id, c.id, d.id, a.id, e.id]
    );
}

#[tokio::test]
async fn the_whole_store_is_listed_problems_first_by_sizes_alone_with_each_books_title() {
    let (tmp, engine) = engine().await;
    let mid = book(&engine, "Middlemarch", "George Eliot").await;
    let rom = book(&engine, "Romola", "George Eliot").await;
    let gone = book(&engine, "Adam Bede", "George Eliot").await;
    let into = tmp.path().join("in");
    let add = |book: i64, name: &'static str, bytes: &'static [u8]| {
        let src = write(&into, name, bytes);
        let engine = &engine;
        async move { engine.add_stored_file(book, &src).await.unwrap().file }
    };
    let m = add(mid, "m.epub", b"mmmm").await;
    let r = add(rom, "r.epub", b"rrrr").await;
    let r2 = add(rom, "r.pdf", b"%PDF").await;
    let a = add(gone, "a.epub", b"aaaa").await;
    engine.delete_book(gone).await.unwrap();

    std::fs::write(m.path.as_ref().unwrap(), b"MMMM").unwrap();
    std::fs::remove_file(r.path.as_ref().unwrap()).unwrap();
    std::fs::write(r2.path.as_ref().unwrap(), b"%PDF-1.7").unwrap();

    let all = engine.all_stored_files(-1, 0).await.unwrap();
    let rows: Vec<(i64, Option<i64>, Option<&str>, Presence)> = all
        .iter()
        .map(|f| (f.id, f.book_id, f.book_title.as_deref(), f.presence))
        .collect();
    assert_eq!(
        rows,
        [
            (r.id, Some(rom), Some("Romola"), Presence::Missing),
            (r2.id, Some(rom), Some("Romola"), Presence::Differs),
            (m.id, Some(mid), Some("Middlemarch"), Presence::Present,),
            (a.id, None, None, Presence::Present),
        ],
        "bytes of the same size are not read, so not found changed"
    );
    let page = |limit, offset| {
        let engine = &engine;
        async move {
            let page = engine
                .stored_files_problems_first(limit, offset)
                .await
                .unwrap();
            page.iter().map(|f| f.id).collect::<Vec<_>>()
        }
    };
    assert_eq!(
        engine
            .all_stored_files(2, 0)
            .await
            .unwrap()
            .iter()
            .map(|f| f.id)
            .collect::<Vec<_>>(),
        [r.id, m.id],
        "a page by record holds only its own records' problems"
    );
    assert_eq!(
        page(2, 0).await,
        [r.id, r2.id],
        "both problems are on the first page, though one is the third record"
    );
    assert_eq!(page(2, 2).await, [m.id, a.id]);
    assert_eq!(page(3, 1).await, [r2.id, m.id, a.id]);
    assert!(page(2, 4).await.is_empty());

    engine.verify_stored_files(Some(mid)).await.unwrap();
    let all = engine.all_stored_files(-1, 0).await.unwrap();
    assert_eq!(
        all.iter().map(|f| (f.id, f.presence)).collect::<Vec<_>>(),
        [
            (r.id, Presence::Missing),
            (m.id, Presence::Damaged),
            (r2.id, Presence::Differs),
            (a.id, Presence::Present),
        ],
        "a file a verify found damaged is listed so"
    );
    let ids = |page: Vec<bookmole::StoredFile>| page.iter().map(|f| f.id).collect::<Vec<_>>();
    assert_eq!(
        ids(engine.all_stored_files(2, 0).await.unwrap()),
        [r.id, m.id],
        "a page is the next records, problems first within it"
    );
    assert_eq!(
        ids(engine.all_stored_files(2, 2).await.unwrap()),
        [r2.id, a.id]
    );
    assert!(engine.all_stored_files(2, 4).await.unwrap().is_empty());
    let rest = engine.stored_files_problems_first(2, 2).await.unwrap();
    assert_eq!(
        rest.iter()
            .map(|f| (f.id, f.presence, f.book_title.as_deref()))
            .collect::<Vec<_>>(),
        [
            (r2.id, Presence::Differs, Some("Romola")),
            (a.id, Presence::Present, None)
        ],
        "a page's files are described as any listing describes them"
    );
    assert_eq!(
        engine.stored_files_problems_first(-1, 0).await.unwrap(),
        engine.all_stored_files(-1, 0).await.unwrap()
    );
    assert_eq!(
        engine.stored_files(mid).await.unwrap()[0]
            .book_title
            .as_deref(),
        Some("Middlemarch"),
        "every listing names the book"
    );
}

/// Every entry under `dir` with its bytes (a folder as a name ending in `/`): what a dry run must
/// leave as it was.
fn everything_in(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(at) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&at) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            let rel = p.strip_prefix(dir).unwrap().to_string_lossy().into_owned();
            if p.is_dir() {
                out.push((format!("{rel}/"), Vec::new()));
                stack.push(p);
            } else {
                out.push((rel, std::fs::read(&p).unwrap_or_default()));
            }
        }
    }
    out.sort();
    out
}

/// Asks what choosing `path` would do, sees that asking wrote nothing, then chooses it: without
/// the reader's word, then, where the dry run said it needs it, with it. Every answer must be
/// what the dry run said.
async fn dry_run_then_choose(
    engine: &Engine,
    path: Option<&Path>,
    default: &Path,
) -> bookmole::Result<bookmole::StoreCheck> {
    let folder = path.unwrap_or(default);
    let before = (engine.file_home().await.unwrap(), everything_in(folder));
    let checked = engine.check_store_location(path).await;
    assert_eq!(
        (engine.file_home().await.unwrap(), everything_in(folder)),
        before,
        "the dry run for {folder:?} wrote something"
    );
    let plain = engine.set_store_location(path, false).await;
    let same =
        |a: &EngineError, b: &EngineError| std::mem::discriminant(a) == std::mem::discriminant(b);
    match (&checked, &plain) {
        (Err(dry), Err(real)) if same(dry, real) => {}
        (Err(dry), Err(EngineError::StoreNeedsAdopting { .. }) | Ok(_)) => {
            assert!(
                path.is_none() || plain.is_err(),
                "a chosen folder taking would fail on is not taken as it is"
            );
            let taken = engine.set_store_location(path, true).await;
            assert!(
                taken.as_ref().is_err_and(|real| same(dry, real)),
                "for {folder:?} the dry run said {dry:?} and taking it {taken:?}"
            );
        }
        (Ok(dry), Err(EngineError::StoreNeedsAdopting { reason, .. })) => {
            assert!(path.is_some(), "the default folder is never refused");
            assert_eq!(dry.needs_taking, Some(*reason));
        }
        (Ok(dry), Ok(location)) => match dry.needs_taking {
            None => assert!(dry.adoption.is_none()),
            Some(_) => {
                assert!(path.is_none(), "{folder:?} needed taking: {dry:?}");
                assert_eq!(location.state, StoreState::NotThisStore);
            }
        },
        (dry, real) => panic!("for {folder:?} the dry run said {dry:?} and the call {real:?}"),
    }
    if let Ok(bookmole::StoreCheck {
        needs_taking: Some(_),
        adoption,
    }) = &checked
    {
        let taken = engine.set_store_location(path, true).await.unwrap();
        assert_eq!(taken.adoption, *adoption, "{folder:?}");
        assert_eq!(taken.state, StoreState::Ready);
    }
    checked
}

#[tokio::test]
async fn a_dry_run_of_choosing_a_folder_says_what_choosing_it_does_and_writes_nothing() {
    let (tmp, engine) = engine().await;
    let default = tmp.path().join("data/books");
    let dry = async |path: Option<&Path>| dry_run_then_choose(&engine, path, &default).await;
    let taken = |reason: AdoptRefusal, adoption: Adoption| bookmole::StoreCheck {
        needs_taking: Some(reason),
        adoption: Some(adoption),
    };
    let found = |present, missing, unknown, other_library| Adoption {
        present,
        missing,
        unknown,
        other_library,
    };

    assert_eq!(
        dry(None).await.unwrap(),
        bookmole::StoreCheck::default(),
        "the default folder, not made yet"
    );
    for refused in [
        PathBuf::from("books"),
        tmp.path().join("not yet"),
        tmp.path().join("data/vault/books"),
    ] {
        std::fs::create_dir_all(tmp.path().join("data/vault/books")).unwrap();
        assert!(
            matches!(dry(Some(&refused)).await, Err(EngineError::InvalidInput(_))),
            "{refused:?}"
        );
    }
    assert!(!tmp.path().join("not yet").exists());

    let theirs = tmp.path().join("Another Library");
    write(&theirs, MARKER, b"fedcba9876543210fedcba9876543210");
    write(&theirs, "Romola.epub", b"theirs");
    let restored_dir = tempfile::tempdir().unwrap();
    let restored = Engine::open(EngineConfig::in_memory(restored_dir.path().join("data")))
        .await
        .unwrap();
    assert_eq!(
        dry_run_then_choose(&restored, Some(&theirs), &default)
            .await
            .unwrap(),
        taken(AdoptRefusal::RecordsRestored, found(0, 0, 1, false))
    );

    let busy = tmp.path().join("Documents");
    write(&busy, "letter.txt", b"dear reader");
    write(&busy.join("drafts"), "first.txt", b"draft");
    assert_eq!(
        dry(Some(&busy)).await.unwrap(),
        taken(AdoptRefusal::OtherFiles, found(0, 0, 2, false))
    );
    assert_eq!(
        dry(Some(&theirs)).await.unwrap(),
        taken(AdoptRefusal::OtherLibrary, found(0, 0, 1, true))
    );
    let odd = tmp.path().join("Odd");
    write(&odd, MARKER, b"not a store id");
    assert_eq!(
        dry(Some(&odd)).await.unwrap().needs_taking,
        Some(AdoptRefusal::MarkerUnreadable)
    );

    let books = tmp.path().join("Books");
    write(&books, ".DS_Store", b"");
    assert_eq!(
        dry(Some(&books)).await.unwrap(),
        bookmole::StoreCheck::default()
    );
    assert!(books.join(MARKER).is_file(), "choosing it marked it");
    assert_eq!(
        dry(Some(&books)).await.unwrap(),
        bookmole::StoreCheck::default(),
        "this library's store already"
    );

    let id = book(&engine, "Middlemarch", "George Eliot").await;
    engine
        .add_stored_file(id, &write(&tmp.path().join("in"), "m.epub", b"epub"))
        .await
        .unwrap();
    std::fs::rename(books.join(MARKER), books.join("marker (conflicted copy)")).unwrap();
    assert_eq!(
        dry(Some(&books)).await.unwrap(),
        taken(AdoptRefusal::MarkerMissing, found(1, 0, 1, false)),
        "the conflicted copy of the marker is a file the records do not know"
    );

    let (tmp, engine) = self::engine().await;
    let default = tmp.path().join("data/books");
    let id = book(&engine, "Middlemarch", "George Eliot").await;
    engine
        .add_stored_file(id, &write(&tmp.path().join("in"), "m.epub", b"epub"))
        .await
        .unwrap();
    std::fs::remove_file(default.join(MARKER)).unwrap();
    assert_eq!(
        dry_run_then_choose(&engine, None, &default).await.unwrap(),
        taken(AdoptRefusal::MarkerMissing, found(1, 0, 0, false)),
        "the default folder is pointed at without the reader's word, and taken with it"
    );
}

#[tokio::test]
async fn a_dry_run_says_taking_fails_where_the_marker_cannot_be_written() {
    let (tmp, engine) = engine().await;
    let default = tmp.path().join("data/books");
    let dry = async |path: Option<&Path>| dry_run_then_choose(&engine, path, &default).await;

    let walled = tmp.path().join("Walled");
    std::fs::create_dir_all(walled.join(MARKER)).unwrap();
    write(&walled, "Romola.epub", b"romola");
    let checked = dry(Some(&walled)).await;
    assert!(
        matches!(&checked, Err(EngineError::Io(e)) if e.kind() == std::io::ErrorKind::IsADirectory),
        "a folder where the marker goes cannot be taken: {checked:?}"
    );
    assert!(walled.join(MARKER).is_dir() && walled.join("Romola.epub").is_file());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let ro = tmp.path().join("Read Only");
        let ro_busy = tmp.path().join("Read Only Books");
        std::fs::create_dir(&ro).unwrap();
        write(&ro_busy, "Romola.epub", b"romola");
        for folder in [&ro, &ro_busy] {
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o555)).unwrap();
        }
        let empty = dry(Some(&ro)).await;
        let busy = dry(Some(&ro_busy)).await;
        for folder in [&ro, &ro_busy] {
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert!(matches!(empty, Err(EngineError::Io(_))), "{empty:?}");
        assert!(
            matches!(busy, Err(EngineError::Io(_))),
            "a folder that needs taking and cannot take the marker: {busy:?}"
        );
        assert!(!ro_busy.join(MARKER).exists());
    }
}
