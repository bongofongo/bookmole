//! Deleting a note so that it can come back. The caller holds what was deleted: nothing of it is
//! kept here, so it lasts only as long as the caller does.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::Engine;
use crate::error::{EngineError, Result};
use crate::notes;
use crate::storage::{NoteRecord, NoteTies};

/// A note as [`Engine::delete_note_to_restore`] removed it, for [`Engine::restore_note`].
#[derive(Debug, Clone)]
pub struct DeletedNote {
    pub note: NoteRecord,
    /// The whole file, frontmatter included.
    pub text: String,
    pub ties: NoteTies,
}

impl DeletedNote {
    /// The note's body, as [`Engine::note_body`] gave it.
    pub fn body(&self) -> String {
        notes::note_body(&self.text).trim_end().to_string()
    }
}

/// `path` with `-n` before its extension; `path` itself for the first.
fn beside(path: &str, n: usize) -> String {
    if n < 2 {
        return path.to_string();
    }
    match path.rsplit_once('.') {
        Some((stem, ext)) => format!("{stem}-{n}.{ext}"),
        None => format!("{path}-{n}"),
    }
}

/// Writes `text` at `file` unless a file is there. The caller already has an error to answer with.
fn put_back(file: &Path, text: &str) {
    let written = std::fs::File::create_new(file).and_then(|mut f| f.write_all(text.as_bytes()));
    if let Err(error) = written
        && error.kind() != std::io::ErrorKind::AlreadyExists
    {
        tracing::warn!(%error, "could not put back the file of a note that was not deleted");
    }
}

impl Engine {
    /// [`Engine::delete_note`], answering what [`Engine::restore_note`] needs to put the note back.
    /// Where the note has no file of its own to read, its text is the indexed one under the
    /// frontmatter a new file would get. A file that cannot be read is an error, and the note stays.
    pub async fn delete_note_to_restore(&self, note: &NoteRecord) -> Result<DeletedNote> {
        let read = match self.owned_note_file(note).await {
            Ok(file) => match std::fs::read_to_string(&file) {
                Ok(text) => Some(text),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            },
            Err(EngineError::InvalidInput(_)) => None,
            Err(e) => return Err(e),
        };
        let had_file = read.is_some();
        let text = match read {
            Some(text) => text,
            None => {
                let row = self
                    .storage
                    .note_to_write(note.id)
                    .await?
                    .ok_or_else(|| EngineError::NotFound(format!("note id {}", note.id)))?;
                let body = row.body.clone().unwrap_or_default();
                crate::note_files::whole_file(&self.storage, &row, &body).await?
            }
        };
        let ties = self.storage.note_ties(note).await?;
        if let Err(e) = self.delete_note(note).await {
            // The file goes before the row, so the note may stand without its text.
            if had_file && let Ok(file) = self.owned_note_file(note).await {
                put_back(&file, &text);
            }
            return Err(e);
        }
        Ok(DeletedNote {
            note: note.clone(),
            text,
            ties,
        })
    }

    /// Puts a deleted note back: its file at its old path, or beside it where that name has been
    /// taken since, and its row with the same dates, ties, citations and rating, under a new id.
    /// Links to it resolve again. A book, read or passage gone for good is left out; a book in
    /// Recently deleted is not gone, and keeps its notes. Refused, with nothing written, when the
    /// note is a review or reflection of a read that has another one now.
    pub async fn restore_note(&self, deleted: &DeletedNote) -> Result<NoteRecord> {
        let mut note = deleted.note.clone();
        note.kind = note.kind.parse::<notes::NoteKind>()?.as_str().to_string();
        std::fs::create_dir_all(&self.config.vault_dir)?;
        let (path, file) = self
            .place_again(&deleted.note.file_path, &deleted.text)
            .await?;
        let body = notes::note_body(&deleted.text);
        let links = notes::extract_wikilinks(&body);
        let inserted = self
            .storage
            .insert_deleted_note(&note, &deleted.ties, &path, &body, &links)
            .await;
        let id = match inserted {
            Ok(id) => id,
            Err(e) => {
                // No row claims the file, so nothing would ever adopt it.
                std::fs::remove_file(&file).ok();
                return Err(e);
            }
        };
        notes::record_written(
            &self.storage,
            &path,
            id,
            &deleted.note.title,
            &deleted.text,
            &body,
        )
        .await;
        self.storage
            .get_note(id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("note id {id}")))
    }

    /// Writes `text` at `path`, or at the first name beside it that no note and no file has.
    async fn place_again(&self, path: &str, text: &str) -> Result<(String, PathBuf)> {
        let mut n = 1;
        loop {
            let path = beside(path, n);
            n += 1;
            let file = notes::note_file(&self.config.vault_dir, &path)?;
            if !self.storage.note_path_is_free(&path).await? {
                continue;
            }
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let mut made = match std::fs::File::create_new(&file) {
                Ok(made) => made,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            };
            if let Err(e) = made.write_all(text.as_bytes()) {
                std::fs::remove_file(&file).ok();
                return Err(e.into());
            }
            return Ok((path, file));
        }
    }
}
