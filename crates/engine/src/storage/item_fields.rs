//! Bibliographic details of an item beyond the book's own columns (`item_fields`), one per CSL
//! variable, and the records providers offer for an item (`item_suggestions`, this device's
//! only).

use sqlx::{Row, SqliteConnection};

use super::begin;
use super::field_provenance::USER;
use super::reader_values::{self, KIND, SHOWN_DETAILS};
use super::{Source, Storage, now_unix};
use crate::error::{EngineError, Result};

/// The longest field name accepted, in bytes.
pub const MAX_FIELD_NAME_LEN: usize = 64;
/// The longest field value accepted, in bytes.
pub const MAX_FIELD_VALUE_LEN: usize = 16 * 1024;
/// The longest suggestion record accepted, in bytes.
pub const MAX_SUGGESTION_LEN: usize = 256 * 1024;

/// One detail of an item, as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemField {
    /// A CSL variable name: `container-title`, `volume`, `page`, ...
    pub field: String,
    /// Plain text, or CSL-JSON text for a list of names.
    pub value: String,
    /// Who supplied it. Text, since a newer build may write a source this one does not name.
    pub source: String,
    /// Unix seconds.
    pub fetched_at: i64,
}

/// A record a provider offered for an item, not dismissed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemSuggestion {
    pub id: i64,
    pub book_id: i64,
    pub provider: String,
    /// The record's identity at its provider.
    pub key: String,
    /// The record, as JSON.
    pub record: String,
    /// Unix seconds.
    pub found_at: i64,
}

fn field_name(field: &str) -> Result<&str> {
    let field = field.trim();
    if field.is_empty() || field.len() > MAX_FIELD_NAME_LEN {
        return Err(EngineError::InvalidInput(format!(
            "a field name is 1 to {MAX_FIELD_NAME_LEN} bytes"
        )));
    }
    if field.chars().any(char::is_control) {
        return Err(EngineError::InvalidInput(
            "a field name holds no control characters".into(),
        ));
    }
    Ok(field)
}

/// A detail's name, which is never the reader's kind's row.
fn detail_name(field: &str) -> Result<&str> {
    let field = field_name(field)?;
    if field == KIND {
        return Err(EngineError::InvalidInput(
            "an item's kind is not one of its details: set it as its kind".into(),
        ));
    }
    Ok(field)
}

/// SQL: the value item `book` (a `books` alias) shows for the detail `field` (a compile-time
/// name), or NULL.
pub(super) fn detail_sql(book: &str, field: &str) -> String {
    reader_values::shown(
        book,
        field,
        &format!(
            "(SELECT NULLIF(f.value, '') FROM item_fields f
               WHERE f.book_id = {book}.id AND f.field = '{field}' AND f.source != '{USER}')"
        ),
    )
}

fn row_to_field(r: &sqlx::sqlite::SqliteRow) -> Result<ItemField> {
    Ok(ItemField {
        field: r.try_get("field")?,
        value: r.try_get("value")?,
        source: r.try_get("source")?,
        fetched_at: r.try_get("fetched_at")?,
    })
}

impl Storage {
    /// Sets one detail of an item: the user's is the reader's say, which the item shows over any
    /// provider's, and any other source's is that provider's. An empty value writes nothing:
    /// returns whether the value was written.
    pub async fn set_item_field(
        &self,
        book_id: i64,
        field: &str,
        value: &str,
        source: Source,
    ) -> Result<bool> {
        let mut conn = self.pool().acquire().await?;
        set_field_in(&mut conn, book_id, field, value, source).await
    }

    /// Clears one detail of an item as the reader's say: it shows none, whatever a provider
    /// gives, until the reader gives a value or gives the detail back. Written even where the
    /// item shows none here, so it orders against an edit made elsewhere that has not arrived.
    /// Returns whether the item showed the detail.
    pub async fn clear_item_field(&self, book_id: i64, field: &str) -> Result<bool> {
        let field = detail_name(field)?;
        let mut tx = begin::write(self.pool()).await?;
        let had = shown_in(&mut tx, book_id, field).await?.is_some();
        reader_values::say(&mut tx, book_id, field, Some("")).await?;
        tx.commit().await?;
        Ok(had)
    }

    /// Gives one detail of an item back to the providers: it shows what they give, if anything,
    /// until the reader gives a value or clears it again. Written even where the reader said
    /// nothing of it here, so it orders against an act made elsewhere that has not arrived.
    /// Returns whether the reader had a value or a clearing for it here.
    pub async fn reset_item_field(&self, book_id: i64, field: &str) -> Result<bool> {
        let field = detail_name(field)?;
        let mut tx = begin::write(self.pool()).await?;
        let had = reader_values::said(&mut tx, book_id, field)
            .await?
            .is_some();
        reader_values::say(&mut tx, book_id, field, None).await?;
        tx.commit().await?;
        Ok(had)
    }

    /// The detail an item shows under `field`, if any.
    pub async fn item_field(&self, book_id: i64, field: &str) -> Result<Option<ItemField>> {
        let mut conn = self.pool().acquire().await?;
        shown_in(&mut conn, book_id, field.trim()).await
    }

    /// An item's citation key, where it has one.
    pub async fn citation_key(&self, book_id: i64) -> Result<Option<String>> {
        Ok(self
            .item_field(book_id, crate::citekey::FIELD)
            .await?
            .map(|f| f.value))
    }

    /// The books in the library, not in Recently deleted, cited by `key`, ascending, compared
    /// without case: more than one where two devices each gave the key before they synced.
    pub async fn books_cited_as(&self, key: &str) -> Result<Vec<i64>> {
        let Some(key) = crate::citekey::normalise(key) else {
            return Ok(Vec::new());
        };
        Ok(sqlx::query_scalar(&format!(
            "SELECT d.book_id FROM ({SHOWN_DETAILS}) d
              WHERE d.field = 'citation-key' AND d.value = ? COLLATE NOCASE AND {}
              ORDER BY d.book_id",
            super::present_sql("d.book_id")
        ))
        .bind(key)
        .fetch_all(self.pool())
        .await?)
    }

    /// What every book in the library is cited by or would be: the key it holds, and what one
    /// is made from where it holds none. Books in Recently deleted are among them, marked, since
    /// they keep their place among the items wanting their key.
    pub async fn cite_key_seeds(&self) -> Result<Vec<crate::cite::KeySeed>> {
        let rows = sqlx::query(&format!(
            "SELECT b.id, b.title, b.authors, b.publish_year, b.created_at,
                    b.removed_at IS NOT NULL AS removed, {} AS stored
               FROM books b ORDER BY b.id",
            detail_sql("b", crate::citekey::FIELD)
        ))
        .fetch_all(self.pool())
        .await?;
        rows.iter()
            .map(|r| {
                let authors: String = r.try_get("authors")?;
                Ok(crate::cite::KeySeed {
                    book_id: r.try_get("id")?,
                    stored: r.try_get("stored")?,
                    authors: serde_json::from_str(&authors).unwrap_or_default(),
                    year: r.try_get("publish_year")?,
                    title: r.try_get("title")?,
                    created_at: r.try_get("created_at")?,
                    removed: r.try_get("removed")?,
                    gid: None,
                })
            })
            .collect()
    }

    /// [`Storage::item_fields`] of each of `ids`, read together.
    pub(crate) async fn item_fields_of(
        &self,
        ids: &[i64],
    ) -> Result<std::collections::HashMap<i64, Vec<ItemField>>> {
        let mut out: std::collections::HashMap<i64, Vec<ItemField>> =
            std::collections::HashMap::new();
        for chunk in ids.chunks(super::IDS_PER_QUERY) {
            let rows = sqlx::query(&format!(
                "SELECT book_id, field, value, source, fetched_at FROM ({SHOWN_DETAILS})
                  WHERE book_id IN (SELECT value FROM json_each(?))
                  ORDER BY book_id, field"
            ))
            .bind(serde_json::to_string(chunk)?)
            .fetch_all(self.pool())
            .await?;
            for r in &rows {
                out.entry(r.try_get("book_id")?)
                    .or_default()
                    .push(row_to_field(r)?);
            }
        }
        Ok(out)
    }

    /// Every detail an item shows, by field name.
    pub async fn item_fields(&self, book_id: i64) -> Result<Vec<ItemField>> {
        let rows = sqlx::query(&format!(
            "SELECT field, value, source, fetched_at FROM ({SHOWN_DETAILS})
              WHERE book_id = ? ORDER BY field"
        ))
        .bind(book_id)
        .fetch_all(self.pool())
        .await?;
        rows.iter().map(row_to_field).collect()
    }

    /// Records a provider's offer for an item, or keeps the one already recorded under the same
    /// provider and key, dismissed or not. Returns its id.
    pub async fn suggest_for_item(
        &self,
        book_id: i64,
        provider: &str,
        key: &str,
        record: &str,
    ) -> Result<i64> {
        if record.len() > MAX_SUGGESTION_LEN {
            return Err(EngineError::InvalidInput(format!(
                "a suggestion is at most {MAX_SUGGESTION_LEN} bytes"
            )));
        }
        let mut tx = begin::write(self.pool()).await?;
        sqlx::query(
            "INSERT INTO item_suggestions (book_id, provider, key, record, found_at)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (book_id, provider, key) DO NOTHING",
        )
        .bind(book_id)
        .bind(provider)
        .bind(key)
        .bind(record)
        .bind(now_unix())
        .execute(&mut *tx)
        .await?;
        let id = sqlx::query_scalar(
            "SELECT id FROM item_suggestions WHERE book_id = ? AND provider = ? AND key = ?",
        )
        .bind(book_id)
        .bind(provider)
        .bind(key)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// The offers for an item not dismissed, oldest first.
    pub async fn item_suggestions(&self, book_id: i64) -> Result<Vec<ItemSuggestion>> {
        let rows = sqlx::query(
            "SELECT id, book_id, provider, key, record, found_at FROM item_suggestions
              WHERE book_id = ? AND dismissed_at IS NULL ORDER BY found_at, id",
        )
        .bind(book_id)
        .fetch_all(self.pool())
        .await?;
        rows.iter()
            .map(|r| {
                Ok(ItemSuggestion {
                    id: r.try_get("id")?,
                    book_id: r.try_get("book_id")?,
                    provider: r.try_get("provider")?,
                    key: r.try_get("key")?,
                    record: r.try_get("record")?,
                    found_at: r.try_get("found_at")?,
                })
            })
            .collect()
    }

    /// One offer by its id, dismissed or not; `None` when there is none.
    pub async fn item_suggestion(&self, id: i64) -> Result<Option<ItemSuggestion>> {
        let row = sqlx::query(
            "SELECT id, book_id, provider, key, record, found_at FROM item_suggestions
              WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(self.pool())
        .await?;
        row.map(|r| {
            Ok(ItemSuggestion {
                id: r.try_get("id")?,
                book_id: r.try_get("book_id")?,
                provider: r.try_get("provider")?,
                key: r.try_get("key")?,
                record: r.try_get("record")?,
                found_at: r.try_get("found_at")?,
            })
        })
        .transpose()
    }

    /// Whether the offer stood and is now dismissed; it stays recorded, so the same offer made
    /// again stays dismissed.
    pub async fn dismiss_item_suggestion(&self, id: i64) -> Result<bool> {
        let done = sqlx::query(
            "UPDATE item_suggestions SET dismissed_at = ? WHERE id = ? AND dismissed_at IS NULL",
        )
        .bind(now_unix())
        .bind(id)
        .execute(self.pool())
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Forgets every standing offer, on any item, of the record `provider` gives under `key`:
    /// written, it is offered no longer. A dismissed one stays recorded.
    pub async fn drop_offers_of(&self, provider: &str, key: &str) -> Result<()> {
        sqlx::query(
            "DELETE FROM item_suggestions
              WHERE provider = ? AND key = ? AND dismissed_at IS NULL",
        )
        .bind(provider)
        .bind(key)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Whether there was such an offer.
    pub async fn delete_item_suggestion(&self, id: i64) -> Result<bool> {
        let done = sqlx::query("DELETE FROM item_suggestions WHERE id = ?")
            .bind(id)
            .execute(self.pool())
            .await?;
        Ok(done.rows_affected() > 0)
    }
}

/// The detail `book_id` shows under `field`, if any.
async fn shown_in(
    conn: &mut SqliteConnection,
    book_id: i64,
    field: &str,
) -> Result<Option<ItemField>> {
    let row = sqlx::query(&format!(
        "SELECT field, value, source, fetched_at FROM ({SHOWN_DETAILS})
          WHERE book_id = ? AND field = ?"
    ))
    .bind(book_id)
    .bind(field)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(row_to_field).transpose()
}

/// [`Storage::set_item_field`] on the caller's connection, so a transaction can hold it.
pub(super) async fn set_field_in(
    conn: &mut SqliteConnection,
    book_id: i64,
    field: &str,
    value: &str,
    source: Source,
) -> Result<bool> {
    let field = detail_name(field)?;
    if value.len() > MAX_FIELD_VALUE_LEN {
        return Err(EngineError::InvalidInput(format!(
            "a field value is at most {MAX_FIELD_VALUE_LEN} bytes"
        )));
    }
    if crate::citekey::is_near_field_name(field) {
        return Err(EngineError::InvalidInput(format!(
            "a citation key is the detail named {}",
            crate::citekey::FIELD
        )));
    }
    let key;
    let value = if field == crate::citekey::FIELD {
        key = crate::citekey::normalise(value).ok_or_else(|| {
            EngineError::InvalidInput(
                "a citation key is letters, digits and _, with : . + - / allowed inside it".into(),
            )
        })?;
        key.as_str()
    } else {
        value
    };
    let exists: Option<i64> = sqlx::query_scalar("SELECT 1 FROM books WHERE id = ?")
        .bind(book_id)
        .fetch_optional(&mut *conn)
        .await?;
    if exists.is_none() {
        return Err(EngineError::NotFound(format!("book id {book_id}")));
    }
    // An empty value is the user's clearing (`clear_item_field`).
    if value.is_empty() {
        return Ok(false);
    }
    if source == Source::User {
        reader_values::say(&mut *conn, book_id, field, Some(value)).await?;
        return Ok(true);
    }
    let done = sqlx::query(
        "INSERT INTO item_fields (book_id, field, value, source, fetched_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (book_id, field) DO UPDATE
            SET value = excluded.value, source = excluded.source,
                fetched_at = excluded.fetched_at",
    )
    .bind(book_id)
    .bind(field)
    .bind(value)
    .bind(source.as_str())
    .bind(now_unix())
    .execute(&mut *conn)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// A fold of `goes` into `stays`, keeping the details of `keep` (one of the two), moves the
/// identifiers, details, offers and folds of `goes`, before `goes` is deleted.
pub(super) async fn repoint_items(
    conn: &mut SqliteConnection,
    goes: i64,
    stays: i64,
    keep: i64,
) -> Result<()> {
    super::identifiers::repoint(&mut *conn, goes, stays).await?;
    super::removals::repoint_folds(&mut *conn, goes, stays).await?;
    repoint_fields(&mut *conn, goes, stays, keep).await?;
    reader_values::repoint(&mut *conn, goes, stays, keep).await?;
    repoint_suggestions(&mut *conn, goes, stays).await?;
    super::item_relations::repoint(&mut *conn, goes, stays).await?;
    super::identifiers::repoint_candidates(conn, goes, stays).await
}

/// A fold of `goes` into `stays`, keeping the providers' details of `keep` (one of the two):
/// each field either holds goes to `stays`, `keep`'s where both do. A row whose source is `user`
/// was the reader's before the reader's layer and counts as none.
async fn repoint_fields(
    conn: &mut SqliteConnection,
    goes: i64,
    stays: i64,
    keep: i64,
) -> Result<()> {
    sqlx::query(
        "DELETE FROM item_fields AS s
          WHERE s.book_id = ?1
            AND EXISTS (SELECT 1 FROM item_fields g
                         WHERE g.book_id = ?2 AND g.field = s.field
                           AND ((g.source != ?4 AND s.source = ?4)
                                OR (?2 = ?3 AND (g.source != ?4 OR s.source = ?4))))",
    )
    .bind(stays)
    .bind(goes)
    .bind(keep)
    .bind(USER)
    .execute(&mut *conn)
    .await?;
    sqlx::query("UPDATE OR IGNORE item_fields SET book_id = ? WHERE book_id = ?")
        .bind(stays)
        .bind(goes)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM item_fields WHERE book_id = ?")
        .bind(goes)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// A fold of `goes` into `stays` gives `stays` the offers `goes` had; an offer both have stays
/// as `stays` had it, dismissed where either book had it dismissed.
async fn repoint_suggestions(conn: &mut SqliteConnection, goes: i64, stays: i64) -> Result<()> {
    sqlx::query(
        "UPDATE item_suggestions AS s
            SET dismissed_at = (SELECT g.dismissed_at FROM item_suggestions g
                                 WHERE g.book_id = ?2 AND g.provider = s.provider
                                   AND g.key = s.key)
          WHERE s.book_id = ?1 AND s.dismissed_at IS NULL
            AND EXISTS (SELECT 1 FROM item_suggestions g
                         WHERE g.book_id = ?2 AND g.provider = s.provider AND g.key = s.key
                           AND g.dismissed_at IS NOT NULL)",
    )
    .bind(stays)
    .bind(goes)
    .execute(&mut *conn)
    .await?;
    sqlx::query("UPDATE OR IGNORE item_suggestions SET book_id = ? WHERE book_id = ?")
        .bind(stays)
        .bind(goes)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM item_suggestions WHERE book_id = ?")
        .bind(goes)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::book::Book;

    async fn book(s: &Storage) -> i64 {
        s.upsert_book(
            &Book {
                title: Some("Middlemarch".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap()
    }

    /// A citation key is stored as a citation reads it, refused when it could not be one key,
    /// and found without regard to case, among the books still in the library.
    #[tokio::test]
    async fn a_citation_key_is_checked_stored_and_found() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = book(&s).await;
        assert_eq!(s.citation_key(id).await.unwrap(), None);
        for near in [
            "Citation-Key",
            "CITATION-KEY",
            "citation_key",
            "citation key",
        ] {
            assert!(
                matches!(
                    s.set_item_field(id, near, "eliot1871", Source::User).await,
                    Err(EngineError::InvalidInput(_))
                ),
                "{near}"
            );
        }
        assert!(s.item_fields(id).await.unwrap().is_empty());
        for refused in ["eliot 1871", "eliot1871.", "{eliot}", ""] {
            assert!(matches!(
                s.set_item_field(id, crate::citekey::FIELD, refused, Source::User)
                    .await,
                Err(EngineError::InvalidInput(_))
            ));
        }
        assert_eq!(s.citation_key(id).await.unwrap(), None);
        s.set_item_field(id, " citation-key ", " @Eliot1871 ", Source::User)
            .await
            .unwrap();
        assert_eq!(
            s.citation_key(id).await.unwrap().as_deref(),
            Some("Eliot1871")
        );
        assert_eq!(s.books_cited_as("eliot1871").await.unwrap(), [id]);
        assert_eq!(s.books_cited_as("@ELIOT1871").await.unwrap(), [id]);
        assert!(s.books_cited_as("eliot187").await.unwrap().is_empty());
        assert!(s.books_cited_as("not a key").await.unwrap().is_empty());

        s.set_item_field(id, "volume", "eliot1871", Source::User)
            .await
            .unwrap();
        assert_eq!(s.books_cited_as("eliot1871").await.unwrap(), [id]);

        assert!(s.remove_book(id, 1).await.unwrap());
        assert!(s.books_cited_as("eliot1871").await.unwrap().is_empty());
    }

    /// A provider's value is the providers' layer and the reader's is shown over it, until the
    /// reader gives the field back.
    #[tokio::test]
    async fn a_provider_writes_its_own_value_and_the_readers_is_shown() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = book(&s).await;
        assert!(
            s.set_item_field(id, "volume", "1", Source::OpenLibrary)
                .await
                .unwrap()
        );
        assert!(
            s.set_item_field(id, "volume", "2", Source::GoogleBooks)
                .await
                .unwrap()
        );
        assert!(
            s.set_item_field(id, " volume ", "3", Source::User)
                .await
                .unwrap()
        );
        assert!(
            s.set_item_field(id, "volume", "4", Source::OpenLibrary)
                .await
                .unwrap()
        );
        let got = s.item_field(id, "volume").await.unwrap().unwrap();
        assert_eq!((got.value.as_str(), got.source.as_str()), ("3", "user"));
        assert!(s.reset_item_field(id, "volume").await.unwrap());
        let got = s.item_field(id, "volume").await.unwrap().unwrap();
        assert_eq!(
            (got.value.as_str(), got.source.as_str()),
            ("4", "openlibrary")
        );
        assert!(
            s.set_item_field(id, "volume", "3", Source::User)
                .await
                .unwrap()
        );
        assert!(
            s.set_item_field(id, "volume", "5", Source::User)
                .await
                .unwrap()
        );
        s.set_item_field(id, "container-title", "Blackwood's", Source::User)
            .await
            .unwrap();
        let all: Vec<String> = s
            .item_fields(id)
            .await
            .unwrap()
            .into_iter()
            .map(|f| format!("{}={}", f.field, f.value))
            .collect();
        assert_eq!(all, ["container-title=Blackwood's", "volume=5"]);
    }

    /// A detail or a kind cleared is gone whoever gave it, and stays gone as the user's: what a
    /// provider gives is kept but not shown, and the user gives one again or gives it back.
    #[tokio::test]
    async fn a_cleared_detail_or_kind_is_gone_until_the_user_gives_it_again_or_back() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = book(&s).await;
        s.set_item_field(id, "volume", "2", Source::User)
            .await
            .unwrap();
        s.set_item_field(id, "page", "98-118", Source::Crossref)
            .await
            .unwrap();
        assert!(s.clear_item_field(id, " volume ").await.unwrap());
        assert!(s.clear_item_field(id, "page").await.unwrap());
        assert!(!s.clear_item_field(id, "volume").await.unwrap());
        assert!(!s.clear_item_field(id, "issue").await.unwrap());
        assert!(s.item_fields(id).await.unwrap().is_empty());
        assert_eq!(s.item_field(id, "page").await.unwrap(), None);
        assert!(matches!(
            s.clear_item_field(id, " ").await,
            Err(EngineError::InvalidInput(_))
        ));
        for provider in [Source::Crossref, Source::OpenLibrary] {
            assert!(s.set_item_field(id, "page", "1-2", provider).await.unwrap());
        }
        assert!(
            !s.set_item_field(id, "page", "", Source::User)
                .await
                .unwrap()
        );
        assert!(s.item_fields(id).await.unwrap().is_empty());
        assert!(
            s.set_item_field(id, "page", "3-4", Source::User)
                .await
                .unwrap()
        );
        let got = s.item_field(id, "page").await.unwrap().unwrap();
        assert_eq!((got.value.as_str(), got.source.as_str()), ("3-4", "user"));

        let kind = |k: &str| Book {
            kind: Some(k.into()),
            ..Default::default()
        };
        let kind_of = async || {
            s.get_book(id)
                .await
                .unwrap()
                .unwrap()
                .shown_kind()
                .map(str::to_string)
        };
        s.enrich_book(id, &kind("book"), Some(Source::OpenLibrary))
            .await
            .unwrap();
        assert!(s.clear_item_kind(id).await.unwrap());
        assert!(!s.clear_item_kind(id).await.unwrap());
        assert_eq!(kind_of().await, None);
        assert_eq!(
            s.field_source(id, "kind").await.unwrap().as_deref(),
            Some("user")
        );
        s.enrich_book(id, &kind("article"), Some(Source::Crossref))
            .await
            .unwrap();
        s.fill_book(id, &kind("book"), Some(Source::Epub))
            .await
            .unwrap();
        assert_eq!(kind_of().await, None);
        s.enrich_book(id, &kind("essay"), Some(Source::User))
            .await
            .unwrap();
        assert_eq!(kind_of().await.as_deref(), Some("essay"));

        assert!(s.reset_item_kind(id).await.unwrap());
        assert_eq!(kind_of().await.as_deref(), Some("article"));
        assert_eq!(
            s.field_source(id, "kind").await.unwrap().as_deref(),
            Some("crossref")
        );
        assert!(s.reset_item_field(id, "page").await.unwrap());
        let got = s.item_field(id, "page").await.unwrap().unwrap();
        assert_eq!(
            (got.value.as_str(), got.source.as_str()),
            ("1-2", "openlibrary")
        );
    }

    /// A detail or a kind the reader gave before the reader's layer, written over the providers'
    /// values as it was then and back-filled into the layer: given back, it shows no value of
    /// the reader's, and the next value a provider gives, however it is written.
    #[tokio::test]
    async fn a_value_given_before_the_readers_layer_shows_the_providers_once_given_back() {
        for fill in [false, true] {
            let s = Storage::connect("sqlite::memory:").await.unwrap();
            let id = book(&s).await;
            for sql in [
                "INSERT INTO item_fields (book_id, field, value, source, fetched_at)
                 VALUES (?1, 'volume', '2', 'user', 100)",
                "UPDATE books SET kind = 'essay' WHERE id = ?1",
                "INSERT INTO field_provenance (book_id, field, source, fetched_at)
                 VALUES (?1, 'kind', 'user', 100)",
                "INSERT INTO item_reader_values (book_id, field, value, set_at)
                 VALUES (?1, 'volume', '2', 100000), (?1, 'kind', 'essay', 100000)",
            ] {
                sqlx::query(sql).bind(id).execute(s.pool()).await.unwrap();
            }
            let shown = async || {
                let book = s.get_book(id).await.unwrap().unwrap();
                let volume = s.item_field(id, "volume").await.unwrap();
                (
                    book.shown_kind().map(str::to_string),
                    volume.map(|f| (f.value, f.source)),
                )
            };
            assert_eq!(
                shown().await,
                (Some("essay".into()), Some(("2".into(), "user".into())))
            );
            assert!(s.reset_item_kind(id).await.unwrap());
            assert!(s.reset_item_field(id, "volume").await.unwrap());
            assert_eq!(shown().await, (None, None), "fill: {fill}");
            assert_eq!(s.field_source(id, "kind").await.unwrap(), None);

            let paper = Book {
                kind: Some("paper".into()),
                ..Default::default()
            };
            if fill {
                s.fill_book(id, &paper, Some(Source::Crossref))
                    .await
                    .unwrap();
            } else {
                s.enrich_book(id, &paper, Some(Source::Crossref))
                    .await
                    .unwrap();
            }
            s.set_item_field(id, "volume", "3", Source::Crossref)
                .await
                .unwrap();
            assert_eq!(
                shown().await,
                (Some("paper".into()), Some(("3".into(), "crossref".into()))),
                "fill: {fill}"
            );
            assert_eq!(
                s.field_source(id, "kind").await.unwrap().as_deref(),
                Some("crossref")
            );
        }
    }

    /// What an export reads holds no detail the reader cleared, so a cleared key is no key held.
    #[tokio::test]
    async fn what_an_export_reads_holds_no_cleared_detail() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = book(&s).await;
        for (field, value, source) in [
            ("volume", "2", Source::User),
            ("page", "98-118", Source::Crossref),
            (crate::citekey::FIELD, "eliot1871", Source::User),
        ] {
            s.set_item_field(id, field, value, source).await.unwrap();
        }
        assert!(s.clear_item_field(id, "volume").await.unwrap());
        assert!(s.clear_item_field(id, crate::citekey::FIELD).await.unwrap());
        let read = s.item_fields_of(&[id]).await.unwrap();
        let fields: Vec<&str> = read[&id].iter().map(|f| f.field.as_str()).collect();
        assert_eq!(fields, ["page"]);
        let seeds = s.cite_key_seeds().await.unwrap();
        assert_eq!(seeds.len(), 1);
        assert_eq!(seeds[0].stored, None);
    }

    /// Two books made one keep a kind the reader cleared on the book whose claim wins, though
    /// the other has one: `dst`'s in a manual fold, and the reader's over a provider's in a
    /// join.
    #[tokio::test]
    async fn a_fold_keeps_a_kind_the_reader_cleared() {
        use super::super::books::{Fold, fold_books};
        for (how, cleared_dst) in [
            (Fold::Manual, true),
            (Fold::Join, true),
            (Fold::Join, false),
        ] {
            let s = Storage::connect("sqlite::memory:").await.unwrap();
            let mut ids = Vec::new();
            for title in ["Middlemarch", "Middlemarch: A Study of Provincial Life"] {
                let id = s
                    .upsert_book(
                        &Book {
                            title: Some(title.into()),
                            ..Default::default()
                        },
                        None,
                    )
                    .await
                    .unwrap();
                let book = Book {
                    kind: Some("book".into()),
                    ..Default::default()
                };
                s.fill_book(id, &book, Some(Source::Epub)).await.unwrap();
                ids.push(id);
            }
            let (src, dst) = (ids[0], ids[1]);
            assert!(
                s.clear_item_kind(if cleared_dst { dst } else { src })
                    .await
                    .unwrap()
            );
            let mut conn = s.pool().acquire().await.unwrap();
            let stays = fold_books(&mut conn, src, dst, how)
                .await
                .unwrap()
                .unwrap()
                .remains;
            drop(conn);
            let case = format!("{how:?}, cleared on dst: {cleared_dst}");
            let kept = s.get_book(stays).await.unwrap().unwrap();
            assert_eq!(kept.shown_kind(), None, "{case}");
            assert_eq!(
                kept.kind.as_deref(),
                Some("book"),
                "{case}: the providers' kept"
            );
            assert_eq!(
                s.field_source(stays, "kind").await.unwrap().as_deref(),
                Some("user"),
                "{case}"
            );
        }
    }

    /// Two books made one keep a detail's providers' value over a row the reader wrote before
    /// the reader's layer, which nothing reading the providers' values sees; between two
    /// providers' values, the kept book's.
    #[tokio::test]
    async fn a_fold_keeps_a_providers_detail_over_a_readers_from_before_the_layer() {
        for keep_goes in [false, true] {
            let s = Storage::connect("sqlite::memory:").await.unwrap();
            let stays = book(&s).await;
            let goes = s
                .upsert_book(
                    &Book {
                        title: Some("Middlemarch (2)".into()),
                        ..Default::default()
                    },
                    None,
                )
                .await
                .unwrap();
            for (id, field, value, source) in [
                (stays, "volume", "2", "user"),
                (goes, "volume", "3", "crossref"),
                (stays, "page", "9", "crossref"),
                (goes, "page", "8", "user"),
                (stays, "issue", "4", "crossref"),
                (goes, "issue", "5", "openlibrary"),
            ] {
                sqlx::query(
                    "INSERT INTO item_fields (book_id, field, value, source, fetched_at)
                     VALUES (?, ?, ?, ?, 100)",
                )
                .bind(id)
                .bind(field)
                .bind(value)
                .bind(source)
                .execute(s.pool())
                .await
                .unwrap();
            }
            let keep = if keep_goes { goes } else { stays };
            let mut conn = s.pool().acquire().await.unwrap();
            repoint_fields(&mut conn, goes, stays, keep).await.unwrap();
            drop(conn);
            let issue = if keep_goes {
                "5 openlibrary"
            } else {
                "4 crossref"
            };
            let got: Vec<String> = s
                .item_fields(stays)
                .await
                .unwrap()
                .into_iter()
                .map(|f| format!("{}={} {}", f.field, f.value, f.source))
                .collect();
            assert_eq!(
                got,
                [
                    format!("issue={issue}"),
                    "page=9 crossref".into(),
                    "volume=3 crossref".into()
                ],
                "keep goes: {keep_goes}"
            );
        }
    }

    #[tokio::test]
    async fn a_field_with_no_name_a_long_value_or_no_book_is_refused() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = book(&s).await;
        for (field, value) in [
            ("", "x".to_string()),
            ("  ", "x".to_string()),
            (&*"f".repeat(MAX_FIELD_NAME_LEN + 1), "x".to_string()),
            ("page", "9".repeat(MAX_FIELD_VALUE_LEN + 1)),
        ] {
            assert!(matches!(
                s.set_item_field(id, field, &value, Source::User).await,
                Err(EngineError::InvalidInput(_))
            ));
        }
        assert!(matches!(
            s.set_item_field(id + 1, "page", "1", Source::User).await,
            Err(EngineError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn an_offer_is_kept_once_listed_until_dismissed_and_deleted() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let id = book(&s).await;
        let first = s
            .suggest_for_item(id, "crossref", "10.5555/x", "{\"a\":1}")
            .await
            .unwrap();
        let again = s
            .suggest_for_item(id, "crossref", "10.5555/x", "{\"a\":2}")
            .await
            .unwrap();
        assert_eq!(first, again);
        let listed = s.item_suggestions(id).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].record, "{\"a\":1}");
        assert!(s.dismiss_item_suggestion(first).await.unwrap());
        assert!(!s.dismiss_item_suggestion(first).await.unwrap());
        assert!(s.item_suggestions(id).await.unwrap().is_empty());
        assert_eq!(
            s.suggest_for_item(id, "crossref", "10.5555/x", "{}")
                .await
                .unwrap(),
            first
        );
        assert!(
            s.item_suggestions(id).await.unwrap().is_empty(),
            "stays dismissed"
        );
        assert!(s.delete_item_suggestion(first).await.unwrap());
        assert!(!s.delete_item_suggestion(first).await.unwrap());
    }
}
