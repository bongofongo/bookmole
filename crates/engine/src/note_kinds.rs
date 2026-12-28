//! Changing a note's kind, and an item's literature note. The row is the note's kind; the
//! file's header is written to match it and never read back into it.

use crate::Engine;
use crate::error::{EngineError, Result};
use crate::notes::{self, CreatedNote, KindRefusal, NewNoteInput, NoteKind, sha256_hex};
use crate::storage::{KindTaken, NoteRecord, now_unix, record_note_file_in, take_kind_in};

impl Engine {
    /// Gives a note another kind, under the kind's rules: a reflection or review needs the
    /// note's reading and is one per reading, a literature note needs its item and is one per
    /// item. Refused with [`EngineError::NoteKindRefused`], or, when the file changes while its
    /// header is written, [`EngineError::ChangedSinceRead`], changing nothing. The file's header
    /// gets the kind, even when the row already had it, and keeps every other byte; a file with
    /// no header is left alone.
    pub async fn set_note_kind(&self, note_id: i64, kind: NoteKind) -> Result<NoteRecord> {
        let note = self.note_or_not_found(note_id).await?;
        let file = self.owned_note_file(&note).await?;
        let mut tx = crate::storage::begin::write(self.storage.pool()).await?;
        let taken = take_kind_in(&mut tx, note_id, &kind).await?;
        if let KindTaken::Refused(refusal) = taken {
            return Err(refusal.into());
        }
        let mut wrote = false;
        if let Some(content) = notes::content_on_disk(&file)?
            && let Some(rewritten) = notes::with_kind(&content, kind.as_str())
            && rewritten != content
        {
            let own: Option<Option<String>> = sqlx::query_scalar(
                "SELECT file_sha256 FROM note_files WHERE path = ? AND note_id = ?",
            )
            .bind(&note.file_path)
            .bind(note_id)
            .fetch_optional(&mut *tx)
            .await?;
            self.replace_file_read(&note, &file, &content, &rewritten)
                .await?;
            wrote = true;
            // Still this device's own copy only if it was before: the reader's unsaved edit is
            // not claimed as read in.
            if own.flatten().as_deref() == Some(&sha256_hex(content.as_bytes())) {
                record_note_file_in(
                    &mut tx,
                    &note.file_path,
                    note_id,
                    &note.title,
                    Some(&sha256_hex(rewritten.as_bytes())),
                    &notes::body_sha256(&notes::note_body(&rewritten)),
                )
                .await?;
            }
            // The vault sweep rereads a file newer than its note; this write is not news to it.
            let written_at = std::fs::metadata(&file)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs() as i64);
            sqlx::query("UPDATE notes SET last_modified = ? WHERE id = ?")
                .bind(now_unix().max(written_at))
                .bind(note_id)
                .execute(&mut *tx)
                .await?;
        }
        if matches!(taken, KindTaken::Same) && !wrote {
            return Ok(note);
        }
        tx.commit().await?;
        self.note_or_not_found(note_id).await
    }

    /// The item's literature note: the oldest by `(created_at, file_path)` when notes made on
    /// several devices arrived by sync, so every device answers alike.
    pub async fn literature_note_for(&self, book_id: i64) -> Result<Option<NoteRecord>> {
        self.storage.literature_note_for(book_id).await
    }

    /// The item's literature note, made the first time with the item's title and an empty
    /// body. Two asked for at once end with the same note.
    pub async fn open_literature_note(&self, book_id: i64) -> Result<NoteRecord> {
        if let Some(note) = self.storage.literature_note_for(book_id).await? {
            return Ok(note);
        }
        let book = self
            .storage
            .get_book(book_id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("book id {book_id}")))?;
        let created = self
            .create_note(NewNoteInput {
                book_id: Some(book_id),
                kind: NoteKind::Literature,
                title: Some(book.display_title().to_owned()),
                body: String::new(),
                ..Default::default()
            })
            .await;
        match created {
            Ok(CreatedNote { id, .. }) => self.note_or_not_found(id).await,
            // Made by another caller between the look and the insert.
            Err(EngineError::NoteKindRefused(KindRefusal::LiteratureTaken { note_id, .. })) => {
                self.note_or_not_found(note_id).await
            }
            Err(e) => Err(e),
        }
    }
}
