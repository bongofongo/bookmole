//! The one write path for non-KOReader highlight importers; `annotation` is never written here.
//! Identity hashes omit `book_id` (merges keep them) and use `@n` slots for copy-scoped keys.

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, Sqlite, SqliteConnection, Transaction};

use super::annotation_alternatives::holds_reader_text;
use super::begin;
use super::highlights::{HIGHLIGHT_COLUMNS, row_to_highlight};
use super::{Storage, now_unix};
use crate::error::{EngineError, Result};
use crate::highlight_origin::{
    HighlightOrigin, IdentityScope, ImportedHighlight, ImportedOutcome, PosKind,
};
use crate::storage::Highlight;

/// Max rows of one book holding the same copy-scoped key; every scoped lookup hashes this many.
pub const MAX_SCOPE_SLOTS: u32 = 16;

/// Most highlights an import writes in one transaction. A transaction of its own for each cost
/// about four syncs to disk a highlight.
const IMPORT_BATCH: usize = 500;

/// How long imports hold the write lock, over their transactions, before they pause, and how
/// long they then leave it free: as a sync paces itself, so that a writer waiting in SQLite's
/// busy handler, which sleeps up to 100 ms between tries, wakes inside the pause.
const IMPORT_HOLD: Duration = Duration::from_millis(250);
const IMPORT_PAUSE: Duration = Duration::from_millis(150);

/// How often an import or a sync waiting for a turn held in another process looks again.
const TURN_POLL: Duration = Duration::from_millis(100);

/// How long imports into a library have held the write lock since they last left it free for
/// [`IMPORT_PAUSE`], when the last of their transactions ended, and until when they leave it
/// free. One for the library, so that an import of many books, each a few highlights, pauses as
/// an import of one long book does.
#[derive(Debug, Default)]
pub(super) struct ImportPace {
    held: Duration,
    ended: Option<Instant>,
    free_until: Option<Instant>,
    /// Most highlights a transaction takes, in place of [`IMPORT_BATCH`].
    #[cfg(test)]
    pub(super) batch: Option<usize>,
}

/// What the paced imports into one library share: their pace, the turn only one of them, or a
/// sync's round, holds at a time, and how many wait.
#[derive(Debug, Default)]
pub(super) struct Imports {
    pace: std::sync::Mutex<ImportPace>,
    turn: tokio::sync::Mutex<()>,
    /// The file beside the database whose lock is the turn across processes; `None` in memory.
    beside: Option<PathBuf>,
    waiting: AtomicUsize,
}

impl Imports {
    pub(super) fn beside(database: Option<&Path>) -> Imports {
        Imports {
            beside: database.map(|db| {
                let mut name = db.as_os_str().to_owned();
                name.push("-import");
                PathBuf::from(name)
            }),
            ..Imports::default()
        }
    }
}

/// A turn at writing much to a library, an import's or a sync round's: while one holds it, every
/// other paced import and sync round there, in this process or another, waits without touching
/// the database.
pub(crate) struct Turn<'a> {
    _here: tokio::sync::MutexGuard<'a, ()>,
    _across: Option<File>,
}

/// Counts an import as waiting while it lives.
struct Waiting<'a>(&'a AtomicUsize);

impl<'a> Waiting<'a> {
    fn start(count: &'a AtomicUsize, what: &str) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        tracing::info!("an import is waiting for {what}");
        Waiting(count)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Storage {
    /// Whether an import into this library is waiting: for another import or a sync's round to
    /// end, or for the database.
    pub fn import_waiting(&self) -> bool {
        self.imports.waiting.load(Ordering::SeqCst) > 0
    }

    /// Waits for this import's turn: imports that wrote at once would each take the write lock in
    /// the other's pause, and none would be left free for a sync.
    async fn import_turn(&self) -> Turn<'_> {
        let turn = self.turn(Some(&self.imports.waiting)).await;
        if turn.1 {
            // What held the turn before may have ended in another process, mid-hold.
            self.import_pace().free_until = Some(Instant::now() + IMPORT_PAUSE);
        }
        turn.0
    }

    /// Waits for a sync round's turn: what an import wrote while the round collected in steps
    /// would be left for its apply, which collects all that is left in one transaction.
    pub(crate) async fn sync_turn(&self) -> Turn<'_> {
        self.turn(None).await.0
    }

    /// The turn, and whether it was waited for, counted in `waiting` where given.
    async fn turn(&self, waiting: Option<&AtomicUsize>) -> (Turn<'_>, bool) {
        let imports = &*self.imports;
        let wait = || waiting.map(|count| Waiting::start(count, "its turn at the library"));
        let mut waited = None;
        let here = match imports.turn.try_lock() {
            Ok(here) => here,
            Err(_) => {
                waited = Some(wait());
                imports.turn.lock().await
            }
        };
        let mut across = None;
        if let Some(path) = &imports.beside {
            match std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(path)
            {
                Ok(file) => loop {
                    match file.try_lock() {
                        Ok(()) => {
                            across = Some(file);
                            break;
                        }
                        Err(TryLockError::WouldBlock) => {
                            if waited.is_none() {
                                waited = Some(wait());
                            }
                            tokio::time::sleep(TURN_POLL).await;
                        }
                        Err(TryLockError::Error(e)) => {
                            tracing::warn!(error = %e, "no turn at the library across processes");
                            break;
                        }
                    }
                },
                Err(e) => tracing::warn!(error = %e, "no turn at the library across processes"),
            }
        }
        let turn = Turn {
            _here: here,
            _across: across,
        };
        (turn, waited.is_some())
    }

    /// Begins an import's next transaction, first leaving the write lock free where imports have
    /// held it for [`IMPORT_HOLD`]. Immediate: each row is looked for before it is written. A
    /// database another connection holds past the busy timeout is waited for again, however long.
    async fn begin_import(&self) -> Result<(Transaction<'static, Sqlite>, Instant)> {
        let free_until = {
            let mut pace = self.import_pace();
            if pace.held >= IMPORT_HOLD {
                pace.held = Duration::ZERO;
                // A pause owed after waiting for another's turn may end later than this one.
                let owed = pace.ended.map(|ended| ended + IMPORT_PAUSE);
                pace.free_until = pace.free_until.max(owed);
            }
            pace.free_until
        };
        if let Some(until) = free_until {
            tokio::time::sleep_until(until.into()).await;
        }
        let mut waiting = None;
        let tx = loop {
            match begin::write(self.pool()).await {
                Ok(tx) => break tx,
                Err(e) if super::sqlx_busy(&e) => {
                    waiting.get_or_insert_with(|| {
                        Waiting::start(&self.imports.waiting, "the library to be free")
                    });
                }
                Err(e) => return Err(e.into()),
            }
        };
        let began = Instant::now();
        let mut pace = self.import_pace();
        if pace
            .ended
            .is_none_or(|ended| began.duration_since(ended) >= IMPORT_PAUSE)
        {
            pace.held = Duration::ZERO;
        }
        Ok((tx, began))
    }

    /// Whether an import's transaction begun at `began` should end before another row.
    fn import_spent(&self, began: Instant) -> bool {
        self.import_pace().held + began.elapsed() >= IMPORT_HOLD
    }

    async fn commit_import(&self, tx: Transaction<'static, Sqlite>, began: Instant) -> Result<()> {
        tx.commit().await?;
        let mut pace = self.import_pace();
        pace.held += began.elapsed();
        pace.ended = Some(Instant::now());
        Ok(())
    }

    fn import_batch(&self) -> usize {
        #[cfg(test)]
        if let Some(batch) = self.import_pace().batch {
            return batch;
        }
        IMPORT_BATCH
    }

    pub(super) fn import_pace(&self) -> std::sync::MutexGuard<'_, ImportPace> {
        self.imports
            .pace
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

pub fn imported_identity_hash(h: &ImportedHighlight) -> String {
    slot_hash(h, 1)
}

fn slot_hash(h: &ImportedHighlight, slot: u32) -> String {
    let (kind, key) = match &h.origin_id {
        Some(id) => ("id", id.as_str()),
        None => ("identity", h.identity.as_str()),
    };
    let mut hasher = Sha256::new();
    hasher.update(b"rb-imported\0");
    hasher.update(h.origin.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(kind.as_bytes());
    if slot > 1 {
        hasher.update(format!("@{slot}").as_bytes());
    }
    hasher.update(b"\0");
    hasher.update(key.as_bytes());
    format!("{:x}", hasher.finalize())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Any,
    Copy(i64),
}

fn scope_of(h: &ImportedHighlight) -> Scope {
    match (h.identity_scope, h.copy_id) {
        (IdentityScope::Copy, Some(c)) => Scope::Copy(c),
        _ => Scope::Any,
    }
}

fn key_hashes(h: &ImportedHighlight, scope: Scope) -> Vec<String> {
    match scope {
        Scope::Any => vec![slot_hash(h, 1)],
        Scope::Copy(_) => (1..=MAX_SCOPE_SLOTS).map(|n| slot_hash(h, n)).collect(),
    }
}

/// Rows with anything of bookmole's own attached; deleting one would cascade or null it away. The
/// reader's own text (annotation and alternatives) is the other half, decided by
/// `holds_reader_text` because SQL cannot apply the same notion of blank.
const ATTACHED_SQL: &str = "(EXISTS (SELECT 1 FROM notes n WHERE n.highlight_id = h.id)
        OR EXISTS (SELECT 1 FROM flashcards f WHERE f.highlight_id = h.id)
        OR EXISTS (SELECT 1 FROM citations c WHERE c.highlight_id = h.id)
        OR EXISTS (SELECT 1 FROM readings r WHERE r.card_highlight_id = h.id))";

/// The stored position is in a unit this build knows. One a newer build wrote is kept, with its
/// `pos0` and `pos1`, through every refresh: this build cannot say it changed.
fn position_known() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        let words: Vec<String> = PosKind::ALL
            .iter()
            .map(|k| format!("'{}'", k.as_str()))
            .collect();
        format!("(pos_kind IS NULL OR pos_kind IN ({}))", words.join(", "))
    });
    &SQL
}

/// Parameters: ?1 row id, ?2 text, ?3 text_unavailable, ?4 origin_note, ?5 colour, ?6 chapter,
/// ?7 page, ?8 pos_kind, ?9 pos0, ?10 pos1, ?11 stamp, ?12 page label, ?13 mark. Shared by the
/// refresh and its dry run. A source that could not read a mark's words this time says nothing
/// of them, so words already held are kept ([`KEEPS_WORDS`]).
fn source_fields_differ() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        format!(
            "(((text IS NOT ?2 OR text_unavailable IS NOT ?3)
                AND NOT (?3 = 1 AND text_unavailable = 0 AND text != ''))
              OR origin_note IS NOT ?4 OR last_seen_origin_note IS NOT ?4 OR color IS NOT ?5
              OR chapter IS NOT ?6 OR page IS NOT ?7
              OR ({} AND (pos_kind IS NOT ?8 OR pos0 IS NOT ?9 OR pos1 IS NOT ?10))
              OR ko_datetime IS NOT ?11 OR page_label IS NOT ?12 OR mark IS NOT ?13)",
            position_known()
        )
    });
    &SQL
}

/// The row holds words and the source has none for it this time: the words stay.
const KEEPS_WORDS: &str = "(?3 = 1 AND text_unavailable = 0 AND text != '')";

/// The origins written through this path. A row of any other origin, one a newer build wrote
/// among them, is never removed here.
fn imported_origins() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        let words: Vec<String> = HighlightOrigin::ALL
            .iter()
            .filter(|o| check_origin(o).is_ok())
            .map(|o| format!("'{}'", o.as_str()))
            .collect();
        format!("({})", words.join(", "))
    });
    &SQL
}

fn check_origin(origin: &HighlightOrigin) -> Result<()> {
    match origin {
        HighlightOrigin::Koreader | HighlightOrigin::User => Err(EngineError::InvalidInput(
            format!("{origin} highlights are not written through the imported path"),
        )),
        HighlightOrigin::Unknown(word) => Err(EngineError::InvalidInput(format!(
            "unknown highlight origin: {word:?}"
        ))),
        _ => Ok(()),
    }
}

fn check_imported(h: &ImportedHighlight) -> Result<()> {
    check_origin(&h.origin)?;
    match &h.pos_kind {
        Some(PosKind::Unknown(word)) => Err(EngineError::InvalidInput(format!(
            "unknown position kind: {word:?}"
        ))),
        _ => Ok(()),
    }
}

impl Storage {
    /// `Updated` only when a source-owned field really differs; never touches `annotation`.
    pub async fn upsert_imported_highlight(
        &self,
        book_id: i64,
        h: &ImportedHighlight,
    ) -> Result<ImportedOutcome> {
        let mut answers = self
            .upsert_imported_highlights(book_id, std::slice::from_ref(h))
            .await?;
        answers.pop().expect("one answer for one highlight")
    }

    /// [`Storage::upsert_imported_highlight`] of each of `highlights`, in order, at most
    /// [`IMPORT_BATCH`] to a transaction, paced as [`ImportPace`] says and in this import's turn,
    /// answering each highlight's outcome: `InvalidInput` for one that cannot be stored (its key
    /// held by as many rows of other copies as a book may hold), which writes nothing and leaves
    /// the rest to be written, and `NotFound` for each not written because the book was removed
    /// for good meanwhile. Any other failure ends the import; the transactions before it stay
    /// written, and importing again finds them.
    pub async fn upsert_imported_highlights(
        &self,
        book_id: i64,
        highlights: &[ImportedHighlight],
    ) -> Result<Vec<Result<ImportedOutcome>>> {
        let _turn = self.import_turn().await;
        let mut answers = Vec::with_capacity(highlights.len());
        while answers.len() < highlights.len() {
            let (mut tx, began) = self.begin_import().await?;
            if !book_here(&mut tx, book_id).await? {
                self.commit_import(tx, began).await?;
                while answers.len() < highlights.len() {
                    answers.push(Err(EngineError::NotFound(format!("book {book_id}"))));
                }
                break;
            }
            for h in highlights[answers.len()..].iter().take(self.import_batch()) {
                match upsert_imported_in(&mut tx, book_id, h).await {
                    Err(EngineError::InvalidInput(e)) => {
                        answers.push(Err(EngineError::InvalidInput(e)));
                    }
                    Err(e) => return Err(e),
                    Ok(outcome) => answers.push(Ok(outcome)),
                }
                if self.import_spent(began) {
                    break;
                }
            }
            self.commit_import(tx, began).await?;
        }
        Ok(answers)
    }

    /// Dry run of `upsert_imported_highlight` using the same `source_fields_differ` predicate; `None`
    /// means it would insert. Stamping `copy_id` / `origin_id` is not reported.
    pub(crate) async fn preview_imported_highlight(
        &self,
        book_id: i64,
        h: &ImportedHighlight,
    ) -> Result<Option<ImportedOutcome>> {
        check_imported(h)?;
        let scope = scope_of(h);
        let hashes = key_hashes(h, scope);
        let mut conn = self.pool().acquire().await?;
        let Some(row) = find_imported(&mut conn, book_id, h, scope, &hashes).await? else {
            return Ok(None);
        };
        let id: i64 = row.try_get("id")?;
        let sql = format!(
            "SELECT {} FROM highlights WHERE id = ?1",
            source_fields_differ()
        );
        let differs: bool = sqlx::query_scalar(&sql)
            .bind(id)
            .bind(&h.text)
            .bind(i64::from(h.text_unavailable))
            .bind(h.origin_note.as_ref())
            .bind(h.color.as_ref())
            .bind(h.chapter.as_ref())
            .bind(h.page)
            .bind(h.pos_kind.as_ref().map(PosKind::as_str))
            .bind(h.pos0.as_ref())
            .bind(h.pos1.as_ref())
            .bind(h.made_at.as_ref())
            .bind(h.page_label.as_ref())
            .bind(h.mark.map(|m| m.as_str()))
            .fetch_one(&mut *conn)
            .await?;
        Ok(Some(if differs {
            ImportedOutcome::Updated(id)
        } else {
            ImportedOutcome::Unchanged(id)
        }))
    }
    /// Deletes only if nothing of bookmole's hangs off it; false when absent, kept, or held by
    /// several rows (copy-scoped sources use `remove_imported_highlight_in_copy`).
    pub async fn remove_imported_highlight(
        &self,
        book_id: i64,
        origin: HighlightOrigin,
        origin_id: &str,
    ) -> Result<bool> {
        check_origin(&origin)?;
        let ids: Vec<i64> = sqlx::query_scalar(
            "SELECT id FROM highlights WHERE book_id = ? AND origin = ? AND origin_id = ?
              LIMIT 2",
        )
        .bind(book_id)
        .bind(origin.as_str())
        .bind(origin_id)
        .fetch_all(self.pool())
        .await?;
        match ids.as_slice() {
            [id] => self.remove_imported_highlight_row(*id).await,
            _ => Ok(false),
        }
    }

    /// Only rows of `copy_id`, never another copy's or a copyless row. Same guard.
    pub async fn remove_imported_highlight_in_copy(
        &self,
        book_id: i64,
        origin: HighlightOrigin,
        copy_id: i64,
        origin_id: &str,
    ) -> Result<bool> {
        check_origin(&origin)?;
        let ids: Vec<i64> = sqlx::query_scalar(
            "SELECT id FROM highlights
              WHERE book_id = ? AND origin = ? AND copy_id = ? AND origin_id = ?",
        )
        .bind(book_id)
        .bind(origin.as_str())
        .bind(copy_id)
        .bind(origin_id)
        .fetch_all(self.pool())
        .await?;
        let mut any = false;
        for id in ids {
            any |= self.remove_imported_highlight_row(id).await?;
        }
        Ok(any)
    }

    /// By row id, for sources keyed by `identity`. Same guard: kept rows, and rows of an origin not
    /// written here (KOReader, user, a newer build's), survive.
    pub async fn remove_imported_highlight_row(&self, highlight_id: i64) -> Result<bool> {
        let removed = self.remove_imported_highlight_rows(&[highlight_id]).await?;
        Ok(removed == [true])
    }

    /// [`Storage::remove_imported_highlight_row`] of each of `ids`, at most [`IMPORT_BATCH`] to a
    /// transaction and paced as an import's highlights are, answering whether each was removed.
    pub(crate) async fn remove_imported_highlight_rows(&self, ids: &[i64]) -> Result<Vec<bool>> {
        let _turn = self.import_turn().await;
        let mut removed = Vec::with_capacity(ids.len());
        while removed.len() < ids.len() {
            let (mut tx, began) = self.begin_import().await?;
            for &id in ids[removed.len()..].iter().take(self.import_batch()) {
                removed.push(remove_imported_row_in(&mut tx, id).await?);
                if self.import_spent(began) {
                    break;
                }
            }
            self.commit_import(tx, began).await?;
        }
        Ok(removed)
    }

    /// [`Storage::remove_imported_highlight_row`] in a write of its own or, within a chunk, of
    /// the chunk's ([`Storage::begin_write`]), outside an import's turn and pace.
    pub(crate) async fn remove_imported_highlight_row_now(
        &self,
        highlight_id: i64,
    ) -> Result<bool> {
        let mut tx = self.begin_write().await?;
        let removed = remove_imported_row_in(&mut tx, highlight_id).await?;
        tx.commit().await?;
        Ok(removed)
    }

    pub async fn imported_highlight_kept(&self, highlight_id: i64) -> Result<bool> {
        let mut conn = self.pool().acquire().await?;
        let sql = format!("SELECT {ATTACHED_SQL} FROM highlights h WHERE h.id = ?");
        let attached: Option<bool> = sqlx::query_scalar(&sql)
            .bind(highlight_id)
            .fetch_optional(&mut *conn)
            .await?;
        match attached {
            None => Ok(false),
            Some(true) => Ok(true),
            Some(false) => holds_reader_text(&mut conn, highlight_id).await,
        }
    }

    pub async fn imported_highlights(
        &self,
        book_id: i64,
        origin: HighlightOrigin,
    ) -> Result<Vec<Highlight>> {
        let sql = format!(
            "SELECT {HIGHLIGHT_COLUMNS} FROM highlights WHERE book_id = ? AND origin = ?
             ORDER BY id"
        );
        let rows = sqlx::query(&sql)
            .bind(book_id)
            .bind(origin.as_str())
            .fetch_all(self.pool())
            .await?;
        rows.iter().map(row_to_highlight).collect()
    }
}

pub(super) async fn upsert_imported_in(
    conn: &mut SqliteConnection,
    book_id: i64,
    h: &ImportedHighlight,
) -> Result<ImportedOutcome> {
    check_imported(h)?;
    let scope = scope_of(h);
    let hashes = key_hashes(h, scope);

    let Some(row) = find_imported(conn, book_id, h, scope, &hashes).await? else {
        for hash in &hashes {
            if let Some(id) = insert_imported(conn, book_id, h, hash).await? {
                return Ok(ImportedOutcome::Inserted(id));
            }
            // A held slot is this highlight if its row is in scope; otherwise it is another copy's.
            if let Some(done) = refresh_imported_by_hash(conn, book_id, h, hash, scope).await? {
                return Ok(done);
            }
        }
        return Err(EngineError::InvalidInput(format!(
            "{MAX_SCOPE_SLOTS} rows of one book already hold this {} highlight's key",
            h.origin
        )));
    };

    let id: i64 = row.try_get("id")?;
    stamp_imported(conn, id, h).await?;
    refresh_imported_row(conn, id, h).await
}

async fn book_here(conn: &mut SqliteConnection, book_id: i64) -> Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM books WHERE id = ?)")
            .bind(book_id)
            .fetch_one(&mut *conn)
            .await?,
    )
}

async fn remove_imported_row_in(conn: &mut SqliteConnection, highlight_id: i64) -> Result<bool> {
    let sql = format!(
        "SELECT h.id FROM highlights h WHERE h.id = ?
           AND h.origin IN {} AND NOT {ATTACHED_SQL}",
        imported_origins()
    );
    let removable: Option<i64> = sqlx::query_scalar(&sql)
        .bind(highlight_id)
        .fetch_optional(&mut *conn)
        .await?;
    if removable.is_none() || holds_reader_text(&mut *conn, highlight_id).await? {
        return Ok(false);
    }
    sqlx::query("DELETE FROM highlights WHERE id = ?")
        .bind(highlight_id)
        .execute(&mut *conn)
        .await?;
    Ok(true)
}

async fn find_imported(
    conn: &mut SqliteConnection,
    book_id: i64,
    h: &ImportedHighlight,
    scope: Scope,
    hashes: &[String],
) -> Result<Option<SqliteRow>> {
    let mut sql = String::from("SELECT id FROM highlights WHERE book_id = ? AND origin = ?");
    match &h.origin_id {
        Some(_) => sql.push_str(" AND origin_id = ?"),
        None => {
            let marks = vec!["?"; hashes.len()].join(", ");
            sql.push_str(&format!(" AND identity_hash IN ({marks})"));
        }
    }
    match scope {
        Scope::Any => sql.push_str(" ORDER BY id LIMIT 1"),
        // Prefer this copy's rows, then the one already equal to the import, so re-importing a merged
        // file is a no-op.
        Scope::Copy(_) => sql.push_str(
            " AND (copy_id = ? OR copy_id IS NULL)
              ORDER BY copy_id IS NULL,
                       (text IS NOT ? OR origin_note IS NOT ? OR pos0 IS NOT ?), id
              LIMIT 1",
        ),
    }
    let mut q = sqlx::query(&sql).bind(book_id).bind(h.origin.as_str());
    match &h.origin_id {
        Some(id) => q = q.bind(id),
        None => {
            for hash in hashes {
                q = q.bind(hash);
            }
        }
    }
    if let Scope::Copy(c) = scope {
        q = q
            .bind(c)
            .bind(&h.text)
            .bind(h.origin_note.as_ref())
            .bind(h.pos0.as_ref());
    }
    Ok(q.fetch_optional(&mut *conn).await?)
}

async fn insert_imported(
    conn: &mut SqliteConnection,
    book_id: i64,
    h: &ImportedHighlight,
    hash: &str,
) -> Result<Option<i64>> {
    let row = sqlx::query(
        r#"INSERT INTO highlights
            (book_id, text, chapter, page, pos0, pos1, ko_datetime, color, origin_note,
             last_seen_origin_note, source, identity_hash, created_at,
             origin, copy_id, origin_id, pos_kind, text_unavailable, page_label, mark)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
           ON CONFLICT(book_id, identity_hash) DO NOTHING
           RETURNING id"#,
    )
    .bind(book_id)
    .bind(&h.text)
    .bind(h.chapter.as_ref())
    .bind(h.page)
    .bind(h.pos0.as_ref())
    .bind(h.pos1.as_ref())
    .bind(h.made_at.as_ref())
    .bind(h.color.as_ref())
    .bind(h.origin_note.as_ref())
    .bind(h.origin_note.as_ref())
    .bind(h.origin.as_str())
    .bind(hash)
    .bind(now_unix())
    .bind(h.origin.as_str())
    .bind(h.copy_id)
    .bind(h.origin_id.as_ref())
    .bind(h.pos_kind.as_ref().map(PosKind::as_str))
    .bind(i64::from(h.text_unavailable))
    .bind(h.page_label.as_ref())
    .bind(h.mark.map(|m| m.as_str()))
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.map(|r| r.try_get("id")).transpose()?)
}

async fn refresh_imported_by_hash(
    conn: &mut SqliteConnection,
    book_id: i64,
    h: &ImportedHighlight,
    hash: &str,
    scope: Scope,
) -> Result<Option<ImportedOutcome>> {
    let id: Option<i64> = match scope {
        Scope::Any => {
            sqlx::query_scalar("SELECT id FROM highlights WHERE book_id = ? AND identity_hash = ?")
                .bind(book_id)
                .bind(hash)
                .fetch_optional(&mut *conn)
                .await?
        }
        Scope::Copy(c) => {
            sqlx::query_scalar(
                "SELECT id FROM highlights WHERE book_id = ? AND identity_hash = ?
                    AND (copy_id = ? OR copy_id IS NULL)",
            )
            .bind(book_id)
            .bind(hash)
            .bind(c)
            .fetch_optional(&mut *conn)
            .await?
        }
    };
    let Some(id) = id else { return Ok(None) };
    stamp_imported(conn, id, h).await?;
    refresh_imported_row(conn, id, h).await.map(Some)
}

/// Fill a NULL `copy_id` / `origin_id`; not counted as a change.
async fn stamp_imported(conn: &mut SqliteConnection, id: i64, h: &ImportedHighlight) -> Result<()> {
    if h.copy_id.is_none() && h.origin_id.is_none() {
        return Ok(());
    }
    sqlx::query(
        "UPDATE highlights
            SET copy_id = COALESCE(copy_id, ?2), origin_id = COALESCE(origin_id, ?3)
          WHERE id = ?1 AND ((copy_id IS NULL AND ?2 IS NOT NULL)
                             OR (origin_id IS NULL AND ?3 IS NOT NULL))",
    )
    .bind(id)
    .bind(h.copy_id)
    .bind(h.origin_id.as_ref())
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn refresh_imported_row(
    conn: &mut SqliteConnection,
    id: i64,
    h: &ImportedHighlight,
) -> Result<ImportedOutcome> {
    // `IS NOT`, not `!=`: a note deleted in the source (NULL vs 'x') must count as a change.
    let known = position_known();
    let sql = format!(
        "UPDATE highlights
            SET text = CASE WHEN {KEEPS_WORDS} THEN text ELSE ?2 END,
                text_unavailable = CASE WHEN {KEEPS_WORDS} THEN 0 ELSE ?3 END,
                origin_note = ?4, last_seen_origin_note = ?4,
                color = ?5, chapter = ?6, page = ?7,
                pos_kind = CASE WHEN {known} THEN ?8 ELSE pos_kind END,
                pos0 = CASE WHEN {known} THEN ?9 ELSE pos0 END,
                pos1 = CASE WHEN {known} THEN ?10 ELSE pos1 END,
                ko_datetime = ?11, page_label = ?12, mark = ?13
          WHERE id = ?1 AND {}",
        source_fields_differ()
    );
    let done = sqlx::query(&sql)
        .bind(id)
        .bind(&h.text)
        .bind(i64::from(h.text_unavailable))
        .bind(h.origin_note.as_ref())
        .bind(h.color.as_ref())
        .bind(h.chapter.as_ref())
        .bind(h.page)
        .bind(h.pos_kind.as_ref().map(PosKind::as_str))
        .bind(h.pos0.as_ref())
        .bind(h.pos1.as_ref())
        .bind(h.made_at.as_ref())
        .bind(h.page_label.as_ref())
        .bind(h.mark.map(|m| m.as_str()))
        .execute(&mut *conn)
        .await?;
    Ok(if done.rows_affected() > 0 {
        ImportedOutcome::Updated(id)
    } else {
        ImportedOutcome::Unchanged(id)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Book;

    async fn storage_with_book() -> (Storage, i64) {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let book = Book {
            title: Some("Middlemarch".into()),
            ..Default::default()
        };
        let id = s.upsert_book(&book, None).await.unwrap();
        (s, id)
    }

    fn marks(n: usize, text: &str) -> Vec<ImportedHighlight> {
        (0..n)
            .map(|i| {
                let mut h = ImportedHighlight::new(
                    HighlightOrigin::Preview,
                    format!("mark {i}"),
                    format!("{text} {i}"),
                );
                h.page = Some(i64::try_from(i).unwrap());
                h
            })
            .collect()
    }

    fn tally(answers: &[Result<ImportedOutcome>]) -> (usize, usize, usize) {
        let mut counts = (0, 0, 0);
        for answer in answers {
            match answer.as_ref().unwrap() {
                ImportedOutcome::Inserted(_) => counts.0 += 1,
                ImportedOutcome::Updated(_) => counts.1 += 1,
                ImportedOutcome::Unchanged(_) => counts.2 += 1,
            }
        }
        counts
    }

    /// Imports that have held the write lock their whole hold, and then waited for another's turn,
    /// leave it free for the pause owed after that turn, not only for the one owed after their own
    /// last transaction.
    #[tokio::test]
    async fn a_pause_owed_after_another_turn_is_kept_when_the_hold_is_spent() {
        let (s, _) = storage_with_book().await;
        let start = Instant::now();
        {
            let mut pace = s.import_pace();
            pace.held = IMPORT_HOLD;
            pace.ended = start.checked_sub(Duration::from_secs(10));
            pace.free_until = Some(start + IMPORT_PAUSE);
        }
        let (tx, _) = s.begin_import().await.unwrap();
        tx.rollback().await.unwrap();
        assert!(start.elapsed() >= IMPORT_PAUSE, "{:?}", start.elapsed());
    }

    /// The highlights of a book removed for good before they are written are each answered
    /// `NotFound`, and nothing fails.
    #[tokio::test]
    async fn the_highlights_of_a_book_removed_for_good_are_skipped() {
        let (s, book) = storage_with_book().await;
        s.delete_book(book).await.unwrap();
        let answers = s
            .upsert_imported_highlights(book, &marks(3, "Prelude"))
            .await
            .unwrap();
        assert_eq!(answers.len(), 3);
        assert!(
            answers
                .iter()
                .all(|a| matches!(a, Err(EngineError::NotFound(_)))),
            "{answers:?}"
        );
    }

    /// Highlights written over several transactions answer as one by one would: every one stored
    /// once, then found unchanged, then updated where its text changed, each answer in order.
    #[tokio::test]
    async fn highlights_written_in_batches_answer_as_one_by_one() {
        let (s, book) = storage_with_book().await;
        let n = 2 * IMPORT_BATCH + 3;
        let first = s
            .upsert_imported_highlights(book, &marks(n, "Prelude"))
            .await
            .unwrap();
        assert_eq!(tally(&first), (n, 0, 0));
        let again = s
            .upsert_imported_highlights(book, &marks(n, "Prelude"))
            .await
            .unwrap();
        assert_eq!(tally(&again), (0, 0, n));
        let mut changed = marks(n, "Prelude");
        changed[IMPORT_BATCH].text = "Finale".into();
        let third = s.upsert_imported_highlights(book, &changed).await.unwrap();
        assert_eq!(tally(&third), (0, 1, n - 1));
        for (answer, earlier) in third.iter().zip(&first) {
            let (ImportedOutcome::Inserted(was), Ok(now)) = (earlier.as_ref().unwrap(), answer)
            else {
                panic!("{earlier:?} {answer:?}");
            };
            let (ImportedOutcome::Updated(id) | ImportedOutcome::Unchanged(id)) = now else {
                panic!("{now:?}");
            };
            assert_eq!(was, id);
        }
        let stored = s
            .imported_highlights(book, HighlightOrigin::Preview)
            .await
            .unwrap();
        assert_eq!(stored.len(), n);
        assert_eq!(stored[IMPORT_BATCH].text, "Finale");
    }

    /// One highlight that cannot be stored answers so and writes nothing; the rest of its batch
    /// and the batches after it are written.
    #[tokio::test]
    async fn a_highlight_that_cannot_be_stored_leaves_the_rest_written() {
        let (s, book) = storage_with_book().await;
        let mut all = marks(IMPORT_BATCH + 2, "Prelude");
        all[3].origin = HighlightOrigin::User;
        let answers = s.upsert_imported_highlights(book, &all).await.unwrap();
        assert!(matches!(answers[3], Err(EngineError::InvalidInput(_))));
        assert!(answers.iter().enumerate().all(|(i, a)| i == 3 || a.is_ok()));
        let stored = s
            .imported_highlights(book, HighlightOrigin::Preview)
            .await
            .unwrap();
        assert_eq!(stored.len(), IMPORT_BATCH + 1);
    }

    /// Rows removed in batches are removed as one by one: those with something of the reader's
    /// stay.
    #[tokio::test]
    async fn rows_removed_in_batches_keep_what_the_reader_added() {
        let (s, book) = storage_with_book().await;
        let n = IMPORT_BATCH + 5;
        let ids: Vec<i64> = s
            .upsert_imported_highlights(book, &marks(n, "Prelude"))
            .await
            .unwrap()
            .into_iter()
            .map(|a| match a.unwrap() {
                ImportedOutcome::Inserted(id) => id,
                other => panic!("{other:?}"),
            })
            .collect();
        let annotated = ids[IMPORT_BATCH + 1];
        sqlx::query("UPDATE highlights SET annotation = 'Dorothea' WHERE id = ?")
            .bind(annotated)
            .execute(s.pool())
            .await
            .unwrap();
        let removed = s.remove_imported_highlight_rows(&ids).await.unwrap();
        assert_eq!(removed.iter().filter(|&&r| !r).count(), 1);
        assert!(!removed[IMPORT_BATCH + 1]);
        let left = s
            .imported_highlights(book, HighlightOrigin::Preview)
            .await
            .unwrap();
        assert_eq!(left.iter().map(|h| h.id).collect::<Vec<_>>(), [annotated]);
    }

    #[tokio::test]
    async fn a_refresh_changes_the_words_and_keeps_a_newer_builds_position() {
        let (s, book) = storage_with_book().await;
        let mut h = ImportedHighlight::new(HighlightOrigin::Preview, "x", "words");
        h.pos_kind = Some(PosKind::PdfRect);
        h.pos0 = Some("p4:h:1,2".into());
        h.pos1 = Some("old".into());
        let id = s.upsert_imported_highlight(book, &h).await.unwrap().id();
        sqlx::query(
            "UPDATE highlights SET pos_kind = 'pdf_quad', pos0 = 'q1:0.1', pos1 = 'v2' WHERE id = ?",
        )
        .bind(id)
        .execute(s.pool())
        .await
        .unwrap();

        h.text = "words, corrected".into();
        assert_eq!(
            s.preview_imported_highlight(book, &h).await.unwrap(),
            Some(ImportedOutcome::Updated(id))
        );
        assert_eq!(
            s.upsert_imported_highlight(book, &h).await.unwrap(),
            ImportedOutcome::Updated(id)
        );
        let (text, kind, pos0, pos1): (String, String, String, String) =
            sqlx::query_as("SELECT text, pos_kind, pos0, pos1 FROM highlights WHERE id = ?")
                .bind(id)
                .fetch_one(s.pool())
                .await
                .unwrap();
        assert_eq!(
            (text.as_str(), kind.as_str(), pos0.as_str(), pos1.as_str()),
            ("words, corrected", "pdf_quad", "q1:0.1", "v2")
        );
        assert_eq!(
            s.upsert_imported_highlight(book, &h).await.unwrap(),
            ImportedOutcome::Unchanged(id)
        );
    }
}
