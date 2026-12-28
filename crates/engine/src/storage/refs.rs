//! Permanent references as stored: made on first ask, resolved by any device that holds them.

use sqlx::SqliteConnection;

use super::{Storage, now_unix};
use crate::error::{EngineError, Result};
use crate::refs::{Ref, RefKind};

/// The smallest of the references made for `id` itself, the one every device shows. One it holds
/// from a row folded into it is left out: that row may have been folded elsewhere too.
pub(crate) async fn ref_in(
    conn: &mut SqliteConnection,
    kind: RefKind,
    id: i64,
) -> Result<Option<Ref>> {
    let text: Option<String> = sqlx::query_scalar(&format!(
        "SELECT ref FROM {} r WHERE {} = ? {OWN} ORDER BY ref LIMIT 1",
        kind.table(),
        kind.owner_column()
    ))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(text.as_deref().and_then(Ref::parse))
}

/// Keeps the references a row holds that no fold has recorded as another row's name.
const OWN: &str = "AND NOT EXISTS (SELECT 1 FROM folded_refs f WHERE f.ref = r.ref)";

/// The row's sync id where sync has given it one, so that two devices making a reference for
/// one synced row make the same one; random otherwise.
async fn minted(conn: &mut SqliteConnection, kind: RefKind, id: i64) -> Result<Ref> {
    match crate::sync::ids::gid_of(&mut *conn, kind.owner_table(), id).await {
        Ok(Some(gid)) => return Ok(Ref(gid.0)),
        Ok(None) => {}
        // A reference stands without the sync id; a random one is as good.
        Err(error) => tracing::debug!(%error, "no sync id for a new reference"),
    }
    Ref::random()
}

async fn exists(conn: &mut SqliteConnection, kind: RefKind, id: i64) -> Result<bool> {
    let found: Option<i64> = sqlx::query_scalar(&format!(
        "SELECT 1 FROM {} WHERE id = ?",
        kind.owner_table()
    ))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(found.is_some())
}

/// Moves the references of `goes` to `stays`, as a fold of the two must before `goes` is
/// removed, and records every name `goes` has as folded into `stays`: each reference it holds
/// and each sync id of its group. A device may have named `goes` by any of them, and a move here
/// loses to another device's removal of `stays`.
pub(crate) async fn move_refs(
    conn: &mut SqliteConnection,
    kind: RefKind,
    goes: i64,
    stays: i64,
) -> Result<()> {
    let names = names_of(conn, kind, goes).await?;
    sqlx::query(&format!(
        "UPDATE {table} SET {owner} = ?1 WHERE {owner} = ?2",
        table = kind.table(),
        owner = kind.owner_column()
    ))
    .bind(stays)
    .bind(goes)
    .execute(&mut *conn)
    .await?;
    if names.is_empty() {
        return Ok(());
    }
    let into = into_ref(conn, kind, stays, &names).await?;
    for name in names.iter().filter(|n| **n != into) {
        sqlx::query(
            "INSERT OR IGNORE INTO folded_refs (ref, into_ref, created_at) VALUES (?, ?, ?)",
        )
        .bind(name)
        .bind(&into)
        .bind(now_unix())
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

async fn names_of(conn: &mut SqliteConnection, kind: RefKind, id: i64) -> Result<Vec<String>> {
    let mut names: Vec<String> = sqlx::query_scalar(&format!(
        "SELECT ref FROM {} WHERE {} = ?",
        kind.table(),
        kind.owner_column()
    ))
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    // Boxed: inlined, its future deepens every caller's past the compiler's limit.
    for gid in Box::pin(crate::sync::ids::gids_of(conn, kind.owner_table(), id)).await? {
        names.push(Ref(gid.0).to_string());
    }
    names.sort();
    names.dedup();
    Ok(names)
}

/// The reference a fold into `stays` points at: its own sync id, held as its reference, so the
/// chain ends at a row here and goes on wherever another device folds `stays` in turn. A row
/// without one is known nowhere else, and a reference it holds will do.
async fn into_ref(
    conn: &mut SqliteConnection,
    kind: RefKind,
    stays: i64,
    names: &[String],
) -> Result<String> {
    if let Some(gid) = crate::sync::ids::gid_of(&mut *conn, kind.owner_table(), stays).await? {
        let own = Ref(gid.0).to_string();
        sqlx::query(&format!(
            "INSERT OR IGNORE INTO {} (ref, {}, created_at) VALUES (?, ?, ?)",
            kind.table(),
            kind.owner_column()
        ))
        .bind(&own)
        .bind(stays)
        .bind(now_unix())
        .execute(&mut *conn)
        .await?;
        if held_by(conn, kind, &own).await? == Some(stays) {
            return Ok(own);
        }
    }
    let held: Vec<String> = sqlx::query_scalar(&format!(
        "SELECT ref FROM {} r WHERE {} = ? {OWN} ORDER BY ref",
        kind.table(),
        kind.owner_column()
    ))
    .bind(stays)
    .fetch_all(&mut *conn)
    .await?;
    match held.into_iter().find(|r| !names.contains(r)) {
        Some(r) => Ok(r),
        None => Ok(made_in(conn, kind, stays).await?.to_string()),
    }
}

async fn held_by(conn: &mut SqliteConnection, kind: RefKind, r: &str) -> Result<Option<i64>> {
    Ok(sqlx::query_scalar(&format!(
        "SELECT {} FROM {} WHERE ref = ?",
        kind.owner_column(),
        kind.table()
    ))
    .bind(r)
    .fetch_optional(&mut *conn)
    .await?)
}

/// Stores a new reference for `id`; a sync id a folded row's reference holds is not this one's.
async fn made_in(conn: &mut SqliteConnection, kind: RefKind, id: i64) -> Result<Ref> {
    let mut made = minted(&mut *conn, kind, id).await?;
    let insert = format!(
        "INSERT OR IGNORE INTO {} (ref, {}, created_at) VALUES (?, ?, ?)",
        kind.table(),
        kind.owner_column()
    );
    for _ in 0..3 {
        let stored = sqlx::query(&insert)
            .bind(made.to_string())
            .bind(id)
            .bind(now_unix())
            .execute(&mut *conn)
            .await?
            .rows_affected();
        if stored == 1 {
            return Ok(made);
        }
        made = Ref::random()?;
    }
    Err(EngineError::Other(
        "no reference could be made: every one tried is taken".into(),
    ))
}

/// The row of `kind` that the reference bound at `param` names, as a subquery: the owner of the
/// nearest reference a row holds along the folds from it, the smallest of equally near ones, so
/// every device holding the same folds and rows names the same row.
pub(crate) fn naming_sql(kind: RefKind, param: &str) -> String {
    format!(
        "(WITH RECURSIVE chain(ref, n) AS
           (SELECT {param}, 0
            UNION SELECT f.into_ref, c.n + 1 FROM folded_refs f JOIN chain c ON f.ref = c.ref
             WHERE c.n < {MAX_FOLDS})
          SELECT r.{owner} FROM chain c CROSS JOIN {table} r ON r.ref = c.ref
           ORDER BY c.n, c.ref LIMIT 1)",
        owner = kind.owner_column(),
        table = kind.table(),
    )
}

/// The folds followed from one reference, either way; past this many, a chain is a cycle.
pub(crate) const MAX_FOLDS: u32 = 64;

/// [`naming_sql`] for the reference in a column, read once per row: one a row holds, as nearly
/// all are, is answered without following any fold.
pub(crate) fn named_sql(kind: RefKind, column: &str) -> String {
    format!(
        "COALESCE((SELECT r.{owner} FROM {table} r WHERE r.ref = {column}), {naming})",
        owner = kind.owner_column(),
        table = kind.table(),
        naming = naming_sql(kind, column),
    )
}

impl Storage {
    /// The reference shown for a row, or `None` when nothing has asked for one yet.
    pub async fn ref_of(&self, kind: RefKind, id: i64) -> Result<Option<Ref>> {
        let mut conn = self.pool().acquire().await?;
        ref_in(&mut conn, kind, id).await
    }

    /// The reference shown for a row, made now if it has none. `NotFound` for no such row.
    pub async fn ensure_ref(&self, kind: RefKind, id: i64) -> Result<Ref> {
        let mut tx = super::begin::write(self.pool()).await?;
        if !exists(&mut tx, kind, id).await? {
            return Err(EngineError::NotFound(format!("{kind} id {id}")));
        }
        if let Some(r) = ref_in(&mut tx, kind, id).await? {
            return Ok(r);
        }
        let made = made_in(&mut tx, kind, id).await?;
        tx.commit().await?;
        Ok(made)
    }

    /// The row a reference names, of `kind` where the caller knows it, else of any kind.
    pub async fn resolve_ref(
        &self,
        kind: Option<RefKind>,
        reference: Ref,
    ) -> Result<Option<(RefKind, i64)>> {
        let mut conn = self.pool().acquire().await?;
        let text = reference.to_string();
        for k in RefKind::ALL {
            if kind.is_some_and(|wanted| wanted != k) {
                continue;
            }
            let id: Option<i64> = sqlx::query_scalar(&format!("SELECT {}", naming_sql(k, "?1")))
                .bind(&text)
                .fetch_one(&mut *conn)
                .await?;
            if let Some(id) = id {
                return Ok(Some((k, id)));
            }
        }
        Ok(None)
    }
}

/// A passage's columns, before its item and reference are attached.
pub(crate) struct StoredPassage {
    pub id: i64,
    pub book_id: i64,
    pub text: String,
    pub page: Option<i64>,
    pub chapter: Option<String>,
    pub colour: Option<String>,
    pub origin: String,
    pub annotation: Option<String>,
    pub origin_note: Option<String>,
    pub marked_at: i64,
    pub pos_kind: Option<String>,
    pub pos0: Option<String>,
    pub pos1: Option<String>,
    pub page_label: Option<String>,
    pub mark: Option<String>,
}

impl Storage {
    pub(crate) async fn stored_passage(&self, id: i64) -> Result<Option<StoredPassage>> {
        let sql = format!(
            "SELECT h.id, h.book_id, h.text, h.page, h.chapter, h.color, {} AS origin, \
                    h.annotation, h.origin_note, {} AS marked_at, h.pos_kind, h.pos0, h.pos1, \
                    h.page_label, h.mark \
               FROM highlights h WHERE h.id = ?",
            crate::query::origin_sql("h"),
            crate::query::marked_sql("h"),
        );
        let row = sqlx::query(&sql)
            .bind(id)
            .fetch_optional(self.pool())
            .await?;
        let Some(r) = row else { return Ok(None) };
        use sqlx::Row as _;
        Ok(Some(StoredPassage {
            id: r.try_get("id")?,
            book_id: r.try_get("book_id")?,
            text: r.try_get("text")?,
            page: r.try_get("page")?,
            chapter: r.try_get("chapter")?,
            colour: r.try_get("color")?,
            origin: r.try_get("origin")?,
            annotation: r.try_get("annotation")?,
            origin_note: r.try_get("origin_note")?,
            marked_at: r.try_get("marked_at")?,
            pos_kind: r.try_get("pos_kind")?,
            pos0: r.try_get("pos0")?,
            pos1: r.try_get("pos1")?,
            page_label: r.try_get("page_label")?,
            mark: r.try_get("mark")?,
        }))
    }

    /// Whether a row of `kind` with this id is here.
    pub(crate) async fn ref_owner_exists(&self, kind: RefKind, id: i64) -> Result<bool> {
        let mut conn = self.pool().acquire().await?;
        exists(&mut conn, kind, id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::book::Book;
    use crate::storage::NewHighlight;

    const PASSAGE: &str = "Who can quit young lives after being long in company with them?";

    fn passage() -> NewHighlight {
        NewHighlight {
            text: PASSAGE.into(),
            chapter: None,
            page: Some(838),
            pos0: Some("/body/DocFragment[80]/body/p[3]/text().0".into()),
            pos1: None,
            ko_datetime: Some("2024-10-04 21:14:08".into()),
            ko_datetime_updated: None,
            color: None,
            note: None,
            source: "koreader".into(),
        }
    }

    async fn library() -> (Storage, i64) {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let book = s
            .upsert_book(
                &Book {
                    title: Some("Middlemarch".into()),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        (s, book)
    }

    #[tokio::test]
    async fn a_reference_is_made_once_and_named_by_text_or_not_at_all() {
        let (s, book) = library().await;
        let h = s.insert_highlight(book, &passage()).await.unwrap().unwrap();
        assert_eq!(s.ref_of(RefKind::Passage, h).await.unwrap(), None);
        let r = s.ensure_ref(RefKind::Passage, h).await.unwrap();
        assert_eq!(s.ensure_ref(RefKind::Passage, h).await.unwrap(), r);
        assert_eq!(s.ref_of(RefKind::Passage, h).await.unwrap(), Some(r));
        assert_eq!(
            s.resolve_ref(None, r).await.unwrap(),
            Some((RefKind::Passage, h))
        );
        assert_eq!(s.resolve_ref(Some(RefKind::Item), r).await.unwrap(), None);
        assert!(matches!(
            s.ensure_ref(RefKind::Note, 4_242).await,
            Err(EngineError::NotFound(_))
        ));
    }

    /// A row's references go with it when it is removed: none is left naming nothing.
    #[tokio::test]
    async fn a_removed_passage_takes_its_references_with_it() {
        let (s, book) = library().await;
        let h = s.insert_highlight(book, &passage()).await.unwrap().unwrap();
        let r = s.ensure_ref(RefKind::Passage, h).await.unwrap();
        sqlx::query("DELETE FROM highlights WHERE id = ?")
            .bind(h)
            .execute(s.pool())
            .await
            .unwrap();
        assert_eq!(s.resolve_ref(None, r).await.unwrap(), None);
    }

    /// A reference to a row folded away names what the reference it was folded into names; a
    /// chain that comes back on itself names nothing.
    #[tokio::test]
    async fn a_folded_reference_names_what_its_fold_names() {
        let (s, book) = library().await;
        let r = s.ensure_ref(RefKind::Item, book).await.unwrap();
        let (gone, x, y) = (Ref([1; 16]), Ref([2; 16]), Ref([3; 16]));
        sqlx::query(
            "INSERT INTO folded_refs (ref, into_ref, created_at)
             VALUES (?1, ?2, 0), (?3, ?4, 0), (?4, ?3, 0)",
        )
        .bind(gone.to_string())
        .bind(r.to_string())
        .bind(x.to_string())
        .bind(y.to_string())
        .execute(s.pool())
        .await
        .unwrap();
        assert_eq!(
            s.resolve_ref(None, gone).await.unwrap(),
            Some((RefKind::Item, book))
        );
        assert_eq!(s.resolve_ref(None, x).await.unwrap(), None);
    }

    /// A row on the earlier identity formula that hashes as another row of its book now is folded
    /// into it when the library opens; its references name the row kept.
    #[tokio::test]
    async fn a_highlight_folded_by_the_rehash_hands_its_references_to_the_one_kept() {
        let (s, book) = library().await;
        let kept = s.insert_highlight(book, &passage()).await.unwrap().unwrap();
        let twin: i64 = sqlx::query_scalar(
            "INSERT INTO highlights (book_id, text, page, pos0, ko_datetime, source, origin,
                                     identity_hash, created_at)
             SELECT book_id, text, page, pos0, ko_datetime, source, origin, printf('%064x', 1), 1
               FROM highlights WHERE id = ? RETURNING id",
        )
        .bind(kept)
        .fetch_one(s.pool())
        .await
        .unwrap();
        let refs = [
            s.ensure_ref(RefKind::Passage, kept).await.unwrap(),
            s.ensure_ref(RefKind::Passage, twin).await.unwrap(),
        ];
        let mut conn = s.pool().acquire().await.unwrap();
        let touched = crate::storage::highlights::rehash_old_identities(&mut conn, 500)
            .await
            .unwrap();
        assert_eq!(touched, 1);
        drop(conn);
        for r in refs {
            assert_eq!(
                s.resolve_ref(Some(RefKind::Passage), r).await.unwrap(),
                Some((RefKind::Passage, kept))
            );
        }
    }
}
