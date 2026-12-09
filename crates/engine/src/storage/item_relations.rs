//! Ties between two items (`item_relations`). The one written is `part-of`: a chapter of an
//! edited volume, a paper of an issue or proceedings, a poem of a collection.
//!
//! The table cannot hold what the engine promises of parts, since two devices write it apart: no
//! item is a part of itself, and no walk from a part to its wholes comes back round. Writes
//! refuse both; reads never follow a tie twice.

use std::collections::HashSet;

use sqlx::{Row, SqliteConnection};

use super::field_provenance::USER;
use super::{Source, Storage, now_unix, present_sql};
use crate::error::{EngineError, Result};

/// `book_id` is a part of `other_id`.
pub const PART_OF: &str = "part-of";
/// The longest locator accepted, in bytes.
pub const MAX_LOCATOR_LEN: usize = 128;
/// The most items a walk up from a part visits before it gives up.
const MAX_WALK: usize = 4096;

/// One end of a tie between a part and a whole: the item at the other end, and what the tie says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemPart {
    /// The part where wholes' parts were asked for, the whole where a part's wholes were.
    pub book_id: i64,
    /// The part's place among the whole's parts, where a source gave one.
    pub position: Option<i64>,
    /// Where in the whole the part sits, as printed.
    pub locator: Option<String>,
    /// Who said so. Text, since a newer build may write a source this one does not name.
    pub source: String,
    /// Unix seconds.
    pub created_at: i64,
}

fn row_to_part(r: &sqlx::sqlite::SqliteRow) -> Result<ItemPart> {
    Ok(ItemPart {
        book_id: r.try_get("end")?,
        position: r.try_get("position")?,
        locator: r.try_get("locator")?,
        source: r.try_get("source")?,
        created_at: r.try_get("created_at")?,
    })
}

fn clean_locator(locator: Option<&str>) -> Result<Option<&str>> {
    let Some(locator) = locator.map(str::trim).filter(|l| !l.is_empty()) else {
        return Ok(None);
    };
    if locator.len() > MAX_LOCATOR_LEN {
        return Err(EngineError::InvalidInput(format!(
            "a locator is at most {MAX_LOCATOR_LEN} bytes"
        )));
    }
    if locator.chars().any(char::is_control) {
        return Err(EngineError::InvalidInput(
            "a locator holds no control characters".into(),
        ));
    }
    Ok(Some(locator))
}

/// The order of the ends of ties `r`, over `books b`: by position where one was given, then by
/// the number a locator starts with, then by columns every device holds alike. The local `b.id`
/// only makes it total.
const PART_ORDER: &str = "r.position IS NULL, r.position, r.locator IS NULL, \
     CAST(r.locator AS INTEGER), b.title COLLATE NOCASE, b.created_at, b.id";

impl Storage {
    /// Says `part` is a part of `whole`, at `position` among its parts and at `locator` in it,
    /// where known. A tie the user made is never replaced by another source's: returns whether
    /// the tie was written.
    ///
    /// Refuses an item as a part of itself, and a tie that would make `whole` a part, however
    /// far down, of `part`.
    pub async fn set_part_of(
        &self,
        part: i64,
        whole: i64,
        position: Option<i64>,
        locator: Option<&str>,
        source: Source,
    ) -> Result<bool> {
        let locator = clean_locator(locator)?;
        if position.is_some_and(|p| p < 0) {
            return Err(EngineError::InvalidInput("a position is 0 or more".into()));
        }
        if part == whole {
            return Err(EngineError::InvalidInput(
                "an item is not a part of itself".into(),
            ));
        }
        let mut tx = self.pool().begin().await?;
        for id in [part, whole] {
            let exists: Option<i64> = sqlx::query_scalar("SELECT 1 FROM books WHERE id = ?")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
            if exists.is_none() {
                return Err(EngineError::NotFound(format!("book id {id}")));
            }
        }
        if reaches(&mut tx, whole, part).await? {
            return Err(EngineError::InvalidInput(
                "that would make each of the two a part of the other".into(),
            ));
        }
        let done = sqlx::query(
            "INSERT INTO item_relations
                 (book_id, relation, other_id, position, locator, source, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (book_id, relation, other_id) DO UPDATE
                SET position = excluded.position, locator = excluded.locator,
                    source = excluded.source, created_at = excluded.created_at
              WHERE item_relations.source != ?8 OR excluded.source = ?8",
        )
        .bind(part)
        .bind(PART_OF)
        .bind(whole)
        .bind(position)
        .bind(locator)
        .bind(source.as_str())
        .bind(now_unix())
        .bind(USER)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() > 0)
    }

    /// Whether `part` was said to be a part of `whole`, which it no longer is.
    pub async fn remove_part_of(&self, part: i64, whole: i64) -> Result<bool> {
        let done = sqlx::query(
            "DELETE FROM item_relations WHERE book_id = ? AND relation = ? AND other_id = ?",
        )
        .bind(part)
        .bind(PART_OF)
        .bind(whole)
        .execute(self.pool())
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// The parts of `whole` not in Recently deleted, in order.
    pub async fn parts_of(&self, whole: i64) -> Result<Vec<ItemPart>> {
        let rows = sqlx::query(&format!(
            "SELECT r.book_id AS end, r.position, r.locator, r.source, r.created_at
               FROM item_relations r JOIN books b ON b.id = r.book_id
              WHERE r.other_id = ? AND r.relation = ? AND r.book_id != r.other_id AND {}
              ORDER BY {PART_ORDER}",
            present_sql("b.id")
        ))
        .bind(whole)
        .bind(PART_OF)
        .fetch_all(self.pool())
        .await?;
        rows.iter().map(row_to_part).collect()
    }

    /// The items `part` is a part of, not in Recently deleted, in the order parts are listed in.
    pub async fn wholes_of(&self, part: i64) -> Result<Vec<ItemPart>> {
        let rows = sqlx::query(&format!(
            "SELECT r.other_id AS end, r.position, r.locator, r.source, r.created_at
               FROM item_relations r JOIN books b ON b.id = r.other_id
              WHERE r.book_id = ? AND r.relation = ? AND r.book_id != r.other_id AND {}
              ORDER BY b.title COLLATE NOCASE, b.created_at, b.id",
            present_sql("b.id")
        ))
        .bind(part)
        .bind(PART_OF)
        .fetch_all(self.pool())
        .await?;
        rows.iter().map(row_to_part).collect()
    }
}

/// Whether a walk from `from` up through the items it is a part of comes to `to`. A walk that
/// meets more than [`MAX_WALK`] items says it does, so the tie being checked is refused rather
/// than written unchecked.
async fn reaches(conn: &mut SqliteConnection, from: i64, to: i64) -> Result<bool> {
    let mut seen = HashSet::from([from]);
    let mut next = vec![from];
    while let Some(at) = next.pop() {
        let wholes: Vec<i64> = sqlx::query_scalar(
            "SELECT other_id FROM item_relations WHERE book_id = ? AND relation = ?",
        )
        .bind(at)
        .bind(PART_OF)
        .fetch_all(&mut *conn)
        .await?;
        for whole in wholes {
            if whole == to {
                return Ok(true);
            }
            if seen.insert(whole) {
                if seen.len() > MAX_WALK {
                    return Ok(true);
                }
                next.push(whole);
            }
        }
    }
    Ok(false)
}

/// A fold of `goes` into `stays` moves the ties of `goes`, before `goes` is deleted. A tie
/// between the two is dropped: it would tie `stays` to itself. Where both held the same tie to a
/// third item, the user's stays over another source's, and otherwise the one `stays` held.
pub(super) async fn repoint(conn: &mut SqliteConnection, goes: i64, stays: i64) -> Result<()> {
    sqlx::query(
        "DELETE FROM item_relations
          WHERE (book_id = ?1 AND other_id = ?2) OR (book_id = ?2 AND other_id = ?1)",
    )
    .bind(goes)
    .bind(stays)
    .execute(&mut *conn)
    .await?;
    for (mine, theirs) in [("book_id", "other_id"), ("other_id", "book_id")] {
        sqlx::query(&format!(
            "DELETE FROM item_relations AS s
              WHERE s.{mine} = ?1 AND s.source != ?3
                AND EXISTS (SELECT 1 FROM item_relations g
                             WHERE g.{mine} = ?2 AND g.relation = s.relation
                               AND g.{theirs} = s.{theirs} AND g.source = ?3)"
        ))
        .bind(stays)
        .bind(goes)
        .bind(USER)
        .execute(&mut *conn)
        .await?;
        sqlx::query(&format!(
            "UPDATE OR IGNORE item_relations SET {mine} = ? WHERE {mine} = ?"
        ))
        .bind(stays)
        .bind(goes)
        .execute(&mut *conn)
        .await?;
        sqlx::query(&format!("DELETE FROM item_relations WHERE {mine} = ?"))
            .bind(goes)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::book::Book;

    async fn library() -> Storage {
        Storage::open("sqlite::memory:").await.unwrap()
    }

    async fn item(s: &Storage, title: &str) -> i64 {
        s.upsert_book(
            &Book {
                title: Some(title.into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap()
    }

    async fn part(s: &Storage, part: i64, whole: i64) {
        assert!(
            s.set_part_of(part, whole, None, None, Source::User)
                .await
                .unwrap()
        );
    }

    fn ids(parts: &[ItemPart]) -> Vec<i64> {
        parts.iter().map(|p| p.book_id).collect()
    }

    #[tokio::test]
    async fn parts_are_listed_by_position_then_locator_then_title() {
        let s = library().await;
        let volume = item(&s, "The Cambridge Companion to George Eliot").await;
        let late = item(&s, "Eliot and politics").await;
        let early = item(&s, "Eliot and science").await;
        let front = item(&s, "Chronology").await;
        let unplaced_b = item(&s, "Works cited").await;
        let unplaced_a = item(&s, "Further reading").await;
        let first = item(&s, "A woman of many names").await;
        s.set_part_of(late, volume, None, Some("138-158"), Source::Crossref)
            .await
            .unwrap();
        s.set_part_of(early, volume, None, Some(" 98-118 "), Source::Crossref)
            .await
            .unwrap();
        s.set_part_of(front, volume, None, Some("xi-xiv"), Source::User)
            .await
            .unwrap();
        part(&s, unplaced_b, volume).await;
        part(&s, unplaced_a, volume).await;
        s.set_part_of(first, volume, Some(1), Some("20-37"), Source::User)
            .await
            .unwrap();

        let parts = s.parts_of(volume).await.unwrap();
        assert_eq!(
            ids(&parts),
            [first, front, early, late, unplaced_a, unplaced_b]
        );
        assert_eq!(parts[2].locator.as_deref(), Some("98-118"));
        assert_eq!(parts[2].source, "crossref");
        assert_eq!(ids(&s.wholes_of(early).await.unwrap()), [volume]);
        assert!(s.wholes_of(volume).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_item_is_a_part_of_several_wholes() {
        let s = library().await;
        let poem = item(&s, "O May I Join the Choir Invisible").await;
        let collected = item(&s, "The Legend of Jubal and Other Poems").await;
        let anthology = item(&s, "Victorian Women Poets").await;
        s.set_part_of(poem, collected, Some(4), Some("301-303"), Source::User)
            .await
            .unwrap();
        s.set_part_of(poem, anthology, None, Some("77"), Source::User)
            .await
            .unwrap();
        let wholes = s.wholes_of(poem).await.unwrap();
        assert_eq!(ids(&wholes), [collected, anthology]);
        assert_eq!(wholes[0].locator.as_deref(), Some("301-303"));
        assert_eq!(wholes[1].locator.as_deref(), Some("77"));

        assert!(s.remove_part_of(poem, anthology).await.unwrap());
        assert!(!s.remove_part_of(poem, anthology).await.unwrap());
        assert_eq!(ids(&s.wholes_of(poem).await.unwrap()), [collected]);
    }

    #[tokio::test]
    async fn a_ring_of_parts_is_refused_however_long() {
        let s = library().await;
        let a = item(&s, "Scenes of Clerical Life").await;
        let b = item(&s, "Janet's Repentance").await;
        let c = item(&s, "Chapter 1").await;
        assert!(matches!(
            s.set_part_of(a, a, None, None, Source::User).await,
            Err(EngineError::InvalidInput(_))
        ));
        part(&s, b, a).await;
        part(&s, c, b).await;
        for (p, w) in [(a, b), (a, c), (b, c)] {
            assert!(
                matches!(
                    s.set_part_of(p, w, None, None, Source::User).await,
                    Err(EngineError::InvalidInput(_))
                ),
                "{p} part of {w}"
            );
        }
        // Saying again what is already so is no ring.
        part(&s, c, b).await;
        assert!(matches!(
            s.set_part_of(c, 999, None, None, Source::User).await,
            Err(EngineError::NotFound(_))
        ));
    }

    /// Two devices each wrote half of a ring before they synced: the rows are there, and every
    /// read and write still ends.
    #[tokio::test]
    async fn a_ring_that_arrived_is_read_once_round_and_never_extended() {
        let s = library().await;
        let a = item(&s, "Scenes of Clerical Life").await;
        let b = item(&s, "Janet's Repentance").await;
        let c = item(&s, "Chapter 1").await;
        for (p, w) in [(a, b), (b, a), (a, a)] {
            sqlx::query(
                "INSERT INTO item_relations (book_id, relation, other_id, source, created_at)
                 VALUES (?, 'part-of', ?, 'user', 0)",
            )
            .bind(p)
            .bind(w)
            .execute(s.pool())
            .await
            .unwrap();
        }
        assert_eq!(ids(&s.parts_of(a).await.unwrap()), [b]);
        assert_eq!(ids(&s.wholes_of(a).await.unwrap()), [b]);
        part(&s, c, a).await;
        assert!(s.set_part_of(a, c, None, None, Source::User).await.is_err());
    }

    #[tokio::test]
    async fn the_readers_tie_is_not_replaced_by_a_providers() {
        let s = library().await;
        let chapter = item(&s, "Eliot and science").await;
        let volume = item(&s, "The Cambridge Companion to George Eliot").await;
        assert!(
            s.set_part_of(chapter, volume, Some(6), Some("98-118"), Source::User)
                .await
                .unwrap()
        );
        assert!(
            !s.set_part_of(chapter, volume, Some(7), Some("99"), Source::Crossref)
                .await
                .unwrap()
        );
        let parts = s.parts_of(volume).await.unwrap();
        assert_eq!(parts[0].position, Some(6));
        assert_eq!(parts[0].locator.as_deref(), Some("98-118"));
        assert!(
            s.set_part_of(chapter, volume, None, Some("98-119"), Source::User)
                .await
                .unwrap()
        );
        let parts = s.parts_of(volume).await.unwrap();
        assert_eq!(parts[0].position, None);
        assert_eq!(parts[0].locator.as_deref(), Some("98-119"));
    }

    #[tokio::test]
    async fn a_locator_and_a_position_are_checked() {
        let s = library().await;
        let chapter = item(&s, "Eliot and science").await;
        let volume = item(&s, "The Cambridge Companion to George Eliot").await;
        let long = "1".repeat(MAX_LOCATOR_LEN + 1);
        for (position, locator) in [
            (None, Some(long.as_str())),
            (None, Some("1\n2")),
            (Some(-1), None),
        ] {
            assert!(
                matches!(
                    s.set_part_of(chapter, volume, position, locator, Source::User)
                        .await,
                    Err(EngineError::InvalidInput(_))
                ),
                "{position:?} {locator:?}"
            );
        }
        s.set_part_of(chapter, volume, Some(0), Some("  "), Source::User)
            .await
            .unwrap();
        assert_eq!(s.parts_of(volume).await.unwrap()[0].locator, None);
    }

    #[tokio::test]
    async fn a_removed_item_is_not_listed_and_one_gone_for_good_takes_its_ties() {
        let s = library().await;
        let volume = item(&s, "The Cambridge Companion to George Eliot").await;
        let chapter = item(&s, "Eliot and science").await;
        let other = item(&s, "Eliot and politics").await;
        part(&s, chapter, volume).await;
        part(&s, other, volume).await;
        s.remove_book(chapter, 1_000).await.unwrap();
        assert_eq!(ids(&s.parts_of(volume).await.unwrap()), [other]);
        s.restore_book(chapter).await.unwrap();
        assert_eq!(s.parts_of(volume).await.unwrap().len(), 2);

        s.delete_book(volume).await.unwrap();
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM item_relations")
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert_eq!(left, 0);
        assert!(s.wholes_of(chapter).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_fold_moves_ties_and_drops_one_between_the_two() {
        let s = library().await;
        let volume = item(&s, "The Cambridge Companion to George Eliot").await;
        let volume_again = item(&s, "Cambridge Companion to George Eliot").await;
        let chapter = item(&s, "Eliot and science").await;
        let chapter_again = item(&s, "Eliot and science (chapter)").await;
        let other = item(&s, "Eliot and politics").await;
        s.set_part_of(chapter, volume, Some(6), Some("98-118"), Source::Crossref)
            .await
            .unwrap();
        s.set_part_of(chapter_again, volume, Some(5), Some("98"), Source::User)
            .await
            .unwrap();
        part(&s, other, volume_again).await;

        // The reader's tie stays over the provider's, whichever of the two items remains.
        let report = s.merge_books(chapter_again, chapter).await.unwrap();
        let parts = s.parts_of(volume).await.unwrap();
        assert_eq!(ids(&parts), [report.remains]);
        assert_eq!(parts[0].position, Some(5));
        assert_eq!(parts[0].source, "user");

        let report = s.merge_books(volume_again, volume).await.unwrap();
        assert_eq!(s.parts_of(report.remains).await.unwrap().len(), 2);

        // A part folded into its whole is tied to nothing.
        let whole = report.remains;
        let report = s.merge_books(other, whole).await.unwrap();
        let rows: Vec<(i64, i64)> =
            sqlx::query_as("SELECT book_id, other_id FROM item_relations ORDER BY book_id")
                .fetch_all(s.pool())
                .await
                .unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].1, report.remains);
    }
}
