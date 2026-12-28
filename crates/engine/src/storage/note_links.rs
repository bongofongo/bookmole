//! The link index: every link and block id read from a note's body, and what each link names.
//!
//! A link by title stores the note it names in `to_note`, found when the link is written and,
//! for a title no note has yet, when a note with that title is written (see [`write_links`]).
//! A link by reference stores the reference only and is resolved when read, through the
//! reference tables: a reference that arrives later, or moves to another row when two are
//! folded, is followed without reading any body again.

use std::ops::Range;

use sqlx::{Row, SqliteConnection};

use super::Storage;
use super::notes::{NOTE_COLUMNS, Titles, qualified, row_to_note};
use super::refs::{MAX_FOLDS, named_sql, naming_sql};
use crate::error::{EngineError, Result};
use crate::links::{LinkForm, LinkRef, Scan, scan};
use crate::refs::{Fragment, RefKind};
use crate::storage::NoteRecord;

/// One link as indexed, and what it reaches in this library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyLink {
    /// The note it is written in.
    pub from_note: i64,
    /// Its place among that note's links, from 0, in body order.
    pub ordinal: i64,
    pub form: LinkForm,
    /// The title a wikilink names.
    pub title: Option<String>,
    /// What a URI names, or the passage of `[[Title#^p-<ref>]]` and
    /// `bookmole://note/<note>#^p-<ref>`.
    pub target: Option<LinkRef>,
    /// For `bookmole://note/<note>#^p-<ref>`, the note's reference as written.
    pub note_ref: Option<String>,
    pub fragment: Option<Fragment>,
    /// Bytes of the link in its note's body; `None` only for a link indexed before spans were.
    pub span: Option<Range<usize>>,
    /// The note it reaches: by title, by a note reference (`target` or `note_ref`), or its own
    /// note for `[[#Heading]]`.
    /// `to_note` holds it but for a reference, which is resolved when read.
    pub note_id: Option<i64>,
    /// What it names, resolved here: the note for a link by title, or what its reference names.
    /// `None` is unresolved: no such note or reference here (yet).
    pub resolved: Option<(RefKind, i64)>,
    /// Where the block a `#^id` fragment names sits in the body of the note it reaches.
    pub block_span: Option<Range<usize>>,
}

/// A link that reaches something, and the note it is written in.
#[derive(Debug, Clone)]
pub struct Backlink {
    pub note: NoteRecord,
    pub link: BodyLink,
}

/// The columns [`decode`] reads, `l` being `note_links`; `by_ref` resolves the reference.
fn link_columns() -> String {
    let by_kind: String = RefKind::ALL
        .into_iter()
        .map(|k| format!(" WHEN '{k}' THEN {}", named_sql(k, "l.target_ref")))
        .collect();
    format!(
        "l.from_note AS from_note, l.ordinal AS ordinal, l.form AS form,
       l.target_title AS target_title, l.to_note AS to_note, l.target_kind AS target_kind,
       l.target_ref AS target_ref, l.note_ref AS note_ref, l.fragment_kind AS fragment_kind,
       l.fragment AS fragment,
       l.span_start AS span_start, l.span_end AS span_end,
       CASE l.target_kind{by_kind} END AS by_ref,
       {by_note} AS by_note_ref",
        by_note = named_sql(RefKind::Note, "l.note_ref"),
    )
}

fn span(start: Option<i64>, end: Option<i64>) -> Option<Range<usize>> {
    let (start, end) = (usize::try_from(start?).ok()?, usize::try_from(end?).ok()?);
    (start <= end).then_some(start..end)
}

fn decode(r: &sqlx::sqlite::SqliteRow) -> Result<BodyLink> {
    let from_note: i64 = r.try_get("from_note")?;
    let form = LinkForm::from_stored(&r.try_get::<String, _>("form")?);
    let title: Option<String> = r.try_get("target_title")?;
    let to_note: Option<i64> = r.try_get("to_note")?;
    let target = match (
        r.try_get::<Option<String>, _>("target_kind")?,
        r.try_get::<Option<String>, _>("target_ref")?,
    ) {
        (Some(kind), Some(reference)) => Some(LinkRef { kind, reference }),
        _ => None,
    };
    let fragment = match (
        r.try_get::<Option<String>, _>("fragment_kind")?.as_deref(),
        r.try_get::<Option<String>, _>("fragment")?,
    ) {
        (Some("heading"), Some(f)) => Some(Fragment::Heading(f)),
        (Some("block"), Some(f)) => Some(Fragment::Block(f)),
        _ => None,
    };
    let by_ref: Option<i64> = r.try_get("by_ref")?;
    let kind = target.as_ref().and_then(|t| t.kind.parse::<RefKind>().ok());
    let by_note_ref: Option<i64> = r.try_get("by_note_ref")?;
    let note_id = match (to_note, kind) {
        (Some(id), _) => Some(id),
        (None, Some(RefKind::Note)) => by_ref,
        (None, _) => by_note_ref,
    };
    let resolved = match (&target, kind, by_ref) {
        (Some(_), Some(kind), Some(id)) => Some((kind, id)),
        (Some(_), _, _) => None,
        (None, _, _) => to_note.map(|id| (RefKind::Note, id)),
    };
    Ok(BodyLink {
        from_note,
        ordinal: r.try_get("ordinal")?,
        form,
        title,
        target,
        note_ref: r.try_get("note_ref")?,
        fragment,
        span: span(r.try_get("span_start")?, r.try_get("span_end")?),
        note_id,
        resolved,
        block_span: None,
    })
}

/// Fills in where each block fragment's block sits in the note the link reaches.
async fn with_blocks(conn: &mut SqliteConnection, links: &mut [BodyLink]) -> Result<()> {
    for link in links {
        let (Some(Fragment::Block(block)), Some(note)) = (&link.fragment, link.note_id) else {
            continue;
        };
        let found: Option<(i64, i64)> = sqlx::query_as(
            "SELECT span_start, span_end FROM note_blocks WHERE note_id = ? AND block = ?",
        )
        .bind(note)
        .bind(block)
        .fetch_optional(&mut *conn)
        .await?;
        link.block_span = found.and_then(|(s, e)| span(Some(s), Some(e)));
    }
    Ok(())
}

/// Replaces the links and block ids of note `note_id` with those read from `body`, then gives
/// every link by title still waiting for a note called `title` this note. The only writer of
/// `note_links` and `note_blocks` but for deleting them.
pub(super) async fn write_links(
    tx: &mut SqliteConnection,
    note_id: i64,
    title: &str,
    body: &str,
    titles: &mut Titles,
) -> Result<()> {
    put_scan(tx, note_id, &scan(body), titles).await?;
    sqlx::query(
        "UPDATE note_links SET to_note = ? WHERE to_note IS NULL AND target_title = ? COLLATE NOCASE",
    )
    .bind(note_id)
    .bind(title)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

async fn put_scan(
    tx: &mut SqliteConnection,
    note_id: i64,
    scanned: &Scan,
    titles: &mut Titles,
) -> Result<()> {
    unlink(tx, note_id).await?;
    for (ordinal, link) in scanned.links.iter().enumerate() {
        let to_note = match &link.title {
            Some(t) => titles.resolve(tx, t).await?,
            None if link.here => Some(note_id),
            None => None,
        };
        let (fragment_kind, fragment) = match &link.fragment {
            Some(Fragment::Heading(h)) => (Some("heading"), Some(h.as_str())),
            Some(Fragment::Block(b)) => (Some("block"), Some(b.as_str())),
            None => (None, None),
        };
        sqlx::query(
            "INSERT INTO note_links (from_note, ordinal, form, target_title, to_note, target_kind,
                                     target_ref, note_ref, fragment_kind, fragment, span_start,
                                     span_end)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(note_id)
        .bind(ordinal as i64)
        .bind(link.form.as_str())
        .bind(link.title.as_deref())
        .bind(to_note)
        .bind(link.target.as_ref().map(|t| t.kind.as_str()))
        .bind(link.target.as_ref().map(|t| t.reference.as_str()))
        .bind(link.note_ref.as_ref().map(ToString::to_string))
        .bind(fragment_kind)
        .bind(fragment)
        .bind(link.span.start as i64)
        .bind(link.span.end as i64)
        .execute(&mut *tx)
        .await?;
    }
    for block in &scanned.blocks {
        // The first of two blocks with one id is the one a link reaches.
        sqlx::query(
            "INSERT OR IGNORE INTO note_blocks (note_id, block, span_start, span_end)
             VALUES (?, ?, ?, ?)",
        )
        .bind(note_id)
        .bind(&block.id)
        .bind(block.span.start as i64)
        .bind(block.span.end as i64)
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

/// Takes every link and block id of a note out of the index.
pub(super) async fn unlink(tx: &mut SqliteConnection, note_id: i64) -> Result<()> {
    for sql in [
        "DELETE FROM note_links WHERE from_note = ?",
        "DELETE FROM note_blocks WHERE note_id = ?",
    ] {
        sqlx::query(sql).bind(note_id).execute(&mut *tx).await?;
    }
    Ok(())
}

/// Notes read again per transaction when links are read again after an upgrade.
const DUE_BATCH: i64 = 1000;

/// Reads again the links of every note an upgrade queued in `note_links_due`, from the body
/// stored for it: never a file. A note the index leaves out (no body, or not in the full-text
/// index) keeps what it had. Each batch commits on its own, so an interruption resumes where it
/// stopped. Returns how many notes were read.
pub(crate) async fn reindex_due(conn: &mut SqliteConnection) -> Result<usize> {
    let mut done = 0;
    // Read once: reading links again changes no title.
    let mut titles = Titles::read();
    loop {
        let mut tx = super::begin::write_on(conn).await?;
        let due: Vec<i64> =
            sqlx::query_scalar("SELECT note_id FROM note_links_due ORDER BY note_id LIMIT ?")
                .bind(DUE_BATCH)
                .fetch_all(&mut *tx)
                .await?;
        if due.is_empty() {
            return Ok(done);
        }
        for &note in &due {
            let row: Option<String> = sqlx::query_scalar(
                "SELECT b.body FROM note_bodies b
                  WHERE b.note_id = ? AND EXISTS (SELECT 1 FROM notes_fts f WHERE f.rowid = b.note_id)",
            )
            .bind(note)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some(body) = row {
                put_scan(&mut tx, note, &scan(&body), &mut titles).await?;
                done += 1;
            }
            sqlx::query("DELETE FROM note_links_due WHERE note_id = ?")
                .bind(note)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
    }
}

/// What the links [`reaching_sql`] finds reach.
pub(crate) enum Reached<'a> {
    /// The rows this `SELECT` gives, by its one column, `id`.
    Rows(&'a str),
    /// The row the reference bound at this parameter names; where it names none here (yet), that
    /// reference itself.
    Reference(&'a str),
}

/// `SELECT` of `column` of every link that reaches a row of `kind`: by a reference that names it,
/// its own or one folded into it, and, for a note, by title too. A reference counts for the row
/// [`naming_sql`] says it names and for no other its folds lead to. `narrowed` is ` AND ..` over
/// the link, `l{tag}`; `tag` keeps the names of nested queries apart.
///
/// `reached` appears once: SQLite writes a common table out again wherever it is named, so a
/// second mention would double the work at each level of nested queries. Hence the links are
/// found within the recursion too, as its last `step`.
pub(crate) fn reaching_sql(
    kind: RefKind,
    reached: &Reached<'_>,
    column: &str,
    narrowed: &str,
    tag: &str,
) -> String {
    let (t, l) = (format!("reach{tag}"), format!("l{tag}"));
    let seeds = match reached {
        Reached::Rows(select) => format!("SELECT 0, id, NULL, 0 FROM ({select})"),
        Reached::Reference(param) => {
            let named = naming_sql(kind, param);
            format!("SELECT 0, {named}, NULL, 0 UNION SELECT 1, {named}, {param}, 0")
        }
    };
    let to_a_note = if kind == RefKind::Note {
        format!(
            "UNION SELECT 2, {l}.{column}, NULL, 0
               FROM {t} CROSS JOIN note_links {l} ON {l}.to_note = {t}.id
              WHERE {t}.step = 0{narrowed}
             UNION SELECT 2, {l}.{column}, NULL, 0
               FROM {t} CROSS JOIN note_links {l} ON {l}.note_ref = {t}.ref
              WHERE {t}.step = 1 AND {named} IS {t}.id{narrowed}",
            named = named_sql(RefKind::Note, &format!("{l}.note_ref")),
        )
    } else {
        String::new()
    };
    format!(
        "WITH RECURSIVE {t}(step, id, ref, folds) AS (
           {seeds}
           UNION SELECT 1, {t}.id, r.ref, 0
             FROM {t} CROSS JOIN {table} r ON r.{owner} = {t}.id
            WHERE {t}.step = 0
           UNION SELECT 1, {t}.id, f.ref, {t}.folds + 1
             FROM {t} CROSS JOIN folded_refs f ON f.into_ref = {t}.ref
            WHERE {t}.step = 1 AND {t}.folds < {MAX_FOLDS}
           UNION SELECT 2, {l}.{column}, NULL, 0
             FROM {t} CROSS JOIN note_links {l} ON {l}.target_ref = {t}.ref
            WHERE {t}.step = 1 AND {l}.target_kind = '{kind}' AND {named} IS {t}.id{narrowed}
           {to_a_note})
         SELECT id FROM {t} WHERE step = 2",
        table = kind.table(),
        owner = kind.owner_column(),
        named = named_sql(kind, &format!("{l}.target_ref")),
    )
}

/// The links that reach the row of `kind` whose id is bound as `?1`, with their notes.
pub(crate) fn backlinks_sql(kind: RefKind) -> String {
    let columns = qualified(NOTE_COLUMNS, "n");
    format!(
        "SELECT {columns}, {link_columns}
           FROM note_links l JOIN notes n ON n.id = l.from_note
          WHERE l.rowid IN ({reaching})
          ORDER BY n.created_at DESC, n.id DESC, l.ordinal",
        link_columns = link_columns(),
        reaching = reaching_sql(kind, &Reached::Rows("SELECT ?1 AS id"), "rowid", "", "0"),
    )
}

impl Storage {
    /// Note `note_id`'s links in body order. `NotFound` for no such note.
    pub async fn note_links_out(&self, note_id: i64) -> Result<Vec<BodyLink>> {
        let mut conn = self.pool().acquire().await?;
        let exists: Option<i64> = sqlx::query_scalar("SELECT 1 FROM notes WHERE id = ?")
            .bind(note_id)
            .fetch_optional(&mut *conn)
            .await?;
        if exists.is_none() {
            return Err(EngineError::NotFound(format!("note id {note_id}")));
        }
        let sql = format!(
            "SELECT {} FROM note_links l WHERE l.from_note = ? ORDER BY l.ordinal",
            link_columns()
        );
        let rows = sqlx::query(&sql)
            .bind(note_id)
            .fetch_all(&mut *conn)
            .await?;
        let mut links = rows.iter().map(decode).collect::<Result<Vec<_>>>()?;
        with_blocks(&mut conn, &mut links).await?;
        Ok(links)
    }

    /// Every link that reaches the row of `kind` with id `id`, with the note it is written in:
    /// newest note first, then in body order. A note is reached by title, by any of its
    /// references, or by `[[#Heading]]` in itself; anything else by any of its references. A
    /// reference of a row folded into it is one of its own.
    /// `NotFound` for no such row.
    pub async fn backlinks_to(&self, kind: RefKind, id: i64) -> Result<Vec<Backlink>> {
        if !self.ref_owner_exists(kind, id).await? {
            return Err(EngineError::NotFound(format!("{kind} id {id}")));
        }
        let mut conn = self.pool().acquire().await?;
        let rows = sqlx::query(&backlinks_sql(kind))
            .bind(id)
            .fetch_all(&mut *conn)
            .await?;
        let mut notes = Vec::with_capacity(rows.len());
        let mut links = Vec::with_capacity(rows.len());
        for r in &rows {
            notes.push(row_to_note(r)?);
            links.push(decode(r)?);
        }
        with_blocks(&mut conn, &mut links).await?;
        Ok(notes
            .into_iter()
            .zip(links)
            .map(|(note, link)| Backlink { note, link })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::book::Book;
    use crate::refs::{EntityUri, Ref};
    use crate::storage::{NewHighlight, NewNoteMeta};

    const PASSAGE: &str = "Who can quit young lives after being long in company with them?";

    struct Library {
        s: Storage,
        book: i64,
        passage: i64,
    }

    async fn library() -> Library {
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
        let passage = s
            .insert_highlight(
                book,
                &NewHighlight {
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
                },
            )
            .await
            .unwrap()
            .unwrap();
        Library { s, book, passage }
    }

    impl Library {
        async fn note(&self, title: &str, body: &str) -> i64 {
            let file = format!("unsorted/{title}.md");
            self.s
                .insert_note(
                    NewNoteMeta {
                        book_id: None,
                        reading_id: None,
                        highlight_id: None,
                        page: None,
                        location: None,
                        file_path: &file,
                        title,
                        kind: "note",
                    },
                    body,
                )
                .await
                .unwrap()
        }

        async fn uri(&self, kind: RefKind, id: i64) -> String {
            EntityUri::new(kind, self.s.ensure_ref(kind, id).await.unwrap()).to_string()
        }

        async fn back(&self, kind: RefKind, id: i64) -> Vec<(i64, i64)> {
            self.s
                .backlinks_to(kind, id)
                .await
                .unwrap()
                .into_iter()
                .map(|b| (b.note.id, b.link.ordinal))
                .collect()
        }
    }

    #[tokio::test]
    async fn every_kind_is_reached_by_its_reference_and_a_note_by_its_title_too() {
        let l = library().await;
        let list = l.s.create_list("Victorian novels", None).await.unwrap().id;
        let vocation = l.note("Vocation", "").await;
        let body = format!(
            "[[Vocation]] [p]({}) [i]({}) [n]({}) ![l]({})",
            l.uri(RefKind::Passage, l.passage).await,
            l.uri(RefKind::Item, l.book).await,
            l.uri(RefKind::Note, vocation).await,
            l.uri(RefKind::List, list).await,
        );
        let from = l.note("Finale", &body).await;

        assert_eq!(
            l.back(RefKind::Note, vocation).await,
            [(from, 0), (from, 3)]
        );
        assert_eq!(l.back(RefKind::Passage, l.passage).await, [(from, 1)]);
        assert_eq!(l.back(RefKind::Item, l.book).await, [(from, 2)]);
        let to_list = l.s.backlinks_to(RefKind::List, list).await.unwrap();
        assert_eq!(to_list.len(), 1);
        assert_eq!(to_list[0].link.form, LinkForm::Embed);
        assert_eq!(to_list[0].link.resolved, Some((RefKind::List, list)));

        assert!(matches!(
            l.s.backlinks_to(RefKind::Passage, 999).await,
            Err(EngineError::NotFound(_))
        ));
        assert!(matches!(
            l.s.note_links_out(999).await,
            Err(EngineError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn a_block_link_to_a_passage_reaches_the_note_and_the_passage() {
        let l = library().await;
        let r = l.s.ensure_ref(RefKind::Passage, l.passage).await.unwrap();
        let quoted = format!("> {PASSAGE}\n> ^p-{r}\n\nMore.\n");
        let quotes = l.note("Quotes", &quoted).await;
        let note = l.uri(RefKind::Note, quotes).await;
        let body = format!("[[Quotes#^p-{r}]] and [the same]({note}#^p-{r})");
        let from = l.note("Finale", &body).await;

        let out = l.s.note_links_out(from).await.unwrap();
        assert_eq!(out.len(), 2);
        let block = quoted.find("^p-").unwrap()..quoted.find("\n\nMore").unwrap();
        for link in &out {
            assert_eq!(link.note_id, Some(quotes));
            assert_eq!(link.resolved, Some((RefKind::Passage, l.passage)));
            assert_eq!(link.fragment, Some(Fragment::Block(format!("p-{r}"))));
            assert_eq!(link.block_span, Some(block.clone()));
        }
        assert_eq!(
            out[1].note_ref.as_deref(),
            note.strip_prefix("bookmole://note/")
        );
        assert_eq!(
            l.back(RefKind::Passage, l.passage).await,
            [(from, 0), (from, 1)]
        );
        assert_eq!(l.back(RefKind::Note, quotes).await, [(from, 0), (from, 1)]);
    }

    #[tokio::test]
    async fn a_missing_target_is_kept_and_resolves_when_it_arrives() {
        let l = library().await;
        let later = "01hzy5k6v3g4q8w2n7j9x0rbta";
        let body = format!(
            "[[Rosamond]] and [it](bookmole://passage/{})",
            later.to_uppercase()
        );
        let from = l.note("Finale", &body).await;
        let out = l.s.note_links_out(from).await.unwrap();
        assert_eq!(
            out.iter().map(|l| l.resolved).collect::<Vec<_>>(),
            [None, None]
        );

        let rosamond = l.note("rosamond", "").await;
        sqlx::query("INSERT INTO passage_refs (ref, highlight_id, created_at) VALUES (?, ?, 0)")
            .bind(later)
            .bind(l.passage)
            .execute(l.s.pool())
            .await
            .unwrap();
        let out = l.s.note_links_out(from).await.unwrap();
        assert_eq!(
            out.iter().map(|l| l.resolved).collect::<Vec<_>>(),
            [
                Some((RefKind::Note, rosamond)),
                Some((RefKind::Passage, l.passage))
            ]
        );
    }

    async fn fold(s: &Storage, folds: &[(&str, &str)]) {
        for (gone, into) in folds {
            sqlx::query("INSERT INTO folded_refs (ref, into_ref, created_at) VALUES (?, ?, 0)")
                .bind(gone)
                .bind(into)
                .execute(s.pool())
                .await
                .unwrap();
        }
    }

    /// A link written with a name of a row folded away reaches the row kept, two folds on and for
    /// every kind, and the row kept lists it.
    #[tokio::test]
    async fn a_link_to_a_folded_row_reaches_the_row_kept() {
        let l = library().await;
        let list = l.s.create_list("Victorian novels", None).await.unwrap().id;
        let vocation = l.note("Vocation", "").await;
        for (kind, id, n) in [
            (RefKind::Passage, l.passage, 1u8),
            (RefKind::Item, l.book, 2),
            (RefKind::Note, vocation, 3),
            (RefKind::List, list, 4),
        ] {
            let own = l.s.ensure_ref(kind, id).await.unwrap();
            let (gone, before) = (Ref([n; 16]), Ref([n + 16; 16]));
            let body = format!("[a](bookmole://{kind}/{gone}) [b](bookmole://{kind}/{before})");
            let from = l.note(&format!("Of a {kind}"), &body).await;
            let resolved = async || {
                let out = l.s.note_links_out(from).await.unwrap();
                out.iter().map(|l| l.resolved).collect::<Vec<_>>()
            };
            assert_eq!(resolved().await, [None, None], "{kind}");
            assert!(l.back(kind, id).await.is_empty(), "{kind}");

            let (own, gone, before) = (own.to_string(), gone.to_string(), before.to_string());
            fold(&l.s, &[(&gone, &own), (&before, &gone)]).await;
            assert_eq!(resolved().await, [Some((kind, id)); 2], "{kind}");
            assert_eq!(l.back(kind, id).await, [(from, 0), (from, 1)], "{kind}");
        }
    }

    /// `bookmole://note/<note>#^p-<passage>` where both were folded away reaches both rows kept,
    /// and the block in the note kept.
    #[tokio::test]
    async fn a_passage_in_a_folded_note_reaches_both_rows_kept() {
        let l = library().await;
        let (note_gone, passage_gone) = (Ref([1; 16]).to_string(), Ref([2; 16]).to_string());
        let quoted = format!("> {PASSAGE}\n> ^p-{passage_gone}\n");
        let quotes = l.note("Quotes", &quoted).await;
        let note = l.s.ensure_ref(RefKind::Note, quotes).await.unwrap();
        let passage = l.s.ensure_ref(RefKind::Passage, l.passage).await.unwrap();
        let body = format!("[it](bookmole://note/{note_gone}#^p-{passage_gone})");
        let from = l.note("Finale", &body).await;
        fold(
            &l.s,
            &[
                (&note_gone, &note.to_string()),
                (&passage_gone, &passage.to_string()),
            ],
        )
        .await;
        let out = l.s.note_links_out(from).await.unwrap();
        assert_eq!(out[0].note_id, Some(quotes));
        assert_eq!(out[0].resolved, Some((RefKind::Passage, l.passage)));
        assert!(out[0].block_span.is_some());
        assert_eq!(l.back(RefKind::Note, quotes).await, [(from, 0)]);
        assert_eq!(l.back(RefKind::Passage, l.passage).await, [(from, 0)]);
    }

    /// A link is a backlink of the one row its reference resolves to, however many rows its folds
    /// lead to; folds that come back on themselves reach nothing and end.
    #[tokio::test]
    async fn a_link_is_a_backlink_of_the_row_it_resolves_to_and_no_other() {
        let l = library().await;
        let near = l.note("Near", "").await;
        let far = l.note("Far", "").await;
        let near_ref = l.s.ensure_ref(RefKind::Note, near).await.unwrap();
        let far_ref = l.s.ensure_ref(RefKind::Note, far).await.unwrap();
        let (near_ref, far_ref) = (near_ref.to_string(), far_ref.to_string());
        let r = |n: u8| Ref([n; 16]).to_string();
        // 1 leads to `near` in one fold and to `far` in two; 3 and 4 only to each other; and
        // `near`'s own reference is folded into `far`'s, though `near` still holds it.
        let folds = [
            (r(1), near_ref.clone()),
            (r(1), r(2)),
            (r(2), far_ref.clone()),
            (r(3), r(4)),
            (r(4), r(3)),
            (near_ref.clone(), far_ref.clone()),
            (far_ref.clone(), near_ref.clone()),
        ];
        for (gone, into) in &folds {
            fold(&l.s, &[(gone, into)]).await;
        }
        let names = [r(1), r(2), r(3), near_ref, far_ref];
        let body: String = names
            .iter()
            .map(|n| format!("[x](bookmole://note/{n}) "))
            .collect();
        let from = l.note("Finale", &body).await;
        let out = l.s.note_links_out(from).await.unwrap();
        let mut reached = Vec::new();
        for (link, name) in out.iter().zip(&names) {
            let name = Ref::parse(name).unwrap();
            assert_eq!(
                link.resolved,
                l.s.resolve_ref(Some(RefKind::Note), name).await.unwrap()
            );
            reached.push(link.note_id);
        }
        assert_eq!(
            reached,
            [Some(near), Some(far), None, Some(near), Some(far)]
        );
        assert_eq!(l.back(RefKind::Note, near).await, [(from, 0), (from, 3)]);
        assert_eq!(l.back(RefKind::Note, far).await, [(from, 1), (from, 4)]);
    }

    #[tokio::test]
    async fn a_link_to_a_place_in_its_own_note_reaches_that_note() {
        let l = library().await;
        let from = l
            .note("Finale", "## Prelude\n\n[[#Prelude]] and [[#^q1]]")
            .await;
        let out = l.s.note_links_out(from).await.unwrap();
        assert!(
            out.iter()
                .all(|l| l.note_id == Some(from) && l.title.is_none())
        );
        assert_eq!(l.back(RefKind::Note, from).await, [(from, 0), (from, 1)]);
        assert!(l.s.backlinks(from).await.unwrap().is_empty());
    }
}
