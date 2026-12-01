//! Saves from a stated base: the reader's prose is written only over the text the editor was
//! given, so an edit open across a sync never writes over what another device saved meanwhile.
//! Note text is the reader's private writing: never log it above `trace!`.

use crate::Engine;
use crate::error::{EngineError, Result};
use crate::notebook::{parts_of, refuse_marker};
use crate::notes::{self, NotePart};
use crate::storage::NoteRecord;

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

impl Engine {
    /// A note's body as a save from a base compares it: the file's (the origin), except while
    /// another device's text has arrived and is not yet written to the file, when it is that
    /// text.
    async fn stored_body(&self, note: &NoteRecord) -> Result<String> {
        if self.storage.note_file_due(note.id).await?.is_some()
            && let Some(arrived) = self.storage.indexed_body(note.id).await?
        {
            return Ok(arrived.trim_end().to_owned());
        }
        self.note_body(note)
    }

    /// A note's body and its base, for an editor that saves with
    /// [`Engine::update_note_body_from`].
    pub async fn note_body_based(&self, note: &NoteRecord) -> Result<BasedBody> {
        Ok(BasedBody::of(&self.stored_body(note).await?))
    }

    async fn check_base(&self, note: &NoteRecord, base: &str) -> Result<String> {
        let now = self.stored_body(note).await?;
        if notes::body_sha256(&now) == base {
            return Ok(now);
        }
        Err(EngineError::ChangedSinceRead {
            what: format!("note {}", note.id),
            now: Box::new(StoredNow::NoteBody(BasedBody::of(&now))),
        })
    }

    /// [`Engine::update_note_body`], only while the note's body is still the one `base` names.
    /// Otherwise nothing is written and the error is [`EngineError::ChangedSinceRead`] with the
    /// body stored now and its base, from which a save succeeds. Answers the body saved and its
    /// base.
    pub async fn update_note_body_from(
        &self,
        note: &NoteRecord,
        base: &str,
        body: &str,
    ) -> Result<BasedBody> {
        self.check_base(note, base).await?;
        self.update_note_body(note, body).await?;
        Ok(BasedBody::of(body))
    }

    /// [`Engine::update_note_part`], only while the note's whole body is still the one `base`
    /// names; refused as [`Engine::update_note_body_from`] is. Answers every part and the new
    /// base.
    pub async fn update_note_part_from(
        &self,
        note_id: i64,
        n: i64,
        base: &str,
        body: &str,
    ) -> Result<(Vec<NotePart>, String)> {
        refuse_marker(body)?;
        let note = self.note_or_not_found(note_id).await?;
        let now = self.check_base(&note, base).await?;
        let next = usize::try_from(n - 1)
            .ok()
            .and_then(|i| notes::replace_part(&now, i, body))
            .ok_or_else(|| EngineError::NotFound(format!("part {n} of note {note_id}")))?;
        self.write_note_body(&note, &next).await?;
        let next = BasedBody::of(&next);
        Ok((parts_of(&note, &next.body), next.base))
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
