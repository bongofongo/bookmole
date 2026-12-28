//! Saves from a stated base: the reader's prose is written only over the text the editor was
//! given, so an edit open across a sync never writes over what another device saved meanwhile.
//! Note text is the reader's private writing: never log it above `trace!`.

use std::path::Path;

use crate::Engine;
use crate::error::{EngineError, Result};
use crate::storage::begin;
use sqlx::SqliteConnection;

use crate::notebook::{parts_of, refuse_marker};
use crate::notes::{self, NotePart, sha256_hex};
use crate::storage::{NoteRecord, record_note_file_in, reindex_note_in};

/// A note's body with its base: what a save from this body names to say what it was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BasedBody {
    pub body: String,
    /// The SHA-256 of the body, trailing whitespace trimmed, in hex.
    pub base: String,
}

impl BasedBody {
    fn of(body: &str) -> Self {
        let body = body.trim_end();
        BasedBody {
            base: notes::body_sha256(body),
            body: body.to_owned(),
        }
    }
}

/// What is stored now, returned by a save refused for its base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredNow {
    NoteBody(BasedBody),
    /// A highlight's annotation; `None` for none.
    Annotation(Option<String>),
}

const MINE: &str = "<<<<<<< written here, not saved yet";
const THEIRS: &str = "======= saved meanwhile, most likely on another device";
const END: &str = ">>>>>>> end";

/// Both versions of a text refused for its base, in one buffer for the reader to settle: what
/// was typed here, then what is stored, between marker lines.
pub fn both_versions(typed: &str, stored: &str) -> String {
    format!(
        "{MINE}\n{}\n{THEIRS}\n{}\n{END}\n",
        typed.trim_end(),
        stored.trim_end()
    )
}

/// Whether `text` still holds a line [`both_versions`] wrote: the reader has not settled it.
pub fn holds_version_markers(text: &str) -> bool {
    text.lines()
        .any(|l| matches!(l.trim_end(), MINE | THEIRS | END))
}

/// Where a note's text stands for a save from a base: its file, and the text another device
/// sent that is not yet written to the file, where that differs.
struct Standing {
    file: String,
    arrived: Option<String>,
}

impl Standing {
    async fn read(conn: &mut SqliteConnection, note_id: i64, content: &str) -> Result<Self> {
        let file = notes::note_body(content).trim_end().to_owned();
        let due: Option<i64> = sqlx::query_scalar("SELECT 1 FROM note_files_due WHERE note_id = ?")
            .bind(note_id)
            .fetch_optional(&mut *conn)
            .await?;
        let arrived = match due {
            Some(_) => {
                sqlx::query_scalar::<_, String>("SELECT body FROM note_bodies WHERE note_id = ?")
                    .bind(note_id)
                    .fetch_optional(&mut *conn)
                    .await?
                    .map(|b| b.trim_end().to_owned())
                    .filter(|b| *b != file)
            }
            None => None,
        };
        Ok(Standing { file, arrived })
    }

    /// The base of what the reader is shown: the file.
    fn file_base(&self) -> String {
        notes::body_sha256(&self.file)
    }

    /// The base of the file and the arrived text together, given only with the refusal that
    /// shows the arrived text: a save from it is a reader's answer to both.
    fn both_base(&self, arrived: &str) -> String {
        sha256_hex(
            format!(
                "{}\n{}",
                notes::body_sha256(&self.file),
                notes::body_sha256(arrived)
            )
            .as_bytes(),
        )
    }

    /// The text a save from `base` builds on, or the refusal that shows what it did not see.
    fn check(self, note_id: i64, base: &str) -> Result<String> {
        let refuse = |body: String, base: String| EngineError::ChangedSinceRead {
            what: format!("note {note_id}"),
            now: Box::new(StoredNow::NoteBody(BasedBody { body, base })),
        };
        let file_base = self.file_base();
        match self.arrived {
            None if base == file_base => Ok(self.file),
            None => Err(refuse(self.file, file_base)),
            Some(ref arrived) => {
                let both = self.both_base(arrived);
                if base == both {
                    Ok(self.arrived.unwrap_or_default())
                } else if base == file_base {
                    Err(refuse(self.arrived.unwrap_or_default(), both))
                } else {
                    Err(refuse(self.file, file_base))
                }
            }
        }
    }
}

/// Holds a save after it read the note's file and before it writes it, until the test answers.
#[cfg(test)]
pub(crate) static SAVE_PAUSE: std::sync::Mutex<Option<SavePause>> = std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) async fn pause_save(path: &str) {
    let pause = SAVE_PAUSE.lock().unwrap().take_if(|(p, ..)| p == path);
    if let Some((_, reached, release)) = pause {
        let _ = reached.send(());
        let _ = release.await;
    }
}

/// The note's path, told when the save reaches its pause, and the answer that ends it.
#[cfg(test)]
pub(crate) type SavePause = (
    String,
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
);

impl Engine {
    /// A note's body as its file holds it, and the base a save from it names. While another
    /// device's text has arrived and is not yet in the file, a save from this base is refused
    /// with that text, so the reader sees both before anything is written.
    pub async fn note_body_based(&self, note: &NoteRecord) -> Result<BasedBody> {
        Ok(BasedBody::of(&self.note_body(note)?))
    }

    /// Checks `base` and writes what `make` builds on the text it names, in one write
    /// transaction: a sync cannot apply between the check and the write.
    async fn save_from(
        &self,
        note: &NoteRecord,
        base: &str,
        make: impl FnOnce(&str) -> Result<String>,
    ) -> Result<String> {
        let file = self.owned_note_file(note).await?;
        let mut tx = begin::write(self.storage.pool()).await?;
        let content = std::fs::read_to_string(&file)?;
        let standing = Standing::read(&mut tx, note.id, &content).await?;
        let was = standing
            .arrived
            .clone()
            .unwrap_or_else(|| standing.file.clone());
        let on = standing.check(note.id, base)?;
        let next = make(&on)?;
        let body = next.trim_end();
        notes::check_body_growth(body, Some(&was))?;
        self.put_note_text(&mut tx, note, &file, &content, body)
            .await?;
        sqlx::query("DELETE FROM note_files_due WHERE note_id = ?")
            .bind(note.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(body.to_owned())
    }

    /// Writes what `make` builds on the note's text as its file holds it now, and answers the
    /// body written. Refused as [`Engine::update_note_body_from`] is when the file changes
    /// between that read and the write, or another device's text is not in the file yet.
    pub(crate) async fn rewrite_note(
        &self,
        note: &NoteRecord,
        make: impl FnOnce(&str) -> Result<String>,
    ) -> Result<String> {
        let file = self.owned_note_file(note).await?;
        let mut tx = begin::write(self.storage.pool()).await?;
        let content = std::fs::read_to_string(&file)?;
        // Text that arrived and is not in the file yet is refused with, never written over.
        let standing = Standing::read(&mut tx, note.id, &content).await?;
        let base = standing.file_base();
        let was = standing.check(note.id, &base)?;
        let next = make(&was)?;
        let body = next.trim_end();
        notes::check_body_growth(body, Some(&was))?;
        self.put_note_text(&mut tx, note, &file, &content, body)
            .await?;
        tx.commit().await?;
        Ok(body.to_owned())
    }

    /// Replaces the note's file, whole, with `written`, only while it still holds `content`, which
    /// was read from it.
    pub(crate) async fn replace_file_read(
        &self,
        note: &NoteRecord,
        file: &Path,
        content: &str,
        written: &str,
    ) -> Result<()> {
        #[cfg(test)]
        pause_save(&note.file_path).await;
        if !crate::note_files::replace_note_file(
            &self.config.vault_dir,
            &note.file_path,
            content.as_bytes(),
            written.as_bytes(),
        )? {
            // Written over outside the app since it was read here: the reader is shown that.
            let now = std::fs::read_to_string(file)?;
            return Err(EngineError::ChangedSinceRead {
                what: format!("note {}", note.id),
                now: Box::new(StoredNow::NoteBody(BasedBody::of(&notes::note_body(&now)))),
            });
        }
        Ok(())
    }

    /// Replaces the note's file, read as `content`, with the same header over `body`, and brings
    /// the index and the record of the file in line.
    async fn put_note_text(
        &self,
        tx: &mut SqliteConnection,
        note: &NoteRecord,
        file: &Path,
        content: &str,
        body: &str,
    ) -> Result<()> {
        let written = notes::with_body(content, body);
        self.replace_file_read(note, file, content, &written)
            .await?;
        reindex_note_in(&mut *tx, note.id, &note.title, body).await?;
        record_note_file_in(
            &mut *tx,
            &note.file_path,
            note.id,
            &note.title,
            Some(&sha256_hex(written.as_bytes())),
            &notes::body_sha256(body),
        )
        .await
    }

    /// [`Engine::update_note_body`], only while the note's text is still what `base` names.
    /// Otherwise nothing is written and the error is [`EngineError::ChangedSinceRead`] with
    /// the text the reader has not seen and its base, from which a save succeeds. Answers the
    /// body saved and its base.
    pub async fn update_note_body_from(
        &self,
        note: &NoteRecord,
        base: &str,
        body: &str,
    ) -> Result<BasedBody> {
        let saved = self.save_from(note, base, |_| Ok(body.to_owned())).await?;
        Ok(BasedBody::of(&saved))
    }

    /// [`Engine::update_note_part`], only while the note's text is still what `base` names;
    /// refused as [`Engine::update_note_body_from`] is. The part is replaced in the text the
    /// base names. Answers every part and the new base.
    pub async fn update_note_part_from(
        &self,
        note_id: i64,
        n: i64,
        base: &str,
        body: &str,
    ) -> Result<(Vec<NotePart>, String)> {
        refuse_marker(body)?;
        let note = self.note_or_not_found(note_id).await?;
        let saved = self
            .save_from(&note, base, |on| {
                usize::try_from(n - 1)
                    .ok()
                    .and_then(|i| notes::replace_part(on, i, body))
                    .ok_or_else(|| EngineError::NotFound(format!("part {n} of note {note_id}")))
            })
            .await?;
        let saved = BasedBody::of(&saved);
        Ok((parts_of(&note, &saved.body), saved.base))
    }

    /// [`Engine::set_annotation`], only while the annotation is still `was` (blank counting as
    /// none). Otherwise nothing is written and the error is [`EngineError::ChangedSinceRead`]
    /// with the annotation stored now.
    pub async fn set_annotation_from(
        &self,
        highlight_id: i64,
        was: Option<&str>,
        annotation: Option<&str>,
    ) -> Result<()> {
        match self
            .storage
            .set_annotation_from(highlight_id, was, annotation)
            .await?
        {
            None => Ok(()),
            Some(now) => Err(EngineError::ChangedSinceRead {
                what: format!("the annotation of highlight {highlight_id}"),
                now: Box::new(StoredNow::Annotation(now)),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_versions_are_marked_until_the_reader_settles_them() {
        let both = both_versions("Dorothea, here.", "Dorothea, there.");
        assert!(both.contains("Dorothea, here.") && both.contains("Dorothea, there."));
        assert!(holds_version_markers(&both));
        assert!(!holds_version_markers(
            "Dorothea\n=======\nA heading underline stays prose."
        ));
    }
}
