//! Which tables sync between a reader's devices, and how, declared for the fongo-sync kernel.
//!
//! The kernel captures writes by trigger and merges changes field by field. A table not named
//! here stays on this device.
//!
//! Left out for now:
//! - `settings`: some keys belong to one machine, and the kernel cannot sync only some rows.
//! - `device_books`: its key column is not declared NOT NULL, which a natural key needs.
//! - `annotation_alternatives`: not yet decided whether set-aside annotations travel.

use std::collections::BTreeSet;
use std::path::Path;

use fongo_sync_client::protocol::LibraryId;
use fongo_sync_client::{Apply, Error as ClientError, Pace, merge_applied};
use fongo_sync_sqlite::core::{Change, Strategy};
use fongo_sync_sqlite::{
    Applied, Collected, Collection, Fetch, Installed, LocalDefault, Registry, Replica,
};
use sqlx::SqliteConnection;

use crate::error::{EngineError, Result};
use crate::storage::{Arrived, Storage, clashes, same_items, synced};

#[expect(clippy::too_many_lines)]
pub(crate) fn registry() -> Result<Registry> {
    Registry::new(vec![
        Collection::minted("books", "books", "id")
            .field("title")
            .field("authors")
            .field("translators")
            .field("publisher")
            .field("publish_year")
            .field("first_published")
            .field("language")
            .field("isbn_10")
            .field("isbn_13")
            .field("openlibrary_key")
            .field("googlebooks_id")
            .field("cover_url")
            .field("page_count")
            .field("description")
            .field("first_sentence")
            .field("subjects")
            .field("series")
            .field("series_index")
            .field("created_at")
            .field_with("last_modified", Strategy::Max)
            // Covers no provider can give back; every device fetches them unasked.
            .file_fetched("reader_cover", Fetch::Automatic)
            .file_fetched("file_cover", Fetch::Automatic)
            // A row's fields are sent in this order, and a device may catch up between two: a
            // removal's token goes first (`removals::keep_folds_shown`).
            .field("removal_token")
            .field("removed_at")
            .field("held_isbn")
            .field("rescued_from")
            .field("kind")
            .identity(&["isbn_13"])
            .identity(&["isbn_10"])
            .together(&["series", "series_index"])
            .local_dependent("book_files", "book_id")
            .local_dependent("device_books", "book_id")
            .local_dependent("cover_backfill", "book_id")
            .local_dependent("book_removals", "book_id")
            .local_dependent("removal_notices", "book_id")
            .local_dependent("item_suggestions", "book_id")
            .local_dependent("item_candidates", "book_id"),
        Collection::minted("rating_scales", "rating_scales", "id")
            .field("name")
            .field("min")
            .field("max")
            .field("step")
            .field("created_at")
            .field("is_default")
            .identity(&["name"]),
        Collection::minted("copies", "copies", "id")
            .owner("book_id", "books")
            .field("form")
            .field("tenure")
            .field("have_now")
            .field("from_whom")
            .field("app")
            .field("location")
            .field("started_at")
            .field("due_at")
            .field("ended_at")
            .field("lent_to")
            .field("unreadable")
            .field("note")
            .field("learned_from")
            .field("created_at")
            .field_with("updated_at", Strategy::Max)
            .local_dependent("copy_places", "copy_id"),
        Collection::minted("readings", "readings", "id")
            .owner("book_id", "books")
            .field("started_at")
            .field("finished_at")
            .field("status")
            .field("source")
            .field("current_page")
            .field("ko_status")
            .field("ko_percent")
            .field("ko_rating")
            .field("put_down_at")
            .field("created_at")
            .field_with("last_modified", Strategy::Max)
            .reference("card_highlight_id", "highlights")
            .together(&["status", "finished_at", "put_down_at"]),
        Collection::minted("highlights", "highlights", "id")
            .owner("book_id", "books")
            .reference("reading_id", "readings")
            .reference("copy_id", "copies")
            .field("text")
            .field("chapter")
            .field("page")
            .field("pos0")
            .field("pos1")
            .field("ko_datetime")
            .field("color")
            .field("origin_note")
            .field("last_seen_origin_note")
            .field("annotation")
            .field("source")
            .field("origin")
            .field("origin_id")
            .field("pos_kind")
            .field("text_unavailable")
            .field("identity_hash")
            .field("created_at")
            .field("page_label")
            .field("mark")
            .field("ko_datetime_updated")
            .identity(&["book_id", "identity_hash"])
            // A highlight's words and place are one version of it: two devices that each moved
            // its boundaries keep one device's whole, never one's start with the other's words.
            .together(&[
                "text",
                "pos0",
                "pos1",
                "pos_kind",
                "identity_hash",
                "ko_datetime_updated",
            ])
            .local_dependent("annotation_alternatives", "highlight_id"),
        Collection::minted("notes", "notes", "id")
            .reference("book_id", "books")
            .reference("highlight_id", "highlights")
            .reference("reading_id", "readings")
            .field("file_path")
            .field("title")
            .field("kind")
            .field("page")
            .field("location")
            .field("created_at")
            .identity(&["file_path"])
            .local_default("last_modified", LocalDefault::Sql("unixepoch()".into()))
            .local_dependent("note_links", "from_note")
            .local_dependent("note_links", "to_note")
            .local_dependent("note_blocks", "note_id")
            .local_dependent("note_links_due", "note_id"),
        Collection::natural("note_bodies", "note_bodies", &["note_id"])
            .owner("note_id", "notes")
            .field_reporting_conflicts("body"),
        Collection::minted("flashcards", "flashcards", "id")
            .owner("book_id", "books")
            .owner("highlight_id", "highlights")
            .field("word")
            .field("context")
            .field_with("exported", Strategy::Max)
            .field("created_at")
            .identity(&["book_id", "word"]),
        Collection::natural("citations", "citations", &["note_id", "highlight_id"])
            .owner("note_id", "notes")
            .owner("highlight_id", "highlights")
            .field("created_at"),
        Collection::natural("review_ratings", "review_ratings", &["note_id"])
            .owner("note_id", "notes")
            .reference("scale_id", "rating_scales")
            .field("value"),
        Collection::natural("rating_map", "rating_map", &["scale_id", "value"])
            .owner("scale_id", "rating_scales")
            .field("value")
            .field("goodreads"),
        Collection::natural("book_tags", "book_tags", &["book_id", "tag", "source"])
            .owner("book_id", "books")
            .field("tag")
            .field("source")
            .field("raw"),
        Collection::natural("external_ids", "external_ids", &["source", "external_id"])
            .field("source")
            .field("external_id")
            .owner("book_id", "books")
            .field("created_at"),
        Collection::natural(
            "field_provenance",
            "field_provenance",
            &["book_id", "field"],
        )
        .owner("book_id", "books")
        .field("field")
        .field("source")
        .field("fetched_at"),
        Collection::natural(
            "reading_events",
            "reading_events",
            &["book_id", "day", "source"],
        )
        .owner("book_id", "books")
        .reference("reading_id", "readings")
        .field("day")
        .field("source")
        .field("minutes")
        .field("pages")
        .field_with("confidence", Strategy::Max)
        .field("created_at"),
        Collection::minted("book_lists", "book_lists", "id")
            .field("name")
            .field("description")
            .field("source")
            .field("source_ref")
            .field("created_at")
            .field_with("updated_at", Strategy::Max),
        Collection::natural(
            "book_list_entries",
            "book_list_entries",
            &["list_id", "book_id"],
        )
        .owner("list_id", "book_lists")
        .owner("book_id", "books")
        .field("position")
        .field("note")
        .field("added_at"),
        Collection::natural("dismissed_shelves", "dismissed_shelves", &["source", "tag"])
            .field("source")
            .field("tag")
            .field("dismissed_at"),
        Collection::minted("not_duplicates", "not_duplicates", "id")
            .owner("copy_a", "copies")
            .owner("copy_b", "copies")
            .owner("reading_a", "readings")
            .owner("reading_b", "readings")
            .owner("book_a", "books")
            .owner("book_b", "books")
            .field("created_at")
            .identity(&["copy_a", "copy_b"])
            .identity(&["reading_a", "reading_b"])
            .identity(&["book_a", "book_b"]),
        // A book file's bytes are fetched only when the reader asks for them on a device.
        Collection::minted("store_files", "store_files", "id")
            .reference("book_id", "books")
            .field("format")
            .field("sha256")
            .field("size")
            .field("original_name")
            .field("added_at")
            .file_fetched("content", Fetch::OnDemand)
            .identity(&["book_id", "sha256"])
            .local_dependent("store_file_places", "file_id")
            .local_dependent("store_file_asks", "file_id"),
        Collection::natural("device_names", "device_names", &["device_id"])
            .field("device_id")
            .field("name"),
        // Says that a book's deletion is a removal for good, not a fold.
        Collection::natural("books_gone", "books_gone", &["book"])
            .field("book")
            .field("at"),
        Collection::natural(
            "item_identifiers",
            "item_identifiers",
            &["book_id", "scheme", "value"],
        )
        .owner("book_id", "books")
        .field("scheme")
        .field("value")
        .field("source")
        .field("created_at")
        .together(&["source", "created_at"]),
        // Folds of a book, and the folds each removal of it knew of: see `removals::keep_folds_shown`.
        Collection::natural("book_folds", "book_folds", &["book_id", "mark"])
            .owner("book_id", "books")
            .field("mark"),
        Collection::natural(
            "book_removal_knew",
            "book_removal_knew",
            &["book_id", "removal_token", "mark"],
        )
        .owner("book_id", "books")
        .field("removal_token")
        .field("mark"),
        // A value travels with who gave it, or another device's `user` could guard a provider's.
        Collection::natural("item_fields", "item_fields", &["book_id", "field"])
            .owner("book_id", "books")
            .field("field")
            .field("value")
            .field("source")
            .field("fetched_at")
            .together(&["value", "source", "fetched_at"]),
        // The reader's say orders against the reader's acts elsewhere, never against a provider's.
        Collection::natural(
            "item_reader_values",
            "item_reader_values",
            &["book_id", "field"],
        )
        .owner("book_id", "books")
        .field("field")
        .field("value")
        .field("set_at")
        .together(&["value", "set_at"]),
        // Owned by both items: either one removed for good takes the tie with it.
        Collection::natural(
            "item_relations",
            "item_relations",
            &["book_id", "relation", "other_id", "source"],
        )
        .owner("book_id", "books")
        .field("relation")
        .owner("other_id", "books")
        .field("position")
        .field("locator")
        .field("source")
        .field("created_at")
        .together(&["position", "locator"]),
        // Permanent references: each goes with the row it names, through folds of that row too.
        Collection::natural("item_refs", "item_refs", &["ref"])
            .field("ref")
            .owner("book_id", "books")
            .field("created_at"),
        Collection::natural("passage_refs", "passage_refs", &["ref"])
            .field("ref")
            .owner("highlight_id", "highlights")
            .field("created_at"),
        Collection::natural("note_refs", "note_refs", &["ref"])
            .field("ref")
            .owner("note_id", "notes")
            .field("created_at"),
        Collection::natural("list_refs", "list_refs", &["ref"])
            .field("ref")
            .owner("list_id", "book_lists")
            .field("created_at"),
        Collection::natural("folded_refs", "folded_refs", &["ref", "into_ref"])
            .field("ref")
            .field("into_ref")
            .field("created_at"),
    ])
    .map_err(kernel)
}

pub(crate) fn replica() -> Result<Replica> {
    Ok(Replica::new(registry()?))
}

/// The replica of a build whose registry had only the collections whose tables exist here: an
/// older build's, for a library not yet migrated to the tables later collections need.
#[cfg(test)]
pub(crate) async fn replica_of_tables(conn: &mut SqliteConnection) -> Replica {
    let tables: Vec<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table'")
            .fetch_all(&mut *conn)
            .await
            .unwrap();
    let collections = registry()
        .unwrap()
        .collections()
        .iter()
        .filter(|c| tables.contains(&c.table))
        .cloned()
        .collect();
    replica_of_columns(conn, collections).await
}

/// The replica of `collections` with only the fields, sets of fields written together and local
/// dependents whose columns and tables exist here, as an older build declared them.
#[cfg(test)]
pub(crate) async fn replica_of_columns(
    conn: &mut SqliteConnection,
    mut collections: Vec<Collection>,
) -> Replica {
    let tables: Vec<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table'")
            .fetch_all(&mut *conn)
            .await
            .unwrap();
    collections.retain(|c| tables.contains(&c.table));
    for c in &mut collections {
        let columns: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info(?)")
            .bind(&c.table)
            .fetch_all(&mut *conn)
            .await
            .unwrap();
        c.fields.retain(|f| columns.contains(&f.name));
        // A set naming a column this library lacks came with that column: no older build had it.
        c.together
            .retain(|set| set.iter().all(|f| columns.contains(f)));
        c.local_dependents.retain(|(t, _)| tables.contains(t));
    }
    Replica::new(Registry::new(collections).unwrap())
}

/// The id in sync of book `id`, in hex, where the library syncs and the book has been collected.
pub(crate) async fn book_gid(conn: &mut SqliteConnection, id: i64) -> Result<Option<String>> {
    if !installed(&mut *conn).await? {
        return Ok(None);
    }
    Ok(replica()?
        .gid_of(conn, "books", id)
        .await
        .map_err(kernel)?
        .map(|g| g.to_hex()))
}

/// The book here that holds the book known in sync as `gid` (in hex), or a book it was folded
/// into; `None` where the library does not sync or no row holds it.
pub(crate) async fn book_of_gid(conn: &mut SqliteConnection, gid: &str) -> Result<Option<i64>> {
    row_of_gid(conn, "books", gid).await
}

/// The highlight here that holds the highlight known in sync as `gid` (in hex), or one it was
/// folded into; `None` where the library does not sync or no row holds it.
pub(crate) async fn highlight_of_gid(
    conn: &mut SqliteConnection,
    gid: &str,
) -> Result<Option<i64>> {
    row_of_gid(conn, "highlights", gid).await
}

async fn row_of_gid(
    conn: &mut SqliteConnection,
    collection: &str,
    gid: &str,
) -> Result<Option<i64>> {
    let Some(gid) = fongo_sync_sqlite::core::Gid::from_hex(gid) else {
        return Ok(None);
    };
    if !installed(&mut *conn).await? {
        return Ok(None);
    }
    let key = replica()?
        .key_for_gid(conn, collection, gid)
        .await
        .map_err(kernel)?;
    Ok(key.as_deref().and_then(|k| {
        serde_json::from_str::<Vec<serde_json::Value>>(k)
            .ok()?
            .first()?
            .as_i64()
    }))
}

/// Whether highlight `id` is the one known in sync as `gid` (in hex). True where sync is not
/// installed, so there is nothing to tell them apart by.
pub(crate) async fn highlight_carries(
    conn: &mut SqliteConnection,
    id: i64,
    gid: &str,
) -> Result<bool> {
    if !installed(&mut *conn).await? {
        return Ok(true);
    }
    let carried = replica()?
        .gid_of(conn, "highlights", id)
        .await
        .map_err(kernel)?;
    Ok(carried.is_some_and(|g| g.to_hex().eq_ignore_ascii_case(gid)))
}

/// [`book_gid`] of each of `ids` that has one.
pub(crate) async fn book_gids(
    conn: &mut SqliteConnection,
    ids: &[i64],
) -> Result<std::collections::HashMap<i64, String>> {
    let mut out = std::collections::HashMap::new();
    if ids.is_empty() || !installed(&mut *conn).await? {
        return Ok(out);
    }
    let replica = replica()?;
    for &id in ids {
        if let Some(gid) = replica
            .gid_of(&mut *conn, "books", id)
            .await
            .map_err(kernel)?
        {
            out.insert(id, gid.to_hex());
        }
    }
    Ok(out)
}

/// Whether sync was ever installed on this database: whether any of the kernel's tables are
/// here, of whatever layout, all of them or not. Asked before anything writes to it.
pub(crate) async fn installed(conn: &mut SqliteConnection) -> Result<bool> {
    let state = fongo_sync_sqlite::installed_state(conn)
        .await
        .map_err(kernel)?;
    Ok(state != Installed::Absent)
}

/// Most changes one apply is given. Half the kernel's default: its time per apply follows rows
/// more than changes, and 4,000 changes of note bodies held the write lock for about a second in
/// a library of 50,000 books.
const PACE_APPLY: usize = 2_000;

/// Changes the applies of a sync's first round are given at most, before one has been timed:
/// 2,000 changes of one book's 20,000 highlights took 0.5 to 1.2 s.
const PACE_APPLY_FIRST: usize = 200;

/// Most changes this device seals into one envelope, which a receiver applies whole in one
/// transaction: an envelope of 1,000 changes of highlights took 0.4 s to apply, and one of 250
/// up to 0.28 s.
const SEAL: u32 = 200;

/// Most rows one step of collecting local writes takes, which bounds each transaction of turning
/// sync on over a library and of a sync after much was written offline. Half the kernel's
/// default: over 10,000 books each with a highlight and a note, a step of 1,000 rows held the
/// write lock for up to 0.57 s, of 500 up to 0.40 s and of 250 up to 0.33 s, while the whole took
/// 10% and then 25% longer; the other writers' worst waits, 1 to 4 s, did not clearly shorten
/// below 500.
pub(crate) const PACE_COLLECT: usize = 500;

/// Rows a sync's step of collecting takes at least, and its first, before one has been timed: a
/// step of 500 rows of one book's 20,000 highlights took 1.3 to 3.3 s. Not fewer, as part of a
/// step's time is the same however few rows it takes: on a kernel where one row took 0.1 s,
/// steps of one row would have taken half an hour over 10,000.
const PACE_COLLECT_LEAST: usize = 25;

/// How long one transaction of a sync's collecting or applying is to hold the write lock: each
/// step takes as many rows, and each round's applies as many changes, as the last one took this
/// long for. Well below the pace's hold, as a row can take four times as long as the one before:
/// steps fitted to 150 ms held the lock past 250 ms one time in sixteen.
const STEP_HOLD: std::time::Duration = std::time::Duration::from_millis(100);

/// How many of what took `took` for `done` fit in [`STEP_HOLD`]: at most twice `now`, so one
/// quick step cannot make the next too long, and from `least` to `most`.
fn fitting(
    done: usize,
    took: std::time::Duration,
    now: usize,
    (least, most): (usize, usize),
) -> usize {
    if done == 0 {
        return now;
    }
    let each = took.as_nanos() / done as u128;
    let fit = usize::try_from(STEP_HOLD.as_nanos() / each.max(1)).unwrap_or(usize::MAX);
    fit.min(now.saturating_mul(2)).clamp(least, most)
}

/// How many times one settle gives up rows that keep held rows out and tries those again. What
/// still waits after that is reported held and tried by the next settle.
const SETTLE_ROUNDS: usize = 4;

/// Applies what a sync receives and, once a pull has read the whole log, settles clashes: the
/// engine's side of the kernel client's [`Apply`].
///
/// Everything it does happens in the database, in the transaction the client hands it. Nothing
/// is left to do after the commit: covers to fetch and cover files no book uses are read from
/// the database once a sync succeeds ([`after_sync`]), so a failed, cancelled or interrupted
/// sync loses nothing. The receiver keeps nothing between calls, so an apply the client repeats
/// after a rollback starts from what the database holds.
#[derive(Default)]
pub(crate) struct Receiver {
    /// The vault, to check received notes' file paths against; without one, only their text is.
    pub(crate) vault: Option<std::path::PathBuf>,
    /// [`Pace::held`] for the next sync: how long the one just before it held the write lock.
    pub(crate) held: std::time::Duration,
    /// Rows the applies and steps brought in or changed so that they may be alike another, asked
    /// about once the sync is done. Only ever added to: an apply repeated after a rollback brings
    /// in the same rows again.
    pub(crate) arrived: Arrived,
    /// Books that remain of pairs made one because they share an identifier, whose stored files
    /// follow them once the sync is done. Only ever added to, as `arrived`.
    pub(crate) joined: BTreeSet<i64>,
    /// Cover files those joins left no book naming, removed once the sync is done.
    pub(crate) orphaned_covers: Vec<String>,
    /// Seconds this device's clock for removals runs ahead of the wall clock: the engine's own,
    /// which tests move.
    pub(crate) clock_ahead: i64,
    /// Whether an apply or a step wrote rows here, or books were made one.
    pub(crate) wrote: report::Wrote,
    /// Rows the next step of collecting takes, and changes the next round's applies are given at
    /// most, by how long the last took; 0 before one has.
    step_rows: usize,
    apply_changes: usize,
    #[cfg(test)]
    pub(crate) faults: Faults,
}

/// Failures a test makes the receiver suffer.
#[cfg(test)]
#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each fault is switched on alone"
)]
pub(crate) struct Faults {
    /// Fail this many applies that were given changes, after doing their work.
    pub(crate) fail_applies: usize,
    /// End the client's transaction inside a savepoint of the receiver's own, once.
    pub(crate) end_transaction: bool,
    /// As `end_transaction`, then take the write lock in a transaction nothing will end, once.
    pub(crate) hold_write_lock: bool,
    /// Never return from an apply that was given changes, once its writes are made.
    pub(crate) hang: bool,
    /// Panic in an apply that was given changes, once its writes are made.
    pub(crate) panic: bool,
    /// Fail once a pull has read the whole log, after its applies committed.
    pub(crate) fail_caught_up: bool,
    /// Fail once every round of a sync is done, before its outcome is read.
    pub(crate) fail_after_rounds: bool,
    /// Where to record, for each apply, the time in the kernel's apply and in the repair.
    pub(crate) timings: Option<std::sync::Arc<std::sync::Mutex<Vec<Timing>>>>,
    /// Where to record, for the step of installing before each round and each step of
    /// collecting the client asks for, the same, and what the step did.
    pub(crate) steps: Option<std::sync::Arc<std::sync::Mutex<Vec<Steps>>>>,
    /// Rows a step of collecting takes, in place of [`PACE_COLLECT`].
    pub(crate) collect: Option<usize>,
    /// Where to record each time the client calls [`Apply::between`].
    pub(crate) gaps: Option<std::sync::Arc<std::sync::Mutex<Vec<std::time::Instant>>>>,
    /// Where to record, for each round of one [`crate::Engine::sync_now`], how long the round
    /// before it held the write lock since it last paused.
    pub(crate) paces: Option<std::sync::Arc<std::sync::Mutex<Vec<std::time::Duration>>>>,
    /// Called inside the first apply that is given changes, with its transaction open.
    pub(crate) in_first_apply: Option<Box<dyn FnOnce() + Send>>,
    /// Awaited in the first gap between transactions after `in_first_apply` was called.
    pub(crate) after_first_apply:
        Option<std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>>,
    /// The pace, in place of the engine's; its `held` is the receiver's own.
    pub(crate) pace: Option<Pace>,
}

/// One step of collecting: how long it took, and what it did.
#[cfg(test)]
pub(crate) type Steps = (Timing, Collected);

/// One apply: when it ran, what it was given, and the time it spent in the kernel (with any
/// give-way rounds) and in the repair.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timing {
    #[cfg(test)]
    pub(crate) started: std::time::Instant,
    #[cfg(test)]
    pub(crate) ended: std::time::Instant,
    #[cfg(test)]
    pub(crate) changes: usize,
    pub(crate) kernel: std::time::Duration,
    pub(crate) repair: std::time::Duration,
    pub(crate) touched: usize,
}

impl Apply for Receiver {
    async fn apply(
        &mut self,
        conn: &mut SqliteConnection,
        replica: &Replica,
        changes: &[Change],
    ) -> std::result::Result<Applied, ClientError> {
        let vault = self.vault.as_deref();
        let (applied, timing, here) =
            apply_and_repair(conn, replica, changes, false, vault, self.now()).await?;
        self.applied(changes.len(), &timing);
        self.wrote.set(!applied.touched.is_empty());
        self.arrived.extend(here.arrived);
        tracing::debug!(
            kernel_ms = timing.kernel.as_millis() as u64,
            repair_ms = timing.repair.as_millis() as u64,
            touched = timing.touched,
            "applied what a sync received"
        );
        #[cfg(test)]
        if let Some(timings) = &self.faults.timings {
            timings.lock().unwrap().push(timing);
        }
        #[cfg(test)]
        if !changes.is_empty()
            && let Some(first) = self.faults.in_first_apply.take()
        {
            first();
        }
        #[cfg(test)]
        self.suffer(conn, !changes.is_empty()).await?;
        Ok(applied)
    }

    /// Takes as many rows as the last step's time says fit, which can be more than the pace the
    /// round began with.
    async fn collect(
        &mut self,
        conn: &mut SqliteConnection,
        replica: &Replica,
        _rows: usize,
    ) -> std::result::Result<Collected, ClientError> {
        let (collected, timing, arrived) = step_and_repair(
            conn,
            replica,
            Step::Collect,
            self.collect_rows(),
            self.vault.as_deref(),
            self.now(),
        )
        .await?;
        self.collected(collected.rows, &timing);
        self.arrived.extend(arrived);
        tracing::debug!(
            kernel_ms = timing.kernel.as_millis() as u64,
            repair_ms = timing.repair.as_millis() as u64,
            rows = collected.rows,
            touched = timing.touched,
            "collected a step of local writes"
        );
        #[cfg(test)]
        if let Some(steps) = &self.faults.steps {
            steps.lock().unwrap().push((timing, collected.clone()));
        }
        Ok(collected)
    }

    async fn caught_up(
        &mut self,
        conn: &mut SqliteConnection,
        replica: &Replica,
    ) -> std::result::Result<Option<Applied>, ClientError> {
        #[cfg(test)]
        if std::mem::take(&mut self.faults.fail_caught_up) {
            return Err(application(EngineError::Other("injected failure".into())));
        }
        let (applied, _, here) =
            apply_and_repair(conn, replica, &[], true, self.vault.as_deref(), self.now()).await?;
        self.wrote
            .set(!applied.touched.is_empty() || here.joined.joined > 0);
        self.arrived.extend(here.arrived);
        self.joined.extend(here.joined.remains);
        self.orphaned_covers.extend(here.joined.orphaned_covers);
        Ok(Some(applied))
    }

    #[cfg(test)]
    async fn between(
        &mut self,
        _conn: &mut SqliteConnection,
    ) -> std::result::Result<(), ClientError> {
        if let Some(gaps) = &self.faults.gaps {
            gaps.lock().unwrap().push(std::time::Instant::now());
        }
        if self.faults.in_first_apply.is_none()
            && let Some(gap) = self.faults.after_first_apply.take()
        {
            gap.await;
        }
        Ok(())
    }

    /// The kernel keeps each apply's conflicts in the transaction that applied them, so a sync
    /// that fails after its applies, or a restart, loses none: the next sync that succeeds
    /// reports them.
    fn keeps_conflicts(&self) -> bool {
        true
    }

    fn pace(&self) -> Pace {
        #[cfg(test)]
        if let Some(pace) = self.faults.pace {
            return Pace {
                held: self.held,
                ..pace
            };
        }
        Pace {
            apply: self.apply_changes(),
            collect: self.collect_rows(),
            seal: SEAL,
            held: self.held,
            ..Pace::default()
        }
    }
}

impl Receiver {
    /// This device's time for removals, in unix seconds.
    pub(crate) fn now(&self) -> i64 {
        crate::storage::now_unix() + self.clock_ahead
    }

    /// [`Pace::collect`], and the rows the next step of collecting takes.
    pub(crate) fn collect_rows(&self) -> usize {
        #[cfg(test)]
        if let Some(rows) = self.faults.collect {
            return rows;
        }
        if self.step_rows == 0 {
            PACE_COLLECT_LEAST
        } else {
            self.step_rows
        }
    }

    /// [`Pace::apply`].
    fn apply_changes(&self) -> usize {
        if self.apply_changes == 0 {
            PACE_APPLY_FIRST
        } else {
            self.apply_changes
        }
    }

    /// A step of collecting took `timing` over `rows` rows.
    pub(crate) fn collected(&mut self, rows: usize, timing: &Timing) {
        self.step_rows = fitting(
            rows,
            timing.kernel + timing.repair,
            self.collect_rows(),
            (PACE_COLLECT_LEAST, PACE_COLLECT),
        );
    }

    /// An apply took `timing` over `changes` changes.
    fn applied(&mut self, changes: usize, timing: &Timing) {
        self.apply_changes = fitting(
            changes,
            timing.kernel + timing.repair,
            self.apply_changes(),
            (1, PACE_APPLY),
        );
    }
}

#[cfg(test)]
impl Receiver {
    async fn suffer(
        &mut self,
        conn: &mut SqliteConnection,
        received: bool,
    ) -> std::result::Result<(), ClientError> {
        use sqlx::Connection;

        let hold = std::mem::take(&mut self.faults.hold_write_lock);
        if std::mem::take(&mut self.faults.end_transaction) || hold {
            let mut own = conn.begin().await?;
            sqlx::query("ROLLBACK").execute(&mut *own).await?;
            std::mem::forget(own);
        }
        if hold {
            sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
        }
        if received && self.faults.hang {
            std::future::pending::<()>().await;
        }
        assert!(!(received && self.faults.panic), "injected panic");
        if received && self.faults.fail_applies > 0 {
            self.faults.fail_applies -= 1;
            return Err(application(EngineError::Other("injected failure".into())));
        }
        Ok(())
    }
}

/// Notes files for the kernel in a transaction that takes the write lock when it begins: the
/// kernel begins its own deferred, which fails at once while another connection writes.
pub(crate) async fn note_files(
    conn: &mut SqliteConnection,
    library: LibraryId,
    changes: &fongo_sync_client::sqlite::FileChanges,
    at: u64,
) -> Result<()> {
    let mut tx = crate::storage::begin::write_on(conn).await?;
    fongo_sync_client::note_files(&mut tx, library, changes, at)
        .await
        .map_err(session::engine_error)?;
    tx.commit().await?;
    Ok(())
}

/// Applies `changes` (none, to retry held rows and collect local writes) and brings up to date
/// what this device derives from the rows that wrote, so no read sees a remote row without it.
/// With `give_way`, rows here that lose a clash with a held row are given up
/// ([`clashes::give_way`]) and the held rows tried again; that must happen only once a pull has
/// read the whole log, never between pages, because a clash decided on part of what another
/// device sent may be one its later changes already ended. Then, too, books sharing an
/// identifier are made one ([`same_items`]); the books that remain of them are returned.
async fn apply_and_repair(
    conn: &mut SqliteConnection,
    replica: &Replica,
    changes: &[Change],
    give_way: bool,
    vault: Option<&Path>,
    now: i64,
) -> std::result::Result<(Applied, Timing, AppliedHere), ClientError> {
    as_remote(conn, async |conn| {
        apply_and_repair_marked(conn, replica, changes, give_way, vault, now).await
    })
    .await
}

/// Runs `step` with every write it makes told in the event log as another device's, and closes
/// what it wrote with one `applied` event. All of it is in the caller's transaction, so a
/// rollback takes the events and the mark with the writes. Where the step ended the transaction,
/// the close is marked uncertain and the step fails, to be tried again.
async fn as_remote<T>(
    conn: &mut SqliteConnection,
    step: impl AsyncFnOnce(&mut SqliteConnection) -> std::result::Result<T, ClientError>,
) -> std::result::Result<T, ClientError> {
    use crate::storage::events;

    let before = events::last_seq(conn).await.map_err(application)?;
    events::mark_remote(conn, true).await.map_err(application)?;
    let done = step(&mut *conn).await;
    if let Some(before) = before
        && !events::marked_remote(conn).await.unwrap_or(false)
    {
        let _ = events::mark_applied(conn, before, true).await;
        return Err(done.err().unwrap_or(ClientError::TransactionEnded));
    }
    if done.is_err() {
        let _ = events::mark_remote(conn, false).await;
        return done;
    }
    if let Some(before) = before {
        events::mark_applied(conn, before, false)
            .await
            .map_err(application)?;
    }
    events::mark_remote(conn, false)
        .await
        .map_err(application)?;
    done
}

/// Fails once the transaction a step runs in has ended, which took the remote mark with it, so
/// the step writes nothing more that would commit on its own.
async fn still_marked(conn: &mut SqliteConnection) -> std::result::Result<(), ClientError> {
    if crate::storage::events::marked_remote(conn)
        .await
        .map_err(application)?
    {
        Ok(())
    } else {
        Err(ClientError::TransactionEnded)
    }
}

async fn apply_and_repair_marked(
    conn: &mut SqliteConnection,
    replica: &Replica,
    changes: &[Change],
    give_way: bool,
    vault: Option<&Path>,
    now: i64,
) -> std::result::Result<(Applied, Timing, AppliedHere), ClientError> {
    let started = std::time::Instant::now();
    synced::watch_covers(conn).await.map_err(application)?;
    let before = crate::storage::removals_before_apply(conn)
        .await
        .map_err(application)?;
    let departing = departures::before(conn, replica, changes, now).await?;
    let mut applied = replica.apply(conn, changes).await?;
    still_marked(conn).await?;
    let mut touched = applied.touched.clone();
    let mut joined = same_items::Joined::default();
    if give_way {
        settle_held(conn, replica, &mut applied, &mut touched).await?;
        // Once everything has arrived: a pair seen on part of the log may be one a later change
        // already joined or told apart.
        joined = same_items::join(conn, None, same_items::OnError::Skip)
            .await
            .map_err(application)?;
        if joined.joined > 0 {
            let again = replica.apply(conn, &[]).await?;
            touched.extend(again.touched.iter().cloned());
            merge_applied(&mut applied, again);
            settle_held(conn, replica, &mut applied, &mut touched).await?;
        }
    }
    if give_way {
        crate::storage::keep_folds_shown(conn)
            .await
            .map_err(application)?;
    }
    let kernel = started.elapsed();
    let repaired = synced::repair(conn, &touched, vault)
        .await
        .map_err(application)?;
    crate::storage::removals_arrived(conn, &touched, &before, now)
        .await
        .map_err(application)?;
    departures::after(conn, &departing, now).await?;
    let contested: Vec<i64> = applied
        .conflicts
        .iter()
        .filter(|c| c.remote_won && c.collection == "note_bodies")
        .filter_map(|c| c.key.as_deref())
        .filter_map(|k| serde_json::from_str::<Vec<i64>>(k).ok()?.first().copied())
        .collect();
    crate::storage::note_bodies_contested(conn, &contested)
        .await
        .map_err(application)?;
    let ended = std::time::Instant::now();
    let timing = Timing {
        #[cfg(test)]
        started,
        #[cfg(test)]
        ended,
        #[cfg(test)]
        changes: changes.len(),
        kernel,
        repair: ended - started - kernel,
        touched: touched.len(),
    };
    let here = AppliedHere {
        arrived: repaired.arrived,
        joined,
    };
    Ok((applied, timing, here))
}

/// What an apply leaves for the rest of the sync.
pub(crate) struct AppliedHere {
    arrived: Arrived,
    /// What joins of books sharing an identifier left: the books that remain, and cover files
    /// no book names any longer.
    joined: same_items::Joined,
}

/// Gives up rows here that lose a clash with a held row ([`clashes::give_way`]) and tries the held
/// rows again, for at most [`SETTLE_ROUNDS`].
async fn settle_held(
    conn: &mut SqliteConnection,
    replica: &Replica,
    applied: &mut Applied,
    touched: &mut Vec<fongo_sync_sqlite::Touched>,
) -> std::result::Result<(), ClientError> {
    for _ in 0..SETTLE_ROUNDS {
        if applied.held.is_empty()
            || !clashes::give_way(conn, replica, &applied.held)
                .await
                .map_err(application)?
        {
            break;
        }
        let again = replica.apply(conn, &[]).await?;
        touched.extend(again.touched.iter().cloned());
        merge_applied(applied, again);
    }
    Ok(())
}

/// Which of the kernel's bounded steps [`step_and_repair`] takes.
#[derive(Clone, Copy)]
pub(crate) enum Step {
    /// [`Replica::install_step`]: installs, or adopts what changed in the registry, then collects.
    Install,
    Collect,
}

/// Takes one bounded step of collecting local writes, in the caller's transaction, and repairs
/// what this device derives from the rows the step wrote, as [`apply_and_repair`] does for an
/// apply: a step can write rows besides collecting them, a merge of entities found to be one
/// or a row held back before that it can write at last.
pub(crate) async fn step_and_repair(
    conn: &mut SqliteConnection,
    replica: &Replica,
    step: Step,
    rows: usize,
    vault: Option<&Path>,
    now: i64,
) -> std::result::Result<(Collected, Timing, Arrived), ClientError> {
    as_remote(conn, async |conn| {
        step_and_repair_marked(conn, replica, step, rows, vault, now).await
    })
    .await
}

async fn step_and_repair_marked(
    conn: &mut SqliteConnection,
    replica: &Replica,
    step: Step,
    rows: usize,
    vault: Option<&Path>,
    now: i64,
) -> std::result::Result<(Collected, Timing, Arrived), ClientError> {
    let started = std::time::Instant::now();
    synced::watch_covers(conn).await.map_err(application)?;
    let collected = match step {
        Step::Install => replica.install_step(conn, rows).await?,
        Step::Collect => replica.collect_step(conn, rows).await?,
    };
    let kernel = started.elapsed();
    let repaired = synced::repair(conn, &collected.touched, vault)
        .await
        .map_err(application)?;
    crate::storage::settle_removals_in(conn, now)
        .await
        .map_err(application)?;
    let ended = std::time::Instant::now();
    let timing = Timing {
        #[cfg(test)]
        started,
        #[cfg(test)]
        ended,
        #[cfg(test)]
        changes: collected.produced,
        kernel,
        repair: ended - started - kernel,
        touched: collected.touched.len(),
    };
    Ok((collected, timing, repaired.arrived))
}

/// How many books a sync hands back to fetch covers for at most.
const COVERS_TO_FETCH: i64 = 100;
/// A cover file younger than this is never swept: a cover is written before its row points at it.
const COVER_SETTLE: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// What a sync hands back besides its report, read from the database as it stands once the sync
/// succeeded, so a sync that failed or was cancelled earlier, or a restart, loses none of it.
#[derive(Debug, Default)]
pub(crate) struct After {
    pub covers_to_fetch: Vec<i64>,
    pub refused_notes: Vec<i64>,
    pub note_files: Option<crate::note_files::NoteFilesOutcome>,
}

/// Removes cover files no book uses and none waits to be sent to `library`, and reads the books
/// whose covers are to be fetched and the notes whose paths are refused.
pub(crate) async fn after_sync(
    storage: &Storage,
    library: LibraryId,
    images_dir: &Path,
    vault: &Path,
) -> Result<After> {
    let kept = crate::images::Kept {
        names: storage.cover_file_names().await?,
        hashes: storage
            .named_covers()
            .await?
            .iter()
            .filter_map(|r| fongo_sync_client::protocol::FileRef::decode(r).ok())
            .map(|f| crate::storage::sha256_hex(&f.hash))
            .chain(storage.queued_to_send(library).await?)
            .collect(),
    };
    let notes = storage.note_files().await?;
    let images_dir = images_dir.to_owned();
    let vault = vault.to_owned();
    let refused_notes = tokio::task::spawn_blocking(move || {
        crate::images::sweep_unused(&images_dir, &kept, COVER_SETTLE)?;
        Ok::<_, EngineError>(refused_notes(&vault, notes))
    })
    .await
    .map_err(|e| EngineError::Other(format!("sweeping covers: {e}")))??;
    Ok(After {
        covers_to_fetch: storage.covers_to_fetch(COVERS_TO_FETCH).await?,
        refused_notes,
        note_files: None,
    })
}

/// Writes notes' files once a sync's rows are in, as [`crate::note_files::bring_in`] does.
/// Never fails: a failure is said in the outcome. `None` when nothing happened.
pub(crate) async fn bring_in_note_files(
    storage: &Storage,
    vault: &Path,
) -> Option<crate::note_files::NoteFilesOutcome> {
    let outcome = match crate::note_files::bring_in(storage, vault).await {
        Ok(outcome) => outcome,
        Err(e) => {
            tracing::warn!(class = ?crate::ErrorClass::from(&e), "work on notes' files stopped");
            crate::note_files::NoteFilesOutcome {
                failed: Some(FilesFailure::Other(e.to_string())),
                ..Default::default()
            }
        }
    };
    (!outcome.is_empty()).then_some(outcome)
}

/// Notes whose path is never resolved to a file: outside the vault, or naming a file another
/// note owns.
fn refused_notes(vault: &Path, notes: Vec<crate::storage::NoteFile>) -> Vec<i64> {
    let owners = crate::storage::file_owners(notes.iter().map(|n| (n.id, n.file_path.as_str())));
    let mut refused: Vec<i64> = notes
        .iter()
        .filter(|n| {
            !owners.contains(&n.id) || crate::notes::note_file(vault, &n.file_path).is_err()
        })
        .map(|n| n.id)
        .collect();
    refused.sort_unstable();
    refused
}

fn application(e: EngineError) -> ClientError {
    ClientError::Application(Box::new(e))
}

/// What a step's client error means, outside a sync.
pub(crate) fn client_error(e: ClientError) -> EngineError {
    unwrap_application(e).unwrap_or_else(|e| match e {
        ClientError::Database(e) => kernel(e),
        e => EngineError::Other(format!("sync: {e}")),
    })
}

/// The engine's error inside a client error a step returned, or the client error as it is.
pub(crate) fn unwrap_application(e: ClientError) -> std::result::Result<EngineError, ClientError> {
    match e {
        ClientError::Application(inner) => match inner.downcast::<EngineError>() {
            Ok(engine) => Ok(*engine),
            Err(other) => Ok(EngineError::Other(format!("sync: {other}"))),
        },
        other => Err(other),
    }
}

/// What arrived from another device, received outside a sync as a test delivers it.
#[cfg(test)]
#[derive(Debug)]
pub(crate) struct Received {
    pub applied: Applied,
    /// Books with a cover URL and no file, as a sync reports them.
    pub covers_to_fetch: Vec<i64>,
}

/// One page of changes from another device, applied as a sync's pull applies it, in a
/// transaction of its own.
#[cfg(test)]
pub(crate) async fn receive(
    storage: &Storage,
    replica: &Replica,
    changes: &[Change],
) -> Result<Received> {
    let mut receiver = Receiver::default();
    in_transaction(storage, async |conn| {
        receiver.apply(conn, replica, changes).await
    })
    .await
}

/// What a sync does once its pull has read the whole log.
#[cfg(test)]
pub(crate) async fn settle_clashes(storage: &Storage, replica: &Replica) -> Result<Received> {
    let mut receiver = Receiver::default();
    in_transaction(storage, async |conn| {
        Ok(receiver.caught_up(conn, replica).await?.unwrap_or_default())
    })
    .await
}

#[cfg(test)]
async fn in_transaction(
    storage: &Storage,
    step: impl AsyncFnOnce(&mut SqliteConnection) -> std::result::Result<Applied, ClientError>,
) -> Result<Received> {
    use sqlx::Connection;

    let mut conn = storage.pool().acquire().await?;
    let mut tx = conn.begin().await?;
    let applied = match step(&mut tx).await {
        Ok(applied) => applied,
        Err(e) => {
            return Err(unwrap_application(e).unwrap_or_else(|e| EngineError::Other(e.to_string())));
        }
    };
    tx.commit().await?;
    drop(conn);
    let covers_to_fetch = storage.covers_to_fetch(COVERS_TO_FETCH).await?;
    Ok(Received {
        applied,
        covers_to_fetch,
    })
}

pub(crate) fn kernel(e: fongo_sync_sqlite::Error) -> EngineError {
    use fongo_sync_sqlite::Error as Kernel;
    match e {
        Kernel::Sql(e) => EngineError::Db(e),
        // Each refuses a database or registry of another version, on every call and before
        // changing anything, until the app is updated. A newer registry is never answered by
        // leaving its fields out: what that version wrote there would be lost.
        Kernel::NewerLayout { .. }
        | Kernel::OlderLayout { .. }
        | Kernel::UnknownLayout { .. }
        | Kernel::FileKind { .. }
        | Kernel::NewerRegistry { .. } => SyncError::SchemaMismatch.into(),
        other => EngineError::Other(format!("sync: {other}")),
    }
}

mod auto;
mod cover_store;
mod departures;
mod devices;
mod file_store;
mod files;
mod hosted;
pub(crate) mod http;
pub(crate) mod identity;
pub(crate) mod ids;
pub(crate) mod keychain;
mod moving;
mod notices;
mod report;
mod session;

pub use files::{
    DropOutcome, FetchOutcome, FileRefusal, FileSync, FileTransfer, FilesFailure, FilesOutcome,
    FilesPaused, LetGo, SyncedFile,
};

pub use auto::{SyncBackoff, SyncDue, SyncIfDue, SyncSchedule};
pub use devices::{
    DeviceProof, SyncDevice, SyncDevices, SyncLibraryStatus, SyncRemoval, SyncStanding,
    default_device_name,
};
pub use hosted::{
    DEFAULT_SERVER, DEFAULT_SITE, HostedLink, HostedLinkAbandoned, HostedLinkStage,
    HostedLinkStarted, HostedLinkStatus,
};
pub use notices::{
    KEPT_PER_KIND as SYNC_NOTICES_PER_KIND, SyncNotice, SyncNoticeMark, SyncStops, SyncTold,
};
pub use report::{SyncArrivals, SyncEnded, SyncRowPlace, SyncRowTooLarge, SyncTitled};
pub(crate) use session::Slot;
pub use session::{
    MovedWork, RecoveryCode, SecretsKept, SyncConflict, SyncError, SyncFeature, SyncOutcome,
    SyncRow, SyncState, SyncStatus,
};

#[cfg(test)]
mod arrivals_tests;
#[cfg(test)]
mod book_fold_tests;
#[cfg(test)]
mod clash_tests;
#[cfg(test)]
mod cover_tests;
#[cfg(test)]
mod devices_tests;
#[cfg(test)]
mod engine_tests;
#[cfg(test)]
mod event_tests;
#[cfg(test)]
mod file_tests;
#[cfg(test)]
mod hosted_tests;
#[cfg(test)]
mod item_tests;
#[cfg(test)]
mod kept_notice_tests;
#[cfg(test)]
mod koreader_tests;
#[cfg(test)]
mod link_tests;
#[cfg(test)]
mod move_tests;
#[cfg(test)]
mod newer_words_tests;
#[cfg(test)]
mod not_duplicates_tests;
#[cfg(test)]
mod note_file_tests;
#[cfg(test)]
mod note_kind_tests;
#[cfg(test)]
mod notice_tests;
#[cfg(test)]
mod part_scenario_tests;
#[cfg(test)]
mod ref_tests;
#[cfg(test)]
mod relation_tests;
#[cfg(test)]
mod removal_tests;
#[cfg(test)]
mod remove_now_tests;
#[cfg(test)]
mod removed_for_good_tests;
#[cfg(test)]
mod replace_tests;
#[cfg(test)]
mod same_bytes_fold_tests;
#[cfg(any(test, feature = "internals"))]
pub mod test_server;
#[cfg(any(test, feature = "internals"))]
pub mod test_site;
#[cfg(test)]
mod upgrade_tests;
#[cfg(test)]
mod zotero_tests;

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use fongo_sync_sqlite::Key;
    use fongo_sync_sqlite::core::Change;
    use sqlx::Row;

    use super::*;
    use crate::storage::Storage;

    async fn fresh() -> Storage {
        Storage::open("sqlite::memory:").await.unwrap()
    }

    /// The fields `sync/registry_fields.txt` records, and those it marks retired.
    fn recorded_fields() -> (BTreeSet<String>, BTreeSet<String>) {
        let mut recorded = BTreeSet::new();
        let mut retired = BTreeSet::new();
        for line in include_str!("sync/registry_fields.txt").lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            match line.strip_prefix("retired ") {
                Some(field) => retired.insert(field.to_owned()),
                None => recorded.insert(line.to_owned()),
            };
        }
        (recorded, retired)
    }

    /// A registry only grows: the kernel refuses one that lacks a field a database was installed
    /// under, so every field a released registry declared stays declared or is retired.
    #[test]
    fn the_registry_keeps_every_field_it_ever_declared() {
        let registry = registry().unwrap();
        let collections: BTreeSet<&str> = registry
            .collections()
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        let declared: BTreeSet<String> = registry
            .collections()
            .iter()
            .flat_map(|c| {
                c.fields
                    .iter()
                    .map(move |f| format!("{}.{}", c.name, f.name))
            })
            .collect();
        let (recorded, retired) = recorded_fields();
        for field in &retired {
            assert!(
                recorded.contains(field),
                "`retired {field}` names a field registry_fields.txt never recorded"
            );
            assert!(
                !declared.contains(field),
                "`{field}` is retired and declared again, which loses what was written to its \
                 column meanwhile; declare a new field instead"
            );
        }
        if let Some(field) = recorded
            .difference(&declared)
            .find(|f| !retired.contains(*f))
        {
            let collection = field.split('.').next().unwrap_or_default();
            assert!(
                !collections.contains(collection),
                "`{field}` left the registry without being retired, so every library installed \
                 under it would refuse this version as older (NewerRegistry); declare it again, \
                 or retire it with `Registry::retire` and add the line `retired {field}` to \
                 sync/registry_fields.txt. Never delete a line there."
            );
            panic!(
                "the collection `{collection}` left the registry: the kernel accepts that and keeps \
                 its changes for a registry that declares it, and `Registry::retire` cannot name \
                 it; once that is decided, add `retired {field}` to sync/registry_fields.txt for \
                 each of its fields. Never delete a line there."
            );
        }
        let new: Vec<_> = declared.difference(&recorded).collect();
        assert!(
            new.is_empty(),
            "add these to sync/registry_fields.txt, which only ever gains lines: {new:?}"
        );
    }

    /// A library installed under a registry declaring every field ever recorded, the retired
    /// ones too, takes this build's registry: each field it lacks is retired, not left out.
    #[tokio::test]
    async fn a_library_installed_with_every_field_ever_declared_takes_the_registry() {
        let s = fresh().await;
        let mut conn = s.pool().acquire().await.unwrap();
        let (recorded, _) = recorded_fields();
        let mut collections = registry().unwrap().collections().to_vec();
        for field in &recorded {
            let (name, column) = field.split_once('.').unwrap();
            let Some(c) = collections.iter_mut().find(|c| c.name == name) else {
                continue;
            };
            if c.fields.iter().any(|f| f.name == column) {
                continue;
            }
            let columns: Vec<String> = sqlx::query_scalar(&format!(
                "SELECT name FROM pragma_table_info('{}')",
                c.table
            ))
            .fetch_all(&mut *conn)
            .await
            .unwrap();
            if !columns.iter().any(|existing| existing == column) {
                sqlx::query(&format!("ALTER TABLE {} ADD COLUMN {column}", c.table))
                    .execute(&mut *conn)
                    .await
                    .unwrap();
            }
            *c = c.clone().field(column);
        }
        Replica::new(Registry::new(collections).unwrap())
            .install(&mut conn)
            .await
            .unwrap();
        replica()
            .unwrap()
            .install(&mut conn)
            .await
            .expect("a recorded field is left out of the registry rather than retired");
    }

    #[tokio::test]
    async fn a_fresh_library_accepts_the_registry() {
        let s = fresh().await;
        let mut conn = s.pool().acquire().await.unwrap();
        assert!(!installed(&mut conn).await.unwrap());
        let replica = replica().unwrap();
        replica.install(&mut conn).await.unwrap();
        assert!(installed(&mut conn).await.unwrap());
        replica.install(&mut conn).await.unwrap();
    }

    /// The kernel inserts only the columns it syncs, so any other NOT NULL column without a
    /// DEFAULT would keep a row from another device out for ever.
    #[tokio::test]
    async fn every_required_column_is_synced_or_filled_locally() {
        let s = fresh().await;
        let mut conn = s.pool().acquire().await.unwrap();
        for c in registry().unwrap().collections() {
            let mut covered: BTreeSet<&str> = c.fields.iter().map(|f| f.name.as_str()).collect();
            covered.extend(c.local_defaults.iter().map(|(col, _)| col.as_str()));
            if let Key::Minted { column } = &c.key {
                covered.insert(column);
            }
            let columns =
                sqlx::query("SELECT name, \"notnull\", dflt_value FROM pragma_table_info(?1)")
                    .bind(&c.table)
                    .fetch_all(&mut *conn)
                    .await
                    .unwrap();
            for col in columns {
                let name: String = col.try_get("name").unwrap();
                let required: i64 = col.try_get("notnull").unwrap();
                let default: Option<String> = col.try_get("dflt_value").unwrap();
                assert!(
                    required == 0 || default.is_some() || covered.contains(name.as_str()),
                    "`{}.{name}` is NOT NULL with no DEFAULT and the kernel does not fill it",
                    c.table
                );
            }
        }
    }

    /// A table this device keeps to itself that points at a synced row must be declared, so the
    /// kernel moves it when two devices' rows for one thing become one.
    #[tokio::test]
    async fn every_local_table_pointing_at_a_synced_row_is_declared() {
        let s = fresh().await;
        let mut conn = s.pool().acquire().await.unwrap();
        let registry = registry().unwrap();
        let synced: BTreeSet<&str> = registry
            .collections()
            .iter()
            .map(|c| c.table.as_str())
            .collect();
        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite!_%' ESCAPE '!'",
        )
        .fetch_all(&mut *conn)
        .await
        .unwrap();
        for table in tables.iter().filter(|t| !synced.contains(t.as_str())) {
            let keys = sqlx::query("SELECT \"from\", \"table\" FROM pragma_foreign_key_list(?1)")
                .bind(table)
                .fetch_all(&mut *conn)
                .await
                .unwrap();
            for key in keys {
                let column: String = key.try_get("from").unwrap();
                let target: String = key.try_get("table").unwrap();
                let Some(c) = registry.collections().iter().find(|c| c.table == target) else {
                    continue;
                };
                assert!(
                    c.local_dependents
                        .iter()
                        .any(|(t, col)| t == table && *col == column),
                    "`{table}.{column}` points at `{target}` but is not a local dependent"
                );
            }
        }
    }

    pub(super) type Side<'a> = (&'a Replica, &'a Storage);

    pub(super) async fn installed_pair() -> ((Replica, Storage), (Replica, Storage)) {
        let (a, b) = (fresh().await, fresh().await);
        let (ra, rb) = (replica().unwrap(), replica().unwrap());
        for (s, r) in [(&a, &ra), (&b, &rb)] {
            r.install(&mut s.pool().acquire().await.unwrap())
                .await
                .unwrap();
        }
        ((ra, a), (rb, b))
    }

    /// What `side` would send now.
    pub(super) async fn outbox(side: Side<'_>) -> fongo_sync_sqlite::Outbox {
        let mut conn = side.1.pool().acquire().await.unwrap();
        side.0.collect(&mut conn).await.unwrap();
        side.0.outbox(&mut conn, 100_000).await.unwrap()
    }

    /// Sends what `from` wrote to `to`, through [`receive`]. A side with nothing of its own to
    /// send has nothing after receiving either: no repair of what arrived is sent back.
    pub(super) async fn send(from: Side<'_>, to: Side<'_>) -> Option<Received> {
        let out = outbox(from).await;
        if out.changes.is_empty() {
            return None;
        }
        let idle = outbox(to).await.changes.is_empty();
        let received = receive(to.1, to.0, &out.changes).await.unwrap();
        assert!(
            received.applied.held.is_empty(),
            "held back: {:?}",
            received.applied.held
        );
        if idle {
            let back = outbox(to).await.changes;
            assert!(back.is_empty(), "sent back: {back:#?}");
        }
        let mut conn = from.1.pool().acquire().await.unwrap();
        from.0.acknowledge(&mut conn, out.through).await.unwrap();
        Some(received)
    }

    /// Each side receives what the other wrote before either has seen anything from the other.
    async fn cross(a: Side<'_>, b: Side<'_>) {
        let (to_b, to_a) = (outbox(a).await, outbox(b).await);
        for (from, to, out) in [(a, b, to_b), (b, a, to_a)] {
            let received = receive(to.1, to.0, &out.changes).await.unwrap();
            assert!(received.applied.held.is_empty());
            let mut conn = from.1.pool().acquire().await.unwrap();
            from.0.acknowledge(&mut conn, out.through).await.unwrap();
        }
    }

    /// Sends both ways as syncs do, each settling clashes once it has read everything, until
    /// neither side has anything to send; returns what either still holds back. Unlike
    /// [`exchange`], rows may be held on the way.
    pub(super) async fn settle(a: Side<'_>, b: Side<'_>) -> Vec<fongo_sync_sqlite::Held> {
        for _ in 0..8 {
            for (from, to) in [(a, b), (b, a)] {
                let out = outbox(from).await;
                if !out.changes.is_empty() {
                    receive(to.1, to.0, &out.changes).await.unwrap();
                    let mut conn = from.1.pool().acquire().await.unwrap();
                    from.0.acknowledge(&mut conn, out.through).await.unwrap();
                }
                settle_clashes(to.1, to.0).await.unwrap();
            }
            if outbox(a).await.changes.is_empty() && outbox(b).await.changes.is_empty() {
                break;
            }
        }
        let mut held = Vec::new();
        for side in [a, b] {
            held.extend(settle_clashes(side.1, side.0).await.unwrap().applied.held);
        }
        held
    }

    /// Sends both ways until neither side has anything to send, then checks that one more collect
    /// on each finds nothing: what a repair wrote is either local or already agreed.
    pub(super) async fn exchange(a: Side<'_>, b: Side<'_>) {
        for _ in 0..6 {
            let there = send(a, b).await;
            let back = send(b, a).await;
            if there.is_none() && back.is_none() {
                assert!(outbox(a).await.changes.is_empty());
                assert!(outbox(b).await.changes.is_empty());
                return;
            }
        }
        panic!("the two libraries kept sending changes");
    }

    /// What a reader sees, without the local ids that differ between devices.
    async fn view(conn: &mut SqliteConnection) -> Vec<String> {
        let mut seen = Vec::new();
        for sql in [
            "SELECT 'book ' || title || ' ' || COALESCE(isbn_13, '-') FROM books",
            "SELECT 'highlight ' || b.title || ' ' || h.text || ' ' || h.identity_hash || ' '
                    || COALESCE(h.annotation, '-')
               FROM highlights h JOIN books b ON b.id = h.book_id",
            "SELECT 'tag ' || b.title || ' ' || t.tag || ' ' || t.source
               FROM book_tags t JOIN books b ON b.id = t.book_id",
            "SELECT 'note ' || n.file_path || ' ' || n.title || ' ' || b.body
               FROM notes n JOIN note_bodies b ON b.note_id = n.id",
            "SELECT 'rating ' || n.file_path || ' ' || s.name || ' ' || r.value
               FROM review_ratings r
               JOIN notes n ON n.id = r.note_id
               JOIN rating_scales s ON s.id = r.scale_id",
            "SELECT 'scale ' || name || ' ' || is_default FROM rating_scales",
            "SELECT 'map ' || s.name || ' ' || m.value || ' ' || m.goodreads
               FROM rating_map m JOIN rating_scales s ON s.id = m.scale_id",
        ] {
            let mut rows: Vec<String> =
                sqlx::query_scalar(sql).fetch_all(&mut *conn).await.unwrap();
            rows.sort();
            seen.extend(rows);
        }
        seen
    }

    #[tokio::test]
    async fn two_libraries_exchange_a_book_a_highlight_a_review_and_a_tag() {
        use crate::book::Book;
        use crate::storage::NewHighlight;

        let ((ra, a), (rb, b)) = installed_pair().await;

        let book = a
            .upsert_book(
                &Book {
                    title: Some("Middlemarch".into()),
                    isbn_13: Some("9780141439549".into()),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        let passage = "Who can quit young lives after being long in company with them?";
        a.insert_highlight(
            book,
            &NewHighlight {
                text: passage.into(),
                chapter: Some("Finale".into()),
                page: Some(838),
                pos0: Some("/body/DocFragment[90]/p[1]/text().0".into()),
                pos1: None,
                ko_datetime: Some("2026-01-01 10:00:00".into()),
                ko_datetime_updated: None,
                color: None,
                note: None,
                source: "koreader".into(),
            },
        )
        .await
        .unwrap()
        .unwrap();
        let reading = a.open_reading(book, None, "manual").await.unwrap();
        let review = a
            .insert_note(
                crate::storage::NewNoteMeta {
                    book_id: Some(book),
                    reading_id: Some(reading),
                    highlight_id: None,
                    page: None,
                    location: None,
                    file_path: "Middlemarch/review.md",
                    title: "Middlemarch",
                    kind: "review",
                },
                "Her full nature spent itself in channels which had no great name on the earth.",
            )
            .await
            .unwrap();
        let scale = a.rating_scale_by_name("default").await.unwrap().unwrap();
        a.set_review_rating(review, &scale, 4.0).await.unwrap();
        sqlx::query(
            "INSERT INTO book_tags (book_id, tag, source) VALUES (?1, 'to-read', 'goodreads')",
        )
        .bind(book)
        .execute(a.pool())
        .await
        .unwrap();

        exchange((&ra, &a), (&rb, &b)).await;
        let on_b: i64 = sqlx::query_scalar("SELECT id FROM highlights WHERE text = ?1")
            .bind(passage)
            .fetch_one(b.pool())
            .await
            .unwrap();
        b.set_annotation(on_b, Some("the last page")).await.unwrap();

        exchange((&ra, &a), (&rb, &b)).await;
        let seen = view(&mut a.pool().acquire().await.unwrap()).await;
        assert_eq!(seen, view(&mut b.pool().acquire().await.unwrap()).await);
        assert!(
            seen.contains(&"book Middlemarch 9780141439549".to_string()),
            "{seen:#?}"
        );
        assert!(
            seen.iter().any(|row| row.ends_with(" the last page")),
            "{seen:#?}"
        );
        assert!(
            seen.contains(&"tag Middlemarch to-read goodreads".to_string()),
            "{seen:#?}"
        );
        assert!(
            seen.contains(
                &"note Middlemarch/review.md Middlemarch Her full nature spent itself in channels \
                  which had no great name on the earth."
                    .to_string()
            ),
            "{seen:#?}"
        );
        assert!(
            seen.contains(&"rating Middlemarch/review.md default 4.0".to_string()),
            "{seen:#?}"
        );
        assert_eq!(
            seen.iter()
                .filter(|row| row.starts_with("scale default "))
                .count(),
            1
        );
    }

    async fn id_of(s: &Storage, title: &str) -> i64 {
        sqlx::query_scalar("SELECT id FROM books WHERE title = ?")
            .bind(title)
            .fetch_one(s.pool())
            .await
            .unwrap()
    }

    async fn sort_keys(s: &Storage, book: i64) -> (Option<String>, Option<String>) {
        sqlx::query_as("SELECT sort_title, sort_author FROM books WHERE id = ?")
            .bind(book)
            .fetch_one(s.pool())
            .await
            .unwrap()
    }

    fn middlemarch() -> crate::book::Book {
        crate::book::Book {
            title: Some("Middlemarch".into()),
            authors: vec!["George Eliot".into()],
            isbn_13: Some("9780141439549".into()),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn a_remote_book_files_and_searches_as_one_made_here() {
        use crate::book::Book;
        use crate::storage::{BookFilter, LibraryScope, NewHighlight, SearchSource, Source};

        let ((ra, a), (rb, b)) = installed_pair().await;
        let on_a = a.upsert_book(&middlemarch(), None).await.unwrap();
        a.insert_highlight(
            on_a,
            &NewHighlight {
                text: "Who can quit young lives after being long in company with them?".into(),
                chapter: Some("Finale".into()),
                page: Some(838),
                pos0: None,
                pos1: None,
                ko_datetime: None,
                ko_datetime_updated: None,
                color: None,
                note: None,
                source: "koreader".into(),
            },
        )
        .await
        .unwrap()
        .unwrap();
        exchange((&ra, &a), (&rb, &b)).await;

        let on_b = id_of(&b, "Middlemarch").await;
        let here = fresh().await;
        let made_here = here.upsert_book(&middlemarch(), None).await.unwrap();
        let keys = sort_keys(&b, on_b).await;
        assert_eq!(keys, sort_keys(&here, made_here).await);
        assert!(keys.0.is_some(), "{keys:?}");

        let found = b
            .search_books("middlemarch", &BookFilter::default(), LibraryScope::All, 10)
            .await
            .unwrap();
        assert_eq!(found.iter().map(|m| m.book_id).collect::<Vec<_>>(), [on_b]);
        let marks = b
            .search_marks("young lives", Some(SearchSource::Highlight), None, 10)
            .await
            .unwrap();
        assert_eq!(marks.len(), 1);

        a.enrich_book(
            on_a,
            &Book {
                title: Some("The Annotated Middlemarch".into()),
                ..Default::default()
            },
            Some(Source::User),
        )
        .await
        .unwrap();
        exchange((&ra, &a), (&rb, &b)).await;
        let moved = sort_keys(&b, on_b).await;
        assert_ne!(moved, keys);
        assert_eq!(moved, sort_keys(&a, on_a).await);
        let found = b
            .search_books("annotated", &BookFilter::default(), LibraryScope::All, 10)
            .await
            .unwrap();
        assert_eq!(found.len(), 1);
    }

    /// Titles in the order a reader is shown.
    async fn list_order(s: &Storage) -> Vec<String> {
        use crate::lists::{EntryShow, EntrySort};

        let entries = s
            .list_entries(list_id(s).await, EntryShow::All, EntrySort::Yours)
            .await
            .unwrap();
        assert!(
            entries
                .iter()
                .enumerate()
                .all(|(i, e)| e.position == i as i64)
        );
        entries
            .into_iter()
            .map(|e| e.book.title.unwrap_or_default())
            .collect()
    }

    async fn stored_positions(s: &Storage) -> Vec<i64> {
        sqlx::query_scalar("SELECT position FROM book_list_entries ORDER BY position")
            .fetch_all(s.pool())
            .await
            .unwrap()
    }

    fn dense(positions: &[i64]) -> bool {
        positions.iter().copied().eq(0..positions.len() as i64)
    }

    async fn list_id(s: &Storage) -> i64 {
        sqlx::query_scalar("SELECT id FROM book_lists")
            .fetch_one(s.pool())
            .await
            .unwrap()
    }

    const ELIOT: [&str; 6] = [
        "Middlemarch",
        "Adam Bede",
        "Romola",
        "Silas Marner",
        "Daniel Deronda",
        "Felix Holt",
    ];

    /// Every book of `ELIOT` made on `s`, those in `listed` on one list in that order.
    async fn eliot_list(s: &Storage, made_elsewhere: &[&str], listed: &[&str]) -> i64 {
        use crate::book::Book;

        for title in ELIOT.iter().filter(|t| !made_elsewhere.contains(t)) {
            let book = Book {
                title: Some((*title).into()),
                ..Default::default()
            };
            s.upsert_book(&book, None).await.unwrap();
        }
        let list = s.create_list("Eliot", None).await.unwrap().id;
        for title in listed {
            s.add_to_list(list, id_of(s, title).await, None)
                .await
                .unwrap();
        }
        list
    }

    #[tokio::test]
    async fn two_devices_reordering_one_list_end_in_one_order() {
        use crate::book::Book;

        let ((ra, a), (rb, b)) = installed_pair().await;
        // Made on the other side, so local ids order the two appends below oppositely.
        b.upsert_book(
            &Book {
                title: Some("Felix Holt".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
        let list = eliot_list(&a, &["Felix Holt"], &ELIOT[..4]).await;
        exchange((&ra, &a), (&rb, &b)).await;
        let list_b = list_id(&b).await;
        assert_eq!(list_order(&b).await, ELIOT[..4]);

        a.add_to_list(list, id_of(&a, "Daniel Deronda").await, None)
            .await
            .unwrap();
        b.add_to_list(list_b, id_of(&b, "Felix Holt").await, None)
            .await
            .unwrap();
        // Both appends take the last place in the same second; only the tie-break orders them.
        for s in [&a, &b] {
            sqlx::query("UPDATE book_list_entries SET added_at = 1700000000 WHERE position = 4")
                .execute(s.pool())
                .await
                .unwrap();
        }
        cross((&ra, &a), (&rb, &b)).await;
        let order = list_order(&a).await;
        assert_eq!(order, list_order(&b).await);
        assert_eq!(order.len(), 6, "{order:?}");
        exchange((&ra, &a), (&rb, &b)).await;
        assert_eq!(stored_positions(&b).await, [0, 1, 2, 3, 4, 4]);

        a.move_in_list(list, id_of(&a, "Adam Bede").await, 0)
            .await
            .unwrap();
        exchange((&ra, &a), (&rb, &b)).await;
        assert!(dense(&stored_positions(&a).await));
        assert_eq!(stored_positions(&a).await, stored_positions(&b).await);
        assert_eq!(list_order(&a).await[0], "Adam Bede");
        assert_eq!(list_order(&a).await, list_order(&b).await);

        a.move_in_list(list, id_of(&a, "Silas Marner").await, 0)
            .await
            .unwrap();
        b.move_in_list(list_b, id_of(&b, "Middlemarch").await, 5)
            .await
            .unwrap();
        cross((&ra, &a), (&rb, &b)).await;
        let order = list_order(&a).await;
        assert_eq!(order, list_order(&b).await);
        assert_eq!(order.len(), 6, "{order:?}");
        exchange((&ra, &a), (&rb, &b)).await;
        assert_eq!(list_order(&b).await, order);

        a.delete_book(id_of(&a, "Romola").await).await.unwrap();
        exchange((&ra, &a), (&rb, &b)).await;
        let order = list_order(&a).await;
        assert_eq!(order, list_order(&b).await);
        assert_eq!(order.len(), 5, "{order:?}");
    }

    /// Changes `side` would send, marked as delivered.
    async fn take(side: Side<'_>) -> Vec<Change> {
        let out = outbox(side).await;
        let mut conn = side.1.pool().acquire().await.unwrap();
        side.0.acknowledge(&mut conn, out.through).await.unwrap();
        out.changes
    }

    #[tokio::test]
    async fn a_move_that_arrives_in_two_parts_ends_as_the_reader_made_it() {
        let ((ra, a), (rb, b)) = installed_pair().await;
        let list = eliot_list(&a, &[], &ELIOT).await;
        exchange((&ra, &a), (&rb, &b)).await;

        a.move_in_list(list, id_of(&a, "Daniel Deronda").await, 0)
            .await
            .unwrap();
        let made = list_order(&a).await;
        let changes = take((&ra, &a)).await;
        assert!(changes.len() > 1, "{changes:?}");
        let (first, rest) = changes.split_at(changes.len() / 2);
        receive(&b, &rb, first).await.unwrap();
        assert!(take((&rb, &b)).await.is_empty());
        receive(&b, &rb, rest).await.unwrap();
        exchange((&ra, &a), (&rb, &b)).await;
        assert_eq!(list_order(&a).await, made);
        assert_eq!(list_order(&b).await, made);
    }

    pub(super) async fn count(s: &Storage, sql: &str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(s.pool()).await.unwrap()
    }

    #[tokio::test]
    async fn a_remote_note_is_found_by_title_then_by_its_body_and_leaves_no_index_when_removed() {
        use crate::storage::SearchSource;

        let ((ra, a), (rb, b)) = installed_pair().await;
        let note: i64 = sqlx::query_scalar(
            "INSERT INTO notes (file_path, title, kind, created_at, last_modified)
             VALUES ('Middlemarch/prelude.md', 'Prelude', 'note', 1, 1) RETURNING id",
        )
        .fetch_one(a.pool())
        .await
        .unwrap();
        exchange((&ra, &a), (&rb, &b)).await;
        let found = b
            .search_marks("prelude", Some(SearchSource::Note), None, 10)
            .await
            .unwrap();
        assert_eq!(found.len(), 1, "{found:?}");

        let body = "Who that cares much to know the history of man has not dwelt on the life of \
                    Saint Theresa? See [[Finale]].";
        a.refresh_note_body(note, "Prelude", body).await.unwrap();
        exchange((&ra, &a), (&rb, &b)).await;
        let found = b
            .search_marks("saint theresa", Some(SearchSource::Note), None, 10)
            .await
            .unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        let on_b: i64 = count(&b, "SELECT id FROM notes").await;
        let parts = "SELECT parts || ' ' || latest_part_at FROM notes";
        let stamps: (String, String) = (
            sqlx::query_scalar(parts).fetch_one(a.pool()).await.unwrap(),
            sqlx::query_scalar(parts).fetch_one(b.pool()).await.unwrap(),
        );
        assert_eq!(stamps.0, stamps.1);
        let links: Vec<String> =
            sqlx::query_scalar("SELECT target_title FROM note_links WHERE from_note = ?")
                .bind(on_b)
                .fetch_all(b.pool())
                .await
                .unwrap();
        assert_eq!(links, ["Finale"]);

        a.delete_note(note).await.unwrap();
        exchange((&ra, &a), (&rb, &b)).await;
        assert_eq!(count(&b, "SELECT count(*) FROM notes").await, 0);
        assert_eq!(count(&b, "SELECT count(*) FROM notes_fts").await, 0);
    }

    #[tokio::test]
    async fn a_changed_cover_url_is_handed_back_and_a_removed_books_cover_file_goes() {
        use crate::book::Book;
        use crate::storage::Source;

        let ((ra, a), (rb, b)) = installed_pair().await;
        let on_a = a
            .upsert_book(
                &Book {
                    cover_url: Some("https://covers.example/1.jpg".into()),
                    ..middlemarch()
                },
                None,
            )
            .await
            .unwrap();
        let got = send((&ra, &a), (&rb, &b)).await.unwrap();
        let on_b = id_of(&b, "Middlemarch").await;
        assert_eq!(got.covers_to_fetch, [on_b]);
        exchange((&ra, &a), (&rb, &b)).await;

        let dir = tempfile::tempdir().unwrap();
        let cover = dir
            .path()
            .join(format!("{}{}", crate::images::DOWNLOADED, cover_name(1)));
        let thumb = crate::images::thumb_path_of(&cover);
        std::fs::write(&cover, b"cover").unwrap();
        std::fs::write(&thumb, b"thumb").unwrap();
        sqlx::query("UPDATE books SET cover_path = ? WHERE id = ?")
            .bind(cover.display().to_string())
            .bind(on_b)
            .execute(b.pool())
            .await
            .unwrap();

        let edit = |book: Book| {
            let a = &a;
            async move {
                a.enrich_book(on_a, &book, Some(Source::User))
                    .await
                    .unwrap()
            }
        };
        edit(Book {
            publisher: Some("Blackwood".into()),
            ..Default::default()
        })
        .await;
        let got = send((&ra, &a), (&rb, &b)).await.unwrap();
        assert!(got.covers_to_fetch.is_empty());
        edit(Book {
            cover_url: Some("https://covers.example/2.jpg".into()),
            ..Default::default()
        })
        .await;
        let got = send((&ra, &a), (&rb, &b)).await.unwrap();
        assert_eq!(got.covers_to_fetch, [on_b]);
        exchange((&ra, &a), (&rb, &b)).await;

        a.delete_book(on_a).await.unwrap();
        exchange((&ra, &a), (&rb, &b)).await;
        sweep(&b, dir.path()).await;
        assert_eq!(count(&b, "SELECT count(*) FROM books").await, 0);
        assert!(!cover.exists());
        assert!(!thumb.exists());
    }

    /// A cover file name as the engine generates them.
    fn cover_name(n: u8) -> String {
        format!("{}.jpg", format!("{n:02x}").repeat(32))
    }

    /// What a successful sync does to `dir`'s cover files, with every file there old enough.
    async fn sweep(s: &Storage, dir: &std::path::Path) {
        let old = std::time::SystemTime::now() - 2 * COVER_SETTLE;
        for entry in std::fs::read_dir(dir).unwrap() {
            let file = std::fs::File::options()
                .write(true)
                .open(entry.unwrap().path())
                .unwrap();
            file.set_modified(old).unwrap();
        }
        let kept = crate::images::Kept {
            names: s.cover_file_names().await.unwrap(),
            ..Default::default()
        };
        crate::images::sweep_unused(dir, &kept, COVER_SETTLE).unwrap();
    }

    async fn set_cover_path(s: &Storage, book: i64, path: &std::path::Path) {
        sqlx::query("UPDATE books SET cover_path = ?, cover_width = 600 WHERE id = ?")
            .bind(path.display().to_string())
            .bind(book)
            .execute(s.pool())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_book_row_given_up_when_two_become_one_hands_on_its_cover() {
        use crate::book::Book;

        for cover_on_isbn_10 in [true, false] {
            let ((ra, a), (rb, b)) = installed_pair().await;
            a.upsert_book(
                &Book {
                    isbn_10: Some("0141439548".into()),
                    ..middlemarch()
                },
                None,
            )
            .await
            .unwrap();
            let [by_isbn_10, by_isbn_13] =
                split_book(&b, "Middlemarch", "0141439548", "9780141439549").await;
            let dir = tempfile::tempdir().unwrap();
            let cover = dir.path().join(cover_name(1));
            std::fs::write(&cover, b"cover").unwrap();
            let holder = if cover_on_isbn_10 {
                by_isbn_10
            } else {
                by_isbn_13
            };
            set_cover_path(&b, holder, &cover).await;

            let out = outbox((&ra, &a)).await;
            receive(&b, &rb, &out.changes).await.unwrap();
            sweep(&b, dir.path()).await;
            let rows: Vec<(Option<String>, Option<i64>)> =
                sqlx::query_as("SELECT cover_path, cover_width FROM books")
                    .fetch_all(b.pool())
                    .await
                    .unwrap();
            assert_eq!(
                rows,
                [(Some(cover.display().to_string()), Some(600))],
                "cover on the isbn-10 row: {cover_on_isbn_10}"
            );
            assert!(cover.exists());
        }
    }

    /// Two rows on `b` for the book `a` holds with both ISBNs, one by each.
    /// Two rows of one book on `b`, one holding its ISBN-10 and one its ISBN-13, as a device
    /// that held the two forms apart has them; saving the second form now fills the first row.
    pub(super) async fn split_book(
        b: &Storage,
        title: &str,
        isbn_10: &str,
        isbn_13: &str,
    ) -> [i64; 2] {
        use crate::book::Book;

        let book = |isbn_10: Option<&str>| Book {
            title: Some(title.into()),
            isbn_10: isbn_10.map(Into::into),
            ..Default::default()
        };
        let by_isbn_10 = b.upsert_book(&book(Some(isbn_10)), None).await.unwrap();
        let by_isbn_13 = b.upsert_book(&book(None), None).await.unwrap();
        sqlx::query("UPDATE books SET isbn_13 = ? WHERE id = ?")
            .bind(isbn_13)
            .bind(by_isbn_13)
            .execute(b.pool())
            .await
            .unwrap();
        [by_isbn_10, by_isbn_13]
    }

    async fn cover_of(s: &Storage, title: &str) -> Option<String> {
        sqlx::query_scalar("SELECT cover_path FROM books WHERE title = ?")
            .bind(title)
            .fetch_one(s.pool())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_row_that_stays_when_two_become_one_keeps_its_own_cover_and_the_other_file_goes() {
        use crate::book::Book;

        let ((ra, a), (rb, b)) = installed_pair().await;
        a.upsert_book(
            &Book {
                isbn_10: Some("0141439548".into()),
                ..middlemarch()
            },
            None,
        )
        .await
        .unwrap();
        let rows = split_book(&b, "Middlemarch", "0141439548", "9780141439549").await;
        let dir = tempfile::tempdir().unwrap();
        let files = [
            dir.path().join(cover_name(10)),
            dir.path().join(cover_name(13)),
        ];
        for (row, file) in rows.iter().zip(&files) {
            std::fs::write(file, b"cover").unwrap();
            set_cover_path(&b, *row, file).await;
        }

        let out = outbox((&ra, &a)).await;
        receive(&b, &rb, &out.changes).await.unwrap();
        sweep(&b, dir.path()).await;
        let stays = id_of(&b, "Middlemarch").await;
        let (kept, gone) = if stays == rows[0] {
            (&files[0], &files[1])
        } else {
            (&files[1], &files[0])
        };
        assert_eq!(
            cover_of(&b, "Middlemarch").await,
            Some(kept.display().to_string())
        );
        assert!(kept.exists());
        assert!(!gone.exists());
    }

    #[tokio::test]
    async fn two_books_that_each_become_one_in_one_apply_keep_their_own_covers() {
        use crate::book::Book;

        // Which row of each pair is given up depends on random ids, so try until both carry.
        for _ in 0..64 {
            let ((ra, a), (rb, b)) = installed_pair().await;
            let pairs = [
                ("Middlemarch", "0141439548", "9780141439549"),
                ("Daniel Deronda", "0140434275", "9780140434279"),
            ];
            for (title, isbn_10, isbn_13) in pairs {
                let book = Book {
                    title: Some(title.into()),
                    isbn_10: Some(isbn_10.into()),
                    isbn_13: Some(isbn_13.into()),
                    ..Default::default()
                };
                a.upsert_book(&book, None).await.unwrap();
            }
            let dir = tempfile::tempdir().unwrap();
            let mut covered = Vec::new();
            for (title, isbn_10, isbn_13) in pairs {
                let rows = split_book(&b, title, isbn_10, isbn_13).await;
                let file = dir.path().join(cover_name(covered.len() as u8));
                std::fs::write(&file, b"cover").unwrap();
                set_cover_path(&b, rows[0], &file).await;
                covered.push((title, rows[0], file));
            }

            let out = outbox((&ra, &a)).await;
            receive(&b, &rb, &out.changes).await.unwrap();
            sweep(&b, dir.path()).await;
            let mut carried = 0;
            for (title, row, file) in &covered {
                assert_eq!(
                    cover_of(&b, title).await,
                    Some(file.display().to_string()),
                    "{title}"
                );
                assert!(file.exists());
                carried += usize::from(id_of(&b, title).await != *row);
            }
            if carried == covered.len() {
                return;
            }
        }
        panic!("no apply gave up both covered rows");
    }

    #[tokio::test]
    async fn a_cover_file_goes_only_with_an_apply_that_commits() {
        use sqlx::Connection;

        let ((ra, a), (rb, b)) = installed_pair().await;
        let on_a = a.upsert_book(&middlemarch(), None).await.unwrap();
        exchange((&ra, &a), (&rb, &b)).await;
        let dir = tempfile::tempdir().unwrap();
        let cover = dir.path().join(cover_name(1));
        std::fs::write(&cover, b"cover").unwrap();
        set_cover_path(&b, id_of(&b, "Middlemarch").await, &cover).await;
        a.delete_book(on_a).await.unwrap();
        let changes = take((&ra, &a)).await;

        let mut conn = b.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        Receiver::default()
            .apply(&mut tx, &rb, &changes)
            .await
            .unwrap();
        tx.rollback().await.unwrap();
        drop(conn);
        sweep(&b, dir.path()).await;
        assert!(cover.exists());
        assert_eq!(count(&b, "SELECT count(*) FROM books").await, 1);

        receive(&b, &rb, &changes).await.unwrap();
        sweep(&b, dir.path()).await;
        assert_eq!(count(&b, "SELECT count(*) FROM books").await, 0);
        assert!(!cover.exists());
    }

    #[tokio::test]
    async fn a_remote_delete_keeps_a_cover_file_another_book_uses() {
        use crate::book::Book;

        let ((ra, a), (rb, b)) = installed_pair().await;
        let gone = a.upsert_book(&middlemarch(), None).await.unwrap();
        a.upsert_book(
            &Book {
                title: Some("Middlemarch".into()),
                isbn_13: Some("9780199536757".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
        exchange((&ra, &a), (&rb, &b)).await;
        let dir = tempfile::tempdir().unwrap();
        let cover = dir.path().join(cover_name(1));
        std::fs::write(&cover, b"cover").unwrap();
        let on_b: Vec<i64> = sqlx::query_scalar("SELECT id FROM books")
            .fetch_all(b.pool())
            .await
            .unwrap();
        for book in on_b {
            set_cover_path(&b, book, &cover).await;
        }

        a.delete_book(gone).await.unwrap();
        exchange((&ra, &a), (&rb, &b)).await;
        sweep(&b, dir.path()).await;
        assert_eq!(count(&b, "SELECT count(*) FROM books").await, 1);
        assert!(cover.exists());
    }
}
