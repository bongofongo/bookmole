//! Note kinds: which a note may take, one literature note per item, and the kind in the file's
//! header as the origin of the row's.

mod common;
use bookmole::notes::{frontmatter_and_body, parse_frontmatter};
use bookmole::{Engine, EngineError, KindRefusal, NewNoteInput, NoteKind};
use common::{engine, seed_book};

async fn note(e: &Engine, book: Option<i64>, kind: NoteKind, title: &str) -> bookmole::Result<i64> {
    e.create_note(NewNoteInput {
        book_id: book,
        kind,
        title: Some(title.into()),
        body: format!("{title}, in a sentence."),
        ..Default::default()
    })
    .await
    .map(|n| n.id)
}

fn refusal(err: EngineError) -> KindRefusal {
    match err {
        EngineError::NoteKindRefused(r) => r,
        other => panic!("expected a kind refusal, got {other:?}"),
    }
}

fn file_of(e: &Engine, id: i64) -> std::path::PathBuf {
    let rt = tokio::runtime::Handle::current();
    let note = tokio::task::block_in_place(|| rt.block_on(e.get_note(id)))
        .unwrap()
        .unwrap();
    e.note_path(&note).unwrap()
}

fn header_kind(content: &str) -> Option<String> {
    parse_frontmatter(content)
        .0
        .into_iter()
        .find(|(k, _)| k == "kind")
        .map(|(_, v)| v)
}

async fn kind_of(e: &Engine, id: i64) -> String {
    e.get_note(id).await.unwrap().unwrap().kind
}

#[tokio::test(flavor = "multi_thread")]
async fn each_kind_is_made_with_the_anchor_it_needs() {
    let (_t, e) = engine().await;
    let book = seed_book(&e, "Middlemarch").await;
    note(&e, None, NoteKind::Question, "Why Casaubon?")
        .await
        .unwrap();
    note(&e, Some(book), NoteKind::Claim, "Ladislaw is the hinge")
        .await
        .unwrap();
    assert_eq!(
        refusal(
            note(&e, None, NoteKind::Literature, "Unanchored")
                .await
                .unwrap_err()
        ),
        KindRefusal::NeedsItem
    );
    assert_eq!(
        refusal(
            note(&e, Some(book), NoteKind::Reflection, "No reading")
                .await
                .unwrap_err()
        ),
        KindRefusal::NeedsReading(NoteKind::Reflection)
    );
    let first = note(&e, Some(book), NoteKind::Literature, "Middlemarch")
        .await
        .unwrap();
    let second = note(&e, Some(book), NoteKind::Literature, "Middlemarch again")
        .await
        .unwrap_err();
    let refused = refusal(second);
    assert_eq!(
        refused,
        KindRefusal::LiteratureTaken {
            note_id: first,
            title: "Middlemarch".into()
        }
    );
    assert!(
        refused.to_string().contains(&format!("#{first}")),
        "{refused}"
    );
    assert_eq!(
        e.list_notes(Default::default(), None).await.unwrap().len(),
        3
    );
    let vault_files = walk(e.vault_dir());
    assert_eq!(vault_files, 3, "a refused note leaves no file behind");
}

fn walk(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| {
                    let p = e.path();
                    if p.is_dir() { walk(&p) } else { 1 }
                })
                .sum()
        })
        .unwrap_or(0)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kind_change_rewrites_only_the_kind_line() {
    let (_t, e) = engine().await;
    let book = seed_book(&e, "Middlemarch").await;
    let id = note(&e, Some(book), NoteKind::Note, "Dorothea")
        .await
        .unwrap();
    let path = file_of(&e, id);
    let before = std::fs::read_to_string(&path).unwrap();

    let changed = e.set_note_kind(id, NoteKind::Literature).await.unwrap();
    assert_eq!(changed.kind, "literature");
    let after = std::fs::read_to_string(&path).unwrap();
    assert_eq!(after, before.replace("kind: note\n", "kind: literature\n"));
    assert_eq!(
        e.literature_note_for(book).await.unwrap().map(|n| n.id),
        Some(id)
    );

    let other = note(&e, Some(book), NoteKind::Claim, "A claim")
        .await
        .unwrap();
    let other_path = file_of(&e, other);
    let untouched = std::fs::read_to_string(&other_path).unwrap();
    let refused = refusal(
        e.set_note_kind(other, NoteKind::Literature)
            .await
            .unwrap_err(),
    );
    assert_eq!(
        refused,
        KindRefusal::LiteratureTaken {
            note_id: id,
            title: "Dorothea".into()
        }
    );
    assert_eq!(kind_of(&e, other).await, "claim");
    assert_eq!(std::fs::read_to_string(&other_path).unwrap(), untouched);

    let loose = note(&e, None, NoteKind::Note, "Loose").await.unwrap();
    assert_eq!(
        refusal(
            e.set_note_kind(loose, NoteKind::Literature)
                .await
                .unwrap_err()
        ),
        KindRefusal::NeedsItem
    );
    assert_eq!(
        refusal(e.set_note_kind(loose, NoteKind::Review).await.unwrap_err()),
        KindRefusal::NeedsReading(NoteKind::Review)
    );
    assert!(matches!(
        e.set_note_kind(loose, NoteKind::Other("thesis".into()))
            .await
            .unwrap_err(),
        EngineError::NoteKindRefused(KindRefusal::Unknown(_))
    ));

    e.set_note_kind(id, NoteKind::Question).await.unwrap();
    assert!(e.literature_note_for(book).await.unwrap().is_none());
    e.set_note_kind(other, NoteKind::Literature).await.unwrap();
    assert_eq!(
        e.literature_note_for(book).await.unwrap().map(|n| n.id),
        Some(other)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reflection_is_one_per_reading_when_a_note_becomes_one() {
    let (_t, e) = engine().await;
    let book = seed_book(&e, "Middlemarch").await;
    let reflection = e.open_reflection_record(book, None).await.unwrap();
    let reading = reflection.reading_id.unwrap();
    let id = e
        .create_note(NewNoteInput {
            book_id: Some(book),
            reading_id: Some(reading),
            title: Some("Margins".into()),
            body: "Kept beside the reading.".into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .id;
    assert_eq!(
        refusal(e.set_note_kind(id, NoteKind::Reflection).await.unwrap_err()),
        KindRefusal::ReadingTaken {
            kind: NoteKind::Reflection,
            note_id: reflection.id,
            title: reflection.title.clone()
        }
    );
    e.set_note_kind(id, NoteKind::Review).await.unwrap();
    e.set_note_kind(reflection.id, NoteKind::Note)
        .await
        .unwrap();
    e.set_note_kind(id, NoteKind::Reflection).await.unwrap();
    assert_eq!(
        e.note_for_reading(reading, "reflection")
            .await
            .unwrap()
            .map(|n| n.id),
        Some(id)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_literature_note_is_the_oldest_and_opening_it_makes_one_once() {
    let (_t, e) = engine().await;
    let book = seed_book(&e, "Middlemarch").await;
    assert!(e.literature_note_for(book).await.unwrap().is_none());
    let opened = e.open_literature_note(book).await.unwrap();
    assert_eq!(
        (opened.kind.as_str(), opened.title.as_str()),
        ("literature", "Middlemarch")
    );
    assert_eq!(e.open_literature_note(book).await.unwrap().id, opened.id);

    // As a duplicate from another device would arrive: older, and kept.
    e.storage()
        .write_as_newer_build(&format!(
            "INSERT INTO notes (book_id, file_path, title, kind, created_at, last_modified)
             VALUES ({book}, 'middlemarch/older.md', 'Middlemarch', 'literature', 1, 1)"
        ))
        .await
        .unwrap();
    let oldest = e.literature_note_for(book).await.unwrap().unwrap();
    assert_eq!(oldest.file_path, "middlemarch/older.md");
    assert_eq!(e.open_literature_note(book).await.unwrap().id, oldest.id);
    let literature: Vec<_> = e
        .list_notes(bookmole::NoteScope::Book(book), None)
        .await
        .unwrap()
        .into_iter()
        .filter(|n| n.kind == "literature")
        .collect();
    assert_eq!(literature.len(), 2, "duplicates are kept");
}

/// The reader edits the file in a plain text editor.
fn edit(path: &std::path::Path, from: &str, to: &str) {
    let content = std::fs::read_to_string(path).unwrap();
    assert!(content.contains(from), "{content}");
    std::fs::write(path, content.replacen(from, to, 1)).unwrap();
}

/// Moves the file's modification time an hour on, so the vault sweep reads it again.
fn touch(path: &std::path::Path) {
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(later)
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kind_typed_into_the_header_is_not_taken_in() {
    let (_t, e) = engine().await;
    let book = seed_book(&e, "Middlemarch").await;
    let id = note(&e, Some(book), NoteKind::Note, "Lydgate")
        .await
        .unwrap();
    let rec = e.get_note(id).await.unwrap().unwrap();
    let path = file_of(&e, id);

    // A body edited in a text editor is taken in, and the header's kind stays as it was.
    edit(&path, "in a sentence.", "in a sentence, rewritten.");
    e.refresh_note_from_disk(&rec).await.unwrap();
    assert_eq!(
        e.note_body(&rec).unwrap(),
        "Lydgate, in a sentence, rewritten."
    );
    assert_eq!(kind_of(&e, id).await, "note");
    let content = std::fs::read_to_string(&path).unwrap();
    assert_eq!(header_kind(&content).as_deref(), Some("note"));

    // A kind typed into the header, allowed or not, known or not, is not taken in; nothing
    // errors and the file is left as the reader wrote it.
    for typed in ["question", "literature", "reflection", "thesis"] {
        let content = std::fs::read_to_string(&path).unwrap();
        let was = header_kind(&content).unwrap();
        edit(&path, &format!("kind: {was}"), &format!("kind: {typed}"));
        let edited = std::fs::read_to_string(&path).unwrap();
        e.refresh_note_from_disk(&rec).await.unwrap();
        touch(&path);
        e.reconcile_vault().await.unwrap();
        assert_eq!(kind_of(&e, id).await, "note", "{typed} was not taken in");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
    }

    // Setting the kind brings the header back in step with the row.
    e.set_note_kind(id, NoteKind::Note).await.unwrap();
    let content = std::fs::read_to_string(&path).unwrap();
    assert_eq!(header_kind(&content).as_deref(), Some("note"));
    assert!(content.contains("in a sentence, rewritten."));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_saved_body_keeps_the_header_kind() {
    let (_t, e) = engine().await;
    let id = note(&e, None, NoteKind::Claim, "Fred").await.unwrap();
    let path = file_of(&e, id);
    let rec = e.get_note(id).await.unwrap().unwrap();
    let based = e.note_body_based(&rec).await.unwrap();
    e.update_note_body_from(&rec, &based.base, "Fred owes Mary an apology.")
        .await
        .unwrap();
    e.update_note_body(&rec, "Fred owes Mary two apologies.")
        .await
        .unwrap();
    assert_eq!(kind_of(&e, id).await, "claim");
    let content = std::fs::read_to_string(&path).unwrap();
    assert_eq!(header_kind(&content).as_deref(), Some("claim"));
    assert_eq!(
        frontmatter_and_body(&content).1.trim_end(),
        "Fred owes Mary two apologies."
    );
}

/// Folding two readings demotes one reflection to a note in the row and leaves its header
/// saying reflection. Reading that file back must not make it a reflection again.
#[tokio::test(flavor = "multi_thread")]
async fn a_reflection_demoted_by_a_reading_merge_stays_a_note_when_its_file_is_read() {
    let (_t, e) = engine().await;
    let book = seed_book(&e, "Middlemarch").await;
    let first = e.open_reflection_record(book, None).await.unwrap();
    let first_reading = first.reading_id.unwrap();
    e.storage()
        .write_as_newer_build(&format!(
            "INSERT INTO readings (book_id, started_at, finished_at, status, source, created_at,
                                   last_modified)
             VALUES ({book}, 1, 2, 'finished', 'manual', 1, 1)"
        ))
        .await
        .unwrap();
    let second_reading = e
        .list_readings(book)
        .await
        .unwrap()
        .iter()
        .map(|r| r.id)
        .max()
        .unwrap();
    assert_ne!(second_reading, first_reading);
    let second = e
        .open_reflection_record(book, Some(second_reading))
        .await
        .unwrap();
    assert_ne!(second.id, first.id);

    e.merge_readings(first_reading, second_reading)
        .await
        .unwrap();
    let mut demoted = None;
    for id in [first.id, second.id] {
        if kind_of(&e, id).await == "note" {
            demoted = Some(id);
        }
    }
    let demoted = demoted.expect("one reflection became a note");
    let path = file_of(&e, demoted);
    let content = std::fs::read_to_string(&path).unwrap();
    assert_eq!(header_kind(&content).as_deref(), Some("reflection"));

    touch(&path);
    e.reconcile_vault().await.unwrap();
    let rec = e.get_note(demoted).await.unwrap().unwrap();
    e.refresh_note_from_disk(&rec).await.unwrap();
    assert_eq!(kind_of(&e, demoted).await, "note");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kind_change_is_not_news_to_the_vault_sweep() {
    let (_t, e) = engine().await;
    let id = note(&e, None, NoteKind::Note, "Bulstrode").await.unwrap();
    // Older than any write: the stamp the change leaves is what is compared.
    e.storage()
        .write_as_newer_build(&format!(
            "UPDATE notes SET last_modified = 1 WHERE id = {id}"
        ))
        .await
        .unwrap();
    e.set_note_kind(id, NoteKind::Question).await.unwrap();
    let path = file_of(&e, id);
    let written = std::fs::metadata(&path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let stamped = e
        .storage()
        .note_files()
        .await
        .unwrap()
        .into_iter()
        .find(|n| n.id == id)
        .unwrap()
        .last_modified;
    assert!(stamped >= written, "{stamped} < {written}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_literature_note_opened_twice_at_once_is_one_note() {
    let (_t, e) = engine().await;
    let book = seed_book(&e, "Middlemarch").await;
    let e = std::sync::Arc::new(e);
    let opens: Vec<_> = (0..4)
        .map(|_| {
            let e = e.clone();
            tokio::spawn(async move { e.open_literature_note(book).await })
        })
        .collect();
    let mut ids = Vec::new();
    for open in opens {
        ids.push(open.await.unwrap().unwrap().id);
    }
    ids.dedup();
    assert_eq!(
        ids.len(),
        1,
        "every caller ends with the same note: {ids:?}"
    );
    let note = e.get_note(ids[0]).await.unwrap().unwrap();
    assert!(
        e.note_path(&note).unwrap().exists(),
        "its file was not taken by a caller that lost"
    );
    let literature = e
        .list_notes(bookmole::NoteScope::Book(book), None)
        .await
        .unwrap()
        .into_iter()
        .filter(|n| n.kind == "literature")
        .count();
    assert_eq!(literature, 1);
}
