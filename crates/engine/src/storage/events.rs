//! Capture for the event log: triggers on every table it tells of, written from each table's
//! columns when a library opens, and the reads and pruning of `events`.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use fongo_sync_sqlite::{Key, Kind};
use sqlx::SqliteConnection;

use crate::error::Result;

/// Every trigger this module writes is named so, and only those are.
const PREFIX: &str = "bookmole_ev_";

/// How long an event is kept, in milliseconds.
pub(crate) const KEEP_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// How many of the newest events are kept however old.
pub(crate) const KEEP_NEWEST: i64 = 1_000;
/// Inserts between two prunes made by a write, and the most one of them deletes, so no write
/// pays for more than a short prune.
const PRUNE_EVERY: i64 = 1_024;
const PRUNE_BATCH: i64 = 5_000;

/// Unix milliseconds, as SQLite reads the clock: one value for every row a statement writes.
const NOW_MS: &str = "CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)";
const REMOTE: &str = "(SELECT remote FROM event_log WHERE id = 1)";

/// The version of the triggers this build writes. Bump it whenever the triggers a new library
/// gets change, so two builds sharing a library do not take turns replacing each other's;
/// `events_triggers.txt` records the set each version wrote, and a test holds the two together.
pub(crate) const TRIGGERS_VERSION: i64 = 1;

/// Tables that tell nothing, each with why. Every table of the schema is either told of (a
/// synced table, or one of [`LOCAL`]) or here; a full-text index and its own tables are
/// derived, and the kernel's (`fongo_*`) are sync's.
pub(crate) const SILENT: &[(&str, &str)] = &[
    (
        "field_provenance",
        "which source gave a field: the item's own change is told",
    ),
    (
        "book_folds",
        "sync's record of folds: the rows folded are told",
    ),
    (
        "folded_refs",
        "sync's record of folds: the rows folded are told",
    ),
    (
        "book_ids_gone",
        "which local ids were freed, for sync to tell a reused id: the removal is told",
    ),
    (
        "zotero_libraries",
        "how far each Zotero library has been read",
    ),
    (
        "zotero_items",
        "a copy of what Zotero holds: what it makes in the library is told",
    ),
    (
        "zotero_highlights_gone",
        "Zotero passages removed, for the next read: the removal is told",
    ),
    (
        "book_removal_knew",
        "sync's record of what a removal knew: the removal is told",
    ),
    (
        "books_gone",
        "sync's record of removals for good: the removal is told",
    ),
    ("_sqlx_migrations", "the schema's own ledger"),
    ("events", "the log itself"),
    ("event_log", "the log itself"),
    (
        "book_files_left",
        "files no item holds any more, listed until the reader deals with them",
    ),
    (
        "copy_place_files",
        "the formats a scan found at a copy's place: the place is told",
    ),
    ("cover_backfill", "covers waiting to be fetched"),
    (
        "declined_covers",
        "covers declined, so they are not offered again",
    ),
    ("file_home", "where this library keeps its files: a setting"),
    (
        "item_candidates",
        "identifiers found in files, waiting to be looked up",
    ),
    (
        "item_join_cursor",
        "how far joining items by identifier has gone",
    ),
    ("moment_epoch", "when moments began to be kept"),
    ("moments", "notices made from changes already told"),
    ("note_file_notices", "notices about the vault's files"),
    (
        "note_files",
        "which vault file holds each note: the note is told",
    ),
    (
        "note_files_due",
        "notes whose files are still to be written",
    ),
    ("note_files_looked", "what the vault watcher last saw"),
    (
        "note_links",
        "links read from note bodies: the body is told",
    ),
    (
        "note_blocks",
        "block ids read from note bodies: the body is told",
    ),
    (
        "note_links_due",
        "notes whose links are still to be read again after an upgrade",
    ),
    (
        "paired_devices",
        "readers paired for wireless sync: a setting of this device",
    ),
    ("provider_records", "a cache of what providers answered"),
    ("provider_settings", "a setting"),
    ("removal_notices", "notices made from removals already told"),
    ("removal_purge", "when removals were last purged"),
    ("search_cache", "a cache"),
    ("settings", "preferences"),
    ("sidecar_seen", "what a scan of a reader last saw"),
    ("store_file_asks", "files asked of other devices"),
    ("sync_notice_rev", "notices of sync"),
    ("sync_notices", "notices of sync"),
    (
        "sync_standing",
        "this device's standing with the sync server",
    ),
];

/// Tables that stay on this device and that a reader changes, as `(table, id column, the
/// table that id names)`.
const LOCAL: &[(&str, &str, &str)] = &[
    ("annotation_alternatives", "highlight_id", "highlights"),
    ("book_files", "book_id", "books"),
    ("book_removals", "book_id", "books"),
    ("copy_places", "copy_id", "copies"),
    ("device_books", "book_id", "books"),
    ("item_suggestions", "book_id", "books"),
    ("store_file_places", "file_id", "store_files"),
];

/// Tables whose rows have no id, and the columns of the key that names a row, joined with `:`
/// in the order given. Never a column a reader writes text into: a shelf's name is the reader's,
/// so a dismissed shelf is named by its source and this library's `rowid` for it.
const KEYS: &[(&str, &[&str])] = &[
    ("dismissed_shelves", &["source", ROWID]),
    ("device_names", &["device_id"]),
];

/// Tables whose rows name a second owner of the owner's table, and that column: a change is
/// told to both.
const ALSO: &[(&str, &str)] = &[("item_relations", "other_id")];

/// The key column every table without `WITHOUT ROWID` has, though no column lists it.
const ROWID: &str = "rowid";

/// Where an entity's permanent references are kept, as `(entity table, reference table, its
/// column naming the entity)`. A reference table may be missing: an older library has none.
pub(crate) const REFERENCES: &[(&str, &str, &str)] = &[
    ("books", "item_refs", "book_id"),
    ("highlights", "passage_refs", "highlight_id"),
    ("notes", "note_refs", "note_id"),
    ("book_lists", "list_refs", "list_id"),
];

/// Columns this device derives from others or stamps on every write. A write that changes only
/// these tells nothing, and they are never named as changed.
fn quiet(table: &str) -> &'static [&'static str] {
    match table {
        "books" => &[
            "sort_title",
            "sort_author",
            "cover_width",
            "cover_height",
            "cover_accent",
            "cover_thumb_path",
            "last_modified",
        ],
        "readings" => &["last_modified"],
        "highlights" => &[
            "identity_hash",
            "last_seen_ko_note",
            "last_seen_origin_note",
        ],
        "notes" => &["last_modified", "parts", "latest_part_at"],
        "copies" | "book_lists" => &["updated_at"],
        "store_files" => &["unreferenced_since"],
        "copy_places" => &["last_seen_at", "last_mtime"],
        "device_books" => &["last_seen"],
        "item_suggestions" => &["found_at"],
        "store_file_places" => &["verified_at"],
        _ => &[],
    }
}

/// The JSON object of words an event of `table` carries, from row `row` (`NEW` or `OLD`), with
/// the old value too where a change is told by what it was before. `None` where none is needed
/// or a column it needs is missing.
fn facet(table: &str, row: &str, update: bool, columns: &BTreeSet<&str>) -> Option<String> {
    let need = |cs: &[&str]| cs.iter().all(|c| columns.contains(c));
    let sql = match table {
        "books" if need(&["removed_at", "kind"]) => {
            let was = if update {
                ", 'was_removed', OLD.removed_at IS NOT NULL"
            } else {
                ""
            };
            format!("json_object('removed', {row}.removed_at IS NOT NULL{was}, 'kind', {row}.kind)")
        }
        "readings" if need(&["status", "finished_at", "put_down_at"]) => {
            let was = if update { ", 'was', OLD.status" } else { "" };
            format!(
                "json_object('status', {row}.status{was}, 'finished', {row}.finished_at IS NOT NULL, \
                 'put_down', {row}.put_down_at IS NOT NULL)"
            )
        }
        "notes" if need(&["kind"]) => format!("json_object('kind', {row}.kind)"),
        "highlights" if need(&["origin"]) => format!("json_object('origin', {row}.origin)"),
        _ => return None,
    };
    Some(sql)
}

/// One table the log tells of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Source {
    pub(crate) table: String,
    /// The column holding the id of the row an event tells of: the table's own, or for a table
    /// keyed by another's rows, the one naming that row. `None` where there is neither.
    pub(crate) id: Option<String>,
    /// Where `id` names another table's row, that table and its key column. A removal that comes
    /// with the removal of that row is not told again; a row moved to another is told to both.
    pub(crate) owner: Option<(String, String)>,
    /// Where there is no id, the columns of the key that names a row ([`KEYS`]).
    pub(crate) key: Vec<String>,
}

pub(crate) fn silent(table: &str) -> bool {
    SILENT.iter().any(|(t, _)| *t == table)
}

/// Every table the log tells of: each synced table but the [`SILENT`] ones, then [`LOCAL`].
pub(crate) fn sources() -> Result<Vec<Source>> {
    let registry = crate::sync::registry()?;
    let collections = registry.collections();
    let key_of: BTreeMap<&str, (&str, Option<&str>)> = collections
        .iter()
        .map(|c| {
            let key = match &c.key {
                Key::Minted { column } => Some(column.as_str()),
                Key::Natural { .. } => None,
            };
            (c.name.as_str(), (c.table.as_str(), key))
        })
        .collect();
    let mut out = Vec::new();
    for c in collections {
        if silent(&c.table) {
            continue;
        }
        let mut source = Source {
            table: c.table.clone(),
            id: None,
            owner: None,
            key: Vec::new(),
        };
        match &c.key {
            Key::Minted { column } => source.id = Some(column.clone()),
            Key::Natural { .. } => {
                let owner = c.fields.iter().find_map(|f| match &f.kind {
                    Kind::Ref {
                        collection,
                        owned: true,
                    } => key_of
                        .get(collection.as_str())
                        .and_then(|(table, key)| Some((f.name.clone(), *table, (*key)?))),
                    _ => None,
                });
                if let Some((column, table, key)) = owner {
                    source.id = Some(column);
                    source.owner = Some((table.to_owned(), key.to_owned()));
                } else if let Some((_, columns)) = KEYS.iter().find(|(t, _)| *t == c.table) {
                    source.key = columns.iter().map(|c| (*c).to_owned()).collect();
                }
            }
        }
        out.push(source);
    }
    for (table, id, owner) in LOCAL {
        out.push(Source {
            table: (*table).to_owned(),
            id: Some((*id).to_owned()),
            owner: Some(((*owner).to_owned(), "id".to_owned())),
            key: Vec::new(),
        });
    }
    Ok(out)
}

/// The reference table and its column for the entity `source`'s rows tell of: the table's own,
/// or its owner's.
fn references_of(source: &Source) -> Option<(&'static str, &'static str)> {
    REFERENCES
        .iter()
        .find(|(table, ..)| {
            *table == source.table || source.owner.as_ref().is_some_and(|(o, _)| o == table)
        })
        .map(|(_, refs, column)| (*refs, *column))
}

fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// The triggers for `source` over `columns` (in table order), as `(name, CREATE statement)`.
/// The expression of `row`'s key ([`KEYS`]), or `NULL` where its table has none.
fn key_of(source: &Source, names: &BTreeSet<&str>, row: &str) -> String {
    if source.key.is_empty()
        || !source
            .key
            .iter()
            .all(|c| c == ROWID || names.contains(c.as_str()))
    {
        return "NULL".to_owned();
    }
    source
        .key
        .iter()
        .map(|c| {
            if c == ROWID {
                format!("{row}.{ROWID}")
            } else {
                format!("{row}.{}", ident(c))
            }
        })
        .collect::<Vec<_>>()
        .join(" || ':' || ")
}

fn differs(c: &str) -> String {
    format!("OLD.{0} IS NOT NEW.{0}", ident(c))
}

/// An update's `WHEN`, and the JSON array of the columns in `loud` it changed.
fn changed_fields(loud: &[&String]) -> (String, String) {
    let when = loud
        .iter()
        .map(|c| differs(c))
        .collect::<Vec<_>>()
        .join(" OR ");
    let named = loud
        .iter()
        .map(|c| {
            let json = serde_json::to_string(c.as_str()).expect("a column name is a string");
            format!(
                "CASE WHEN {} THEN {} ELSE '' END",
                differs(c),
                literal(&format!(",{json}"))
            )
        })
        .collect::<Vec<_>>()
        .join(" || ");
    (when, format!("'[' || substr({named}, 2) || ']'"))
}

/// The reference of the entity `row` tells of, read from `references` (its table and column).
fn reference_sql(references: Option<(&str, &str)>, row: &str, column: Option<&str>) -> String {
    match (references, column) {
        (Some((refs, column)), Some(id)) => format!(
            "(SELECT min(ref) FROM {} WHERE {} = {row}.{})",
            ident(refs),
            ident(column),
            ident(id)
        ),
        _ => "NULL".to_owned(),
    }
}

/// `references` names the reference table and column for the entity its rows tell of, where
/// that table exists.
pub(crate) fn triggers_for(
    source: &Source,
    columns: &[String],
    references: Option<(&str, &str)>,
) -> Vec<(String, String)> {
    let t = &source.table;
    let table = ident(t);
    let entity = literal(t);
    let names: BTreeSet<&str> = columns.iter().map(String::as_str).collect();
    let id_column = source.id.as_deref().filter(|c| names.contains(c));
    let also = ALSO
        .iter()
        .find(|(table, _)| table == t)
        .map(|(_, c)| *c)
        .filter(|c| names.contains(c) && id_column.is_some() && source.owner.is_some());
    let id_columns: Vec<&str> = id_column.into_iter().chain(also).collect();
    let id = |row: &str, column: Option<&str>| {
        column.map_or_else(|| "NULL".to_owned(), |c| format!("{row}.{}", ident(c)))
    };
    let facet_of = |row: &str, update: bool| {
        facet(t, row, update, &names).unwrap_or_else(|| "NULL".to_owned())
    };
    let insert_for = |row: &str, change: &str, fields: &str, facet: &str, column: Option<&str>| {
        format!(
            "INSERT INTO events (at, entity, entity_id, key, change, fields, facet, ref, remote) \
             SELECT {NOW_MS}, {entity}, {}, {}, '{change}', {fields}, {facet}, {}, {REMOTE}",
            id(row, column),
            key_of(source, &names, row),
            reference_sql(references, row, column),
        )
    };
    // One statement per owner the row names: one, or two for a table of [`ALSO`].
    let insert = |row: &str, change: &str, fields: &str, facet: &str| {
        if id_columns.len() < 2 {
            return insert_for(row, change, fields, facet, id_column);
        }
        id_columns
            .iter()
            .map(|c| insert_for(row, change, fields, facet, Some(c)))
            .collect::<Vec<_>>()
            .join("; ")
    };
    let mut out = Vec::new();

    let name = format!("{PREFIX}{t}_ai");
    out.push((
        name.clone(),
        format!(
            "CREATE TRIGGER {} AFTER INSERT ON {table} BEGIN {}; END",
            ident(&name),
            insert("NEW", "added", "NULL", &facet_of("NEW", false)),
        ),
    ));

    let quiet = quiet(t);
    let loud: Vec<&String> = columns
        .iter()
        .filter(|c| !quiet.contains(&c.as_str()))
        .collect();
    if !loud.is_empty() {
        let (when, fields) = changed_fields(&loud);
        // A row moved to another owner is told to the one it left as well.
        let left = match &source.owner {
            Some(_) => id_columns
                .iter()
                .map(|c| {
                    format!(
                        "{} WHERE {}; ",
                        insert_for("OLD", "changed", &fields, &facet_of("OLD", true), Some(c)),
                        differs(c)
                    )
                })
                .collect::<String>(),
            None => String::new(),
        };
        let name = format!("{PREFIX}{t}_au");
        out.push((
            name.clone(),
            format!(
                "CREATE TRIGGER {} AFTER UPDATE ON {table} WHEN {when} BEGIN {left}{}; END",
                ident(&name),
                insert("NEW", "changed", &fields, &facet_of("NEW", true)),
            ),
        ));
    }

    // Before, so a reference that goes with the row is read while it is there.
    let when = match (&source.owner, id_column) {
        (Some((owner, key)), Some(column)) => format!(
            " WHEN EXISTS (SELECT 1 FROM {} WHERE {} = OLD.{})",
            ident(owner),
            ident(key),
            ident(column)
        ),
        _ => String::new(),
    };
    let name = format!("{PREFIX}{t}_bd");
    let (when, body) = match (&source.owner, also) {
        // Each owner is told only while it stays, as `when` says for one.
        (Some((owner, key)), Some(_)) => (
            String::new(),
            id_columns
                .iter()
                .map(|c| {
                    format!(
                        "{} WHERE EXISTS (SELECT 1 FROM {} WHERE {} = OLD.{})",
                        insert_for("OLD", "removed", "NULL", &facet_of("OLD", false), Some(c)),
                        ident(owner),
                        ident(key),
                        ident(c)
                    )
                })
                .collect::<Vec<_>>()
                .join("; "),
        ),
        _ => (
            when,
            insert("OLD", "removed", "NULL", &facet_of("OLD", false)),
        ),
    };
    out.push((
        name.clone(),
        format!(
            "CREATE TRIGGER {} BEFORE DELETE ON {table}{when} BEGIN {body}; END",
            ident(&name),
        ),
    ));
    out
}

/// Deletes what retention lets go: events older than `cutoff` (unix ms) that are not among the
/// newest [`KEEP_NEWEST`]. Events are taken oldest first and stop at the first one young
/// enough, so a clock set back keeps a few longer rather than reading the whole log. With a
/// `batch`, it reads and deletes at most that many of the oldest.
fn prune_sql(cutoff: &str, batch: Option<i64>) -> String {
    let (window, cap) = batch.map_or_else(
        || (String::new(), String::new()),
        |b| {
            let end = format!("(SELECT min(seq) FROM events) + {b}");
            (format!("seq < {end} AND "), format!(", {end}"))
        },
    );
    format!(
        "DELETE FROM events WHERE seq < min(\
           (SELECT max(seq) FROM events) - {},\
           coalesce((SELECT seq FROM events WHERE {window}at >= {cutoff} ORDER BY seq LIMIT 1),\
                    (SELECT max(seq) FROM events) + 1){cap})",
        KEEP_NEWEST - 1
    )
}

/// The trigger that prunes as events are written, every [`PRUNE_EVERY`] inserts and at most
/// [`PRUNE_BATCH`] rows at a time, so a library no reader of the log opens stays bounded.
fn prune_trigger() -> (String, String) {
    let name = format!("{PREFIX}prune");
    let sql = format!(
        "CREATE TRIGGER {} AFTER INSERT ON events WHEN NEW.seq % {PRUNE_EVERY} = 0 BEGIN {}; END",
        ident(&name),
        prune_sql(&format!("NEW.at - {KEEP_MS}"), Some(PRUNE_BATCH)),
    );
    (name, sql)
}

async fn table_exists(conn: &mut SqliteConnection, table: &str) -> Result<bool> {
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?",
    )
    .bind(table)
    .fetch_optional(conn)
    .await?
    .is_some())
}

/// Every trigger this build wants, by name.
async fn wanted(conn: &mut SqliteConnection) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    if !table_exists(conn, "events").await? {
        return Ok(out);
    }
    for source in sources()? {
        let columns: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info(?)")
            .bind(&source.table)
            .fetch_all(&mut *conn)
            .await?;
        if columns.is_empty() {
            continue;
        }
        let mut references = None;
        if let Some((refs, column)) = references_of(&source)
            && table_exists(conn, refs).await?
        {
            references = Some((refs, column));
        }
        out.extend(triggers_for(&source, &columns, references));
    }
    let (name, sql) = prune_trigger();
    out.insert(name, sql);
    Ok(out)
}

async fn installed(conn: &mut SqliteConnection) -> Result<BTreeMap<String, String>> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT name, sql FROM sqlite_master WHERE type = 'trigger' AND name LIKE ? ESCAPE '!'",
    )
    .bind(format!("{}%", PREFIX.replace('_', "!_")))
    .fetch_all(conn)
    .await?;
    Ok(rows.into_iter().collect())
}

/// The version of the triggers last installed; 0 before any, or where the log is not there.
async fn installed_version(conn: &mut SqliteConnection) -> Result<i64> {
    if !table_exists(conn, "event_log").await? {
        return Ok(0);
    }
    Ok(
        sqlx::query_scalar("SELECT triggers FROM event_log WHERE id = 1")
            .fetch_optional(conn)
            .await?
            .unwrap_or(0),
    )
}

#[cfg(test)]
thread_local! {
    /// Makes every [`install`] on this thread fail, as a full disk or a held lock would.
    pub(crate) static FAIL_INSTALL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Brings the triggers to what this build and the tables' columns call for: a trigger whose
/// statement differs from the one wanted is made again, one no table wants is dropped. Writes
/// nothing when they already agree, or when a newer build installed its own. Returns how many
/// were made or dropped.
pub(crate) async fn install(conn: &mut SqliteConnection) -> Result<usize> {
    #[cfg(test)]
    if FAIL_INSTALL.get() {
        return Err(crate::error::EngineError::Other("injected failure".into()));
    }
    if installed_version(conn).await? > TRIGGERS_VERSION {
        return Ok(0);
    }
    let want = wanted(conn).await?;
    if want.is_empty()
        || (installed_version(conn).await? == TRIGGERS_VERSION && installed(conn).await? == want)
    {
        return Ok(0);
    }
    let mut tx = super::begin::write_on(conn).await?;
    if installed_version(&mut tx).await? > TRIGGERS_VERSION {
        return Ok(0);
    }
    let want = wanted(&mut tx).await?;
    let have = installed(&mut tx).await?;
    let mut done = 0;
    for (name, sql) in &have {
        if want.get(name) != Some(sql) {
            sqlx::query(&format!("DROP TRIGGER IF EXISTS {}", ident(name)))
                .execute(&mut *tx)
                .await?;
            done += 1;
        }
    }
    for (name, sql) in &want {
        if have.get(name) != Some(sql) {
            sqlx::query(sql).execute(&mut *tx).await?;
            done += 1;
        }
    }
    sqlx::query("UPDATE event_log SET triggers = ? WHERE id = 1")
        .bind(TRIGGERS_VERSION)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(done)
}

/// Whether every table the log tells of has its triggers: those of this build, or of a newer
/// one that installed its own.
pub(crate) async fn covered(conn: &mut SqliteConnection) -> Result<bool> {
    if installed_version(conn).await? > TRIGGERS_VERSION {
        return Ok(true);
    }
    let have = installed(conn).await?;
    Ok(wanted(conn)
        .await?
        .keys()
        .all(|name| have.contains_key(name)))
}

/// Drops every trigger of the log, before migrations change the tables they read. Leaves a
/// newer build's alone.
pub(crate) async fn uninstall(conn: &mut SqliteConnection) -> Result<()> {
    if installed_version(conn).await? > TRIGGERS_VERSION {
        return Ok(());
    }
    for name in installed(conn).await?.into_keys() {
        sqlx::query(&format!("DROP TRIGGER IF EXISTS {}", ident(&name)))
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// Prunes all that retention lets go as of `now_ms`. Rows deleted.
pub(crate) async fn prune(conn: &mut SqliteConnection, now_ms: i64) -> Result<u64> {
    if !table_exists(conn, "events").await? {
        return Ok(0);
    }
    let done = sqlx::query(&prune_sql("?1", None))
        .bind(now_ms - KEEP_MS)
        .execute(conn)
        .await?;
    Ok(done.rows_affected())
}

/// Whether writes in this transaction from now on are marked as another device's. Where the
/// log is not there yet (a library collected before it is migrated), nothing is marked.
pub(crate) async fn mark_remote(conn: &mut SqliteConnection, remote: bool) -> Result<()> {
    if table_exists(conn, "event_log").await? {
        sqlx::query("UPDATE event_log SET remote = ? WHERE id = 1 AND remote IS NOT ?")
            .bind(remote)
            .bind(remote)
            .execute(conn)
            .await?;
    }
    Ok(())
}

/// Whether writes are marked as another device's now: false once a transaction that marked
/// them has ended. True where there is no log to mark.
pub(crate) async fn marked_remote(conn: &mut SqliteConnection) -> Result<bool> {
    if !table_exists(conn, "event_log").await? {
        return Ok(true);
    }
    Ok(
        sqlx::query_scalar("SELECT remote FROM event_log WHERE id = 1")
            .fetch_optional(conn)
            .await?
            .unwrap_or(false),
    )
}

/// The newest event's `seq`, or 0 before any; `None` where the log is not there yet.
pub(crate) async fn last_seq(conn: &mut SqliteConnection) -> Result<Option<i64>> {
    if !table_exists(conn, "events").await? {
        return Ok(None);
    }
    Ok(Some(
        sqlx::query_scalar("SELECT coalesce(max(seq), 0) FROM events")
            .fetch_one(conn)
            .await?,
    ))
}

/// Closes a page of changes another device sent with one `applied` row naming the first and
/// last events after `before` and the tables they tell of. Writes nothing for a page that wrote
/// none. `uncertain` where the page's transaction ended part-way, so the range may hold other
/// writers' events and the page's later writes went unmarked.
pub(crate) async fn mark_applied(
    conn: &mut SqliteConnection,
    before: i64,
    uncertain: bool,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO events (at, entity, change, facet, remote)
         SELECT ?2, 'sync', 'applied',
                json_object('first', min(seq), 'last', max(seq),
                            'tables', json((SELECT json_group_array(entity) FROM
                                              (SELECT DISTINCT entity FROM events
                                                WHERE seq > ?1 AND change <> 'applied'
                                                ORDER BY entity))),
                            'uncertain', json(CASE WHEN ?3 THEN 'true' ELSE 'false' END)),
                1
           FROM events WHERE seq > ?1 AND change <> 'applied'
         HAVING count(*) > 0",
    )
    .bind(before)
    .bind(now_ms())
    .bind(uncertain)
    .execute(conn)
    .await?;
    Ok(())
}

/// Tells that migrations took the schema from `from` to `to`: what they rewrote is not told.
pub(crate) async fn mark_upgraded(conn: &mut SqliteConnection, from: i64, to: i64) -> Result<()> {
    sqlx::query(
        "INSERT INTO events (at, entity, change, facet)
         VALUES (?, 'library', 'upgraded', json_object('from', ?, 'to', ?))",
    )
    .bind(now_ms())
    .bind(from)
    .bind(to)
    .execute(conn)
    .await?;
    Ok(())
}

pub(crate) fn now_ms() -> i64 {
    i64::try_from(time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000)
        .unwrap_or(i64::MAX)
}

/// One row of `events`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub(crate) struct EventRow {
    pub(crate) seq: i64,
    pub(crate) at: i64,
    pub(crate) entity: String,
    pub(crate) entity_id: Option<i64>,
    pub(crate) key: Option<String>,
    pub(crate) change: String,
    pub(crate) fields: Option<String>,
    pub(crate) facet: Option<String>,
    #[sqlx(rename = "ref")]
    pub(crate) reference: Option<String>,
    pub(crate) remote: bool,
    pub(crate) nonce: i64,
}

/// What a read of the log sees in one transaction.
#[derive(Debug, Clone)]
pub(crate) struct LogRead {
    pub(crate) epoch: String,
    /// The oldest `seq` kept.
    pub(crate) oldest: Option<i64>,
    /// The newest `seq` ever written, though pruned, and its event's nonce while it is kept.
    pub(crate) newest: (i64, Option<i64>),
    /// The nonce of the event at the `seq` read after, while it is kept.
    pub(crate) after_nonce: Option<i64>,
    pub(crate) rows: Vec<EventRow>,
    /// For each row with no reference of its own, by `seq`: the smallest reference of the
    /// entity it told of, as long as that entity is the one the row told of.
    pub(crate) references: BTreeMap<i64, String>,
}

/// The removals of one entity at or after a row, as `(seq, reference)`.
type Removals = Vec<(i64, Option<String>)>;

/// Reads up to `limit` events after `after` (every one kept when `None`), with the log's bounds
/// and the references of the entities they tell of, at one point in time. `owner_of` gives, for
/// a row, the table of the entity whose reference it carries and the entity's id.
pub(crate) async fn read(
    conn: &mut SqliteConnection,
    after: Option<i64>,
    limit: i64,
    owner_of: impl Fn(&EventRow) -> Option<(&'static str, i64)>,
) -> Result<LogRead> {
    let mut tx = super::begin::read_on(conn).await?;
    let epoch: String = sqlx::query_scalar("SELECT epoch FROM event_log WHERE id = 1")
        .fetch_one(&mut *tx)
        .await?;
    let oldest: Option<i64> = sqlx::query_scalar("SELECT min(seq) FROM events")
        .fetch_one(&mut *tx)
        .await?;
    let newest: i64 = sqlx::query_scalar(
        "SELECT max(coalesce((SELECT seq FROM sqlite_sequence WHERE name = 'events'), 0),
                    coalesce((SELECT max(seq) FROM events), 0))",
    )
    .fetch_one(&mut *tx)
    .await?;
    let nonce_at = async |tx: &mut SqliteConnection, seq: i64| -> Result<Option<i64>> {
        Ok(sqlx::query_scalar("SELECT nonce FROM events WHERE seq = ?")
            .bind(seq)
            .fetch_optional(tx)
            .await?)
    };
    let newest_nonce = nonce_at(&mut *tx, newest).await?;
    let after_nonce = match after {
        Some(seq) => nonce_at(&mut *tx, seq).await?,
        None => None,
    };
    let rows: Vec<EventRow> = sqlx::query_as(
        "SELECT seq, at, entity, entity_id, key, change, fields, facet, ref, remote, nonce
           FROM events WHERE seq > ? ORDER BY seq LIMIT ?",
    )
    .bind(after.unwrap_or(0))
    .bind(limit)
    .fetch_all(&mut *tx)
    .await?;

    // Migrations tell nothing and may free ids, so an event before one keeps only its own ref.
    let upgraded: Option<i64> =
        sqlx::query_scalar("SELECT max(seq) FROM events WHERE change = 'upgraded'")
            .fetch_one(&mut *tx)
            .await?;
    // A freed id may name a later entity, so a later removal's ref wins over a current lookup.
    let mut removals: BTreeMap<(&str, i64), Removals> = BTreeMap::new();
    let mut now: BTreeMap<(&str, i64), Option<String>> = BTreeMap::new();
    let mut present = BTreeMap::new();
    let mut references = BTreeMap::new();
    for row in &rows {
        if row.reference.is_some() || upgraded.is_some_and(|u| row.seq < u) {
            continue;
        }
        let Some((owner, id)) = owner_of(row) else {
            continue;
        };
        if let Entry::Vacant(slot) = removals.entry((owner, id)) {
            let found: Removals = sqlx::query_as(
                "SELECT seq, ref FROM events
                  WHERE entity = ? AND entity_id = ? AND change = 'removed' AND seq >= ?
                  ORDER BY seq",
            )
            .bind(owner)
            .bind(id)
            .bind(row.seq)
            .fetch_all(&mut *tx)
            .await?;
            slot.insert(found);
        }
        let ended = removals[&(owner, id)]
            .iter()
            .find(|(seq, _)| *seq >= row.seq)
            .map(|(_, r)| r.clone());
        let reference = match ended {
            Some(reference) => reference,
            None => {
                if let Entry::Vacant(slot) = now.entry((owner, id)) {
                    let found = match REFERENCES.iter().find(|r| r.0 == owner) {
                        Some((_, refs, column)) => {
                            let exists = match present.get(refs) {
                                Some(e) => *e,
                                None => {
                                    let e = table_exists(&mut tx, refs).await?;
                                    present.insert(*refs, e);
                                    e
                                }
                            };
                            if exists {
                                sqlx::query_scalar(&format!(
                                    "SELECT min(ref) FROM {} WHERE {} = ?",
                                    ident(refs),
                                    ident(column)
                                ))
                                .bind(id)
                                .fetch_one(&mut *tx)
                                .await?
                            } else {
                                None
                            }
                        }
                        None => None,
                    };
                    slot.insert(found);
                }
                now[&(owner, id)].clone()
            }
        };
        if let Some(reference) = reference {
            references.insert(row.seq, reference);
        }
    }
    tx.commit().await?;
    Ok(LogRead {
        epoch,
        oldest,
        newest: (newest, newest_nonce),
        after_nonce,
        rows,
        references,
    })
}

/// How many changes other connections to the library have committed, as `PRAGMA data_version`
/// counts them on `conn`: it moves whenever another connection, of this process or another,
/// commits.
pub(crate) async fn data_version(conn: &mut SqliteConnection) -> Result<i64> {
    Ok(sqlx::query_scalar("PRAGMA data_version")
        .fetch_one(conn)
        .await?)
}

#[cfg(test)]
#[path = "events_tests.rs"]
mod tests;
