//! What a deleted note was tied to, read before its row goes and written again when it comes back.

use sqlx::{Row, SqliteConnection};

use super::notes::{Titles, groups, path_key, put_body, stamp_parts, write_links};
use super::{NoteRecord, Storage, begin, now_unix};
use crate::error::{EngineError, Result};

/// A row as it stood: SQLite gives a deleted row's id out again, so the id alone could name another
/// by the time a note comes back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowStamp {
    pub id: i64,
    pub created_at: i64,
}

/// The rows a note names, and those that name it and go with it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NoteTies {
    pub book: Option<RowStamp>,
    pub reading: Option<RowStamp>,
    pub highlight: Option<RowStamp>,
    /// The passages it cites, each with when it was cited.
    pub citations: Vec<(RowStamp, i64)>,
    /// A review's rating: its scale, and the raw value on it.
    pub rating: Option<(RowStamp, f64)>,
}

async fn stamp(
    conn: &mut SqliteConnection,
    table: &'static str,
    id: Option<i64>,
) -> Result<Option<RowStamp>> {
    let Some(id) = id else { return Ok(None) };
    let sql = format!("SELECT created_at FROM {table} WHERE id = ?");
    let created_at: Option<i64> = sqlx::query_scalar(&sql)
        .bind(id)
        .fetch_optional(conn)
        .await?;
    Ok(created_at.map(|created_at| RowStamp { id, created_at }))
}

/// The id, while the row is still the one stamped.
async fn still(
    conn: &mut SqliteConnection,
    table: &'static str,
    was: Option<RowStamp>,
) -> Result<Option<i64>> {
    let now = stamp(conn, table, was.map(|w| w.id)).await?;
    Ok(now.filter(|now| Some(*now) == was).map(|now| now.id))
}

impl Storage {
    pub(crate) async fn note_ties(&self, note: &NoteRecord) -> Result<NoteTies> {
        let mut conn = self.pool().acquire().await?;
        let citations = sqlx::query(
            "SELECT h.id, h.created_at, c.created_at AS cited_at FROM citations c JOIN highlights h ON h.id = c.highlight_id
              WHERE c.note_id = ? ORDER BY c.created_at, h.id",
        )
        .bind(note.id)
        .fetch_all(&mut *conn)
        .await?
        .iter()
        .map(|r| {
            let highlight = RowStamp {
                id: r.try_get("id")?,
                created_at: r.try_get("created_at")?,
            };
            Ok((highlight, r.try_get("cited_at")?))
        })
        .collect::<Result<_>>()?;
        let rated: Option<(i64, f64)> =
            sqlx::query_as("SELECT scale_id, value FROM review_ratings WHERE note_id = ?")
                .bind(note.id)
                .fetch_optional(&mut *conn)
                .await?;
        let rating = match rated {
            Some((scale, value)) => stamp(&mut conn, "rating_scales", Some(scale))
                .await?
                .map(|scale| (scale, value)),
            None => None,
        };
        Ok(NoteTies {
            book: stamp(&mut conn, "books", note.book_id).await?,
            reading: stamp(&mut conn, "readings", note.reading_id).await?,
            highlight: stamp(&mut conn, "highlights", note.highlight_id).await?,
            citations,
            rating,
        })
    }

    /// Whether no note's path names the file `path` does.
    pub(crate) async fn note_path_is_free(&self, path: &str) -> Result<bool> {
        let mut conn = self.pool().acquire().await?;
        path_is_free(&mut conn, path).await
    }

    /// Inserts a deleted note again, at `path`, under a new id, with its dates. A tie whose row is
    /// gone is left out. Refused when its read has another note of a kind it holds one of.
    pub(crate) async fn insert_deleted_note(
        &self,
        note: &NoteRecord,
        ties: &NoteTies,
        path: &str,
        body: &str,
        links: &[String],
    ) -> Result<i64> {
        let mut tx = begin::write(self.pool()).await?;
        if !path_is_free(&mut tx, path).await? {
            return Err(EngineError::InvalidInput(
                "another note's file has this name but for case or accents".into(),
            ));
        }
        let book = still(&mut tx, "books", ties.book).await?;
        let reading = still(&mut tx, "readings", ties.reading).await?;
        let highlight = still(&mut tx, "highlights", ties.highlight).await?;
        if matches!(note.kind.as_str(), "reflection" | "review")
            && let Some(reading) = reading
        {
            let taken: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM notes WHERE reading_id = ? AND kind = ?)",
            )
            .bind(reading)
            .bind(&note.kind)
            .fetch_one(&mut *tx)
            .await?;
            if taken {
                return Err(EngineError::InvalidInput(format!(
                    "this read has another {} now; delete that one to bring this one back",
                    note.kind
                )));
            }
        }
        let now = now_unix();
        let seconds = |t: Option<time::OffsetDateTime>| t.map_or(now, |t| t.unix_timestamp());
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO notes (book_id, reading_id, highlight_id, page, location, file_path,
                                title, kind, created_at, last_modified)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(book)
        .bind(reading)
        .bind(highlight)
        .bind(note.page)
        .bind(&note.location)
        .bind(path)
        .bind(&note.title)
        .bind(&note.kind)
        .bind(seconds(note.created_at))
        .bind(seconds(note.last_modified))
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO notes_fts (rowid, title, body) VALUES (?, ?, ?)")
            .bind(id)
            .bind(&note.title)
            .bind(body)
            .execute(&mut *tx)
            .await?;
        put_body(&mut tx, id, body).await?;
        write_links(&mut tx, id, &note.title, links, &mut Titles::Each).await?;
        stamp_parts(&mut tx, id, body).await?;

        for (cited, at) in &ties.citations {
            if let Some(highlight) = still(&mut tx, "highlights", Some(*cited)).await? {
                sqlx::query(
                    "INSERT INTO citations (note_id, highlight_id, created_at) VALUES (?, ?, ?)
                     ON CONFLICT DO NOTHING",
                )
                .bind(id)
                .bind(highlight)
                .bind(at)
                .execute(&mut *tx)
                .await?;
            }
        }
        if note.kind == "review"
            && let Some((scale, value)) = ties.rating
            && let Some(scale) = still(&mut tx, "rating_scales", Some(scale)).await?
        {
            sqlx::query("INSERT INTO review_ratings (note_id, scale_id, value) VALUES (?, ?, ?)")
                .bind(id)
                .bind(scale)
                .bind(value)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(id)
    }
}

async fn path_is_free(conn: &mut SqliteConnection, path: &str) -> Result<bool> {
    let key = path_key(path);
    Ok(groups(conn, &[key.clone()].into())
        .await?
        .get(&key)
        .is_none_or(Vec::is_empty))
}
