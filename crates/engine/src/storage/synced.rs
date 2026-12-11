//! What this device derives from synced rows, brought up to date after another device's changes
//! land, inside the transaction that applied them. Nothing here writes a synced column: a write
//! after the apply would be sent with a newer clock than the changes still on their way. The one
//! exception deletes marks that can never mean anything again ([`forget_self_marks`]).

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use fongo_sync_sqlite::Touched;
use sqlx::{Row, SqliteConnection};

use super::duplicates::{self, Arrived};
use crate::error::Result;

/// A book's cover as it stood before an apply.
#[derive(Debug, Clone, Default)]
struct Cover {
    cover_path: Option<String>,
    cover_thumb_path: Option<String>,
    cover_width: Option<i64>,
    cover_height: Option<i64>,
    cover_accent: Option<i64>,
}

/// Temporary triggers on this connection record a book's cover as it stood before the apply
/// removed the row or changed its cover URL, the path of every note it removed or moved, the
/// date of each file of no book it removed or gave a book, and the book of each file it left with
/// none, so the repair reads only the rows the apply touched. Made inside the apply's transaction
/// and dropped by [`repair`] in it. [`watch_arrivals`] adds more.
const WATCH_COVERS: &[&str] = &[
    "CREATE TEMP TABLE IF NOT EXISTS bookmole_cover_before (
        id INTEGER PRIMARY KEY,
        url_changed INTEGER NOT NULL,
        cover_path TEXT, cover_thumb_path TEXT,
        cover_width INTEGER, cover_height INTEGER, cover_accent INTEGER)",
    "CREATE TEMP TRIGGER IF NOT EXISTS bookmole_cover_gone BEFORE DELETE ON main.books
     BEGIN
        INSERT OR IGNORE INTO bookmole_cover_before VALUES (old.id, 0, old.cover_path,
            old.cover_thumb_path, old.cover_width, old.cover_height, old.cover_accent);
     END",
    "CREATE TEMP TABLE IF NOT EXISTS bookmole_note_path_before (file_path TEXT NOT NULL)",
    "CREATE TEMP TABLE IF NOT EXISTS bookmole_note_rows_gone (
        id INTEGER NOT NULL, file_path TEXT NOT NULL, title TEXT NOT NULL)",
    "CREATE TEMP TRIGGER IF NOT EXISTS bookmole_note_row_gone BEFORE DELETE ON main.notes
     BEGIN
        INSERT INTO bookmole_note_rows_gone VALUES (old.id, old.file_path, old.title);
     END",
    "CREATE TEMP TRIGGER IF NOT EXISTS bookmole_note_gone BEFORE DELETE ON main.notes
     BEGIN
        INSERT INTO bookmole_note_path_before VALUES (old.file_path);
     END",
    "CREATE TEMP TRIGGER IF NOT EXISTS bookmole_note_moved BEFORE UPDATE OF file_path ON main.notes
     BEGIN
        INSERT INTO bookmole_note_path_before VALUES (old.file_path);
     END",
    "CREATE TEMP TABLE IF NOT EXISTS bookmole_file_left_before (
        sha256 TEXT PRIMARY KEY, since INTEGER NOT NULL)",
    "CREATE TEMP TRIGGER IF NOT EXISTS bookmole_file_left_gone BEFORE DELETE ON main.store_files
     WHEN old.unreferenced_since IS NOT NULL
     BEGIN
        INSERT INTO bookmole_file_left_before VALUES (old.sha256, old.unreferenced_since)
            ON CONFLICT (sha256) DO UPDATE SET since = min(since, excluded.since);
     END",
    "CREATE TEMP TRIGGER IF NOT EXISTS bookmole_file_left_taken
     BEFORE UPDATE OF book_id ON main.store_files
     WHEN old.unreferenced_since IS NOT NULL AND new.book_id IS NOT NULL
     BEGIN
        INSERT INTO bookmole_file_left_before VALUES (old.sha256, old.unreferenced_since)
            ON CONFLICT (sha256) DO UPDATE SET since = min(since, excluded.since);
     END",
    "CREATE TEMP TABLE IF NOT EXISTS bookmole_file_left_book (
        id INTEGER PRIMARY KEY, book_id INTEGER NOT NULL)",
    "CREATE TEMP TRIGGER IF NOT EXISTS bookmole_file_left_book
     BEFORE UPDATE OF book_id ON main.store_files
     WHEN old.book_id IS NOT NULL AND new.book_id IS NULL
     BEGIN
        INSERT OR IGNORE INTO bookmole_file_left_book VALUES (old.id, old.book_id);
     END",
    "DROP TABLE IF EXISTS temp.bookmole_ids_gone_mark",
    "CREATE TEMP TABLE bookmole_ids_gone_mark AS
        SELECT coalesce(max(rowid), 0) AS mark FROM main.book_ids_gone",
    "CREATE TEMP TRIGGER IF NOT EXISTS bookmole_cover_moved BEFORE UPDATE OF cover_url ON main.books
     WHEN old.cover_url IS NOT new.cover_url
     BEGIN
        INSERT OR IGNORE INTO bookmole_cover_before VALUES (old.id, 1, old.cover_path,
            old.cover_thumb_path, old.cover_width, old.cover_height, old.cover_accent);
     END",
    "CREATE TEMP TABLE IF NOT EXISTS bookmole_cover_file_before (
        id INTEGER PRIMARY KEY, cover_file BLOB)",
    "CREATE TEMP TRIGGER IF NOT EXISTS bookmole_cover_file_moved
     BEFORE UPDATE OF reader_cover, file_cover ON main.books
     WHEN old.reader_cover IS NOT new.reader_cover OR old.file_cover IS NOT new.file_cover
     BEGIN
        INSERT OR IGNORE INTO bookmole_cover_file_before
            VALUES (old.id, COALESCE(old.reader_cover, old.file_cover));
     END",
];

/// Starts recording covers for [`repair`]; call in the apply's transaction, before the apply.
pub(crate) async fn watch_covers(conn: &mut SqliteConnection) -> Result<()> {
    for sql in WATCH_COVERS {
        sqlx::query(sql).execute(&mut *conn).await?;
    }
    for sql in watch_arrivals() {
        sqlx::query(&sql).execute(&mut *conn).await?;
    }
    Ok(())
}

/// Temporary triggers recording the books, copies and readings the apply brings in, and those it
/// changes with the keys of possible duplicates (`duplicates::KEYS`) as they stood before; the
/// first record of a row is kept. A book another device made arrives without sort keys, so the
/// repair writing them changes it too.
fn watch_arrivals() -> Vec<String> {
    let mut sql = vec![
        "CREATE TEMP TABLE IF NOT EXISTS bookmole_arrived (
            tbl TEXT NOT NULL, id INTEGER NOT NULL, inserted INTEGER NOT NULL,
            k1 TEXT, k2 TEXT, k3 TEXT, PRIMARY KEY (tbl, id))"
            .to_string(),
    ];
    for (table, columns, keys) in duplicates::KEYS {
        let mut old: Vec<String> = keys.iter().map(|k| k.replace("{r}", "old.")).collect();
        old.resize(3, "NULL".into());
        let changed = columns
            .iter()
            .map(|c| format!("old.{c} IS NOT new.{c}"))
            .collect::<Vec<_>>()
            .join(" OR ");
        sql.push(format!(
            "CREATE TEMP TRIGGER IF NOT EXISTS bookmole_{table}_arrived AFTER INSERT ON main.{table}
             BEGIN
                INSERT OR IGNORE INTO bookmole_arrived VALUES ('{table}', new.id, 1, NULL, NULL,
                                                               NULL);
             END"
        ));
        sql.push(format!(
            "CREATE TEMP TRIGGER IF NOT EXISTS bookmole_{table}_changed
             AFTER UPDATE OF {} ON main.{table}
             WHEN {changed}
             BEGIN
                INSERT OR IGNORE INTO bookmole_arrived VALUES ('{table}', new.id, 0, {});
             END",
            columns.join(", "),
            old.join(", ")
        ));
    }
    // A book given another ISBN may now share it with another: recorded with its ISBNs before.
    sql.push(format!(
        "CREATE TEMP TRIGGER IF NOT EXISTS bookmole_{ISBN_GIVEN}_changed
         AFTER UPDATE OF isbn_10, isbn_13 ON main.books
         WHEN old.isbn_10 IS NOT new.isbn_10 OR old.isbn_13 IS NOT new.isbn_13
         BEGIN
            INSERT OR IGNORE INTO bookmole_arrived
                VALUES ('{ISBN_GIVEN}', new.id, 0, old.isbn_10, old.isbn_13, NULL);
         END"
    ));
    // A book given an identifier may now share it with another: recorded by the row's rowid.
    for (name, event) in [("arrived", "INSERT"), ("changed", "UPDATE OF book_id")] {
        sql.push(format!(
            "CREATE TEMP TRIGGER IF NOT EXISTS bookmole_item_identifiers_{name}
             AFTER {event} ON main.item_identifiers
             BEGIN
                INSERT OR IGNORE INTO bookmole_arrived
                    VALUES ('{IDENTIFIED}', new.rowid, 1, NULL, NULL, NULL);
             END"
        ));
    }
    sql
}

/// What [`watch_arrivals`] records an identifier given to a book under, by its row's rowid.
pub(super) const IDENTIFIED: &str = "item_identifiers";

/// What [`watch_arrivals`] records a book whose ISBNs changed under, with its ISBNs before as
/// its first two keys.
pub(super) const ISBN_GIVEN: &str = "books_isbn";

/// The paths of notes the apply removed or moved, as [`watch_covers`] recorded them.
async fn paths_before(conn: &mut SqliteConnection) -> Result<Vec<String>> {
    let paths = sqlx::query_scalar("SELECT file_path FROM temp.bookmole_note_path_before")
        .fetch_all(&mut *conn)
        .await?;
    for sql in [
        "DROP TRIGGER IF EXISTS temp.bookmole_note_gone",
        "DROP TRIGGER IF EXISTS temp.bookmole_note_moved",
        "DROP TABLE IF EXISTS temp.bookmole_note_path_before",
    ] {
        sqlx::query(sql).execute(&mut *conn).await?;
    }
    Ok(paths)
}

/// The note rows the apply deleted, as [`watch_covers`] recorded them.
async fn notes_gone(conn: &mut SqliteConnection) -> Result<Vec<super::note_files::GoneNote>> {
    let gone = sqlx::query_as("SELECT id, file_path, title FROM temp.bookmole_note_rows_gone")
        .fetch_all(&mut *conn)
        .await?;
    for sql in [
        "DROP TRIGGER IF EXISTS temp.bookmole_note_row_gone",
        "DROP TABLE IF EXISTS temp.bookmole_note_rows_gone",
    ] {
        sqlx::query(sql).execute(&mut *conn).await?;
    }
    Ok(gone)
}

/// A row of `temp.bookmole_arrived`: table, id, whether inserted, and its keys before.
type ArrivedRow = (
    String,
    i64,
    bool,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// The rows [`watch_arrivals`] saw arrive or change, after which it records no more.
async fn arrived(conn: &mut SqliteConnection) -> Result<Arrived> {
    let rows: Vec<ArrivedRow> =
        sqlx::query_as("SELECT tbl, id, inserted, k1, k2, k3 FROM temp.bookmole_arrived")
            .fetch_all(&mut *conn)
            .await?;
    for table in duplicates::KEYS
        .iter()
        .map(|(table, _, _)| *table)
        .chain([IDENTIFIED, ISBN_GIVEN])
    {
        for change in ["arrived", "changed"] {
            sqlx::query(&format!(
                "DROP TRIGGER IF EXISTS temp.bookmole_{table}_{change}"
            ))
            .execute(&mut *conn)
            .await?;
        }
    }
    sqlx::query("DROP TABLE IF EXISTS temp.bookmole_arrived")
        .execute(&mut *conn)
        .await?;
    let mut arrived = Arrived::default();
    for (table, id, inserted, k1, k2, k3) in rows {
        let before = (!inserted).then_some([k1, k2, k3]);
        arrived.record(&table, id, before);
    }
    Ok(arrived)
}

/// What [`watch_covers`] recorded, by book, after which it records nothing more.
async fn covers_before(conn: &mut SqliteConnection) -> Result<HashMap<i64, (bool, Cover)>> {
    let rows = sqlx::query("SELECT * FROM temp.bookmole_cover_before")
        .fetch_all(&mut *conn)
        .await?;
    for sql in [
        "DROP TRIGGER IF EXISTS temp.bookmole_cover_gone",
        "DROP TRIGGER IF EXISTS temp.bookmole_cover_moved",
        "DROP TABLE IF EXISTS temp.bookmole_cover_before",
    ] {
        sqlx::query(sql).execute(&mut *conn).await?;
    }
    rows.iter()
        .map(|r| {
            let cover = Cover {
                cover_path: r.try_get("cover_path")?,
                cover_thumb_path: r.try_get("cover_thumb_path")?,
                cover_width: r.try_get("cover_width")?,
                cover_height: r.try_get("cover_height")?,
                cover_accent: r.try_get("cover_accent")?,
            };
            Ok((
                r.try_get("id")?,
                (r.try_get::<i64, _>("url_changed")? == 1, cover),
            ))
        })
        .collect()
}

/// The cover sync carried that each book showed before the apply changed its covers, after which
/// nothing more is recorded.
async fn cover_files_before(conn: &mut SqliteConnection) -> Result<HashMap<i64, Option<Vec<u8>>>> {
    let rows: Vec<(i64, Option<Vec<u8>>)> =
        sqlx::query_as("SELECT id, cover_file FROM temp.bookmole_cover_file_before")
            .fetch_all(&mut *conn)
            .await?;
    for sql in [
        "DROP TRIGGER IF EXISTS temp.bookmole_cover_file_moved",
        "DROP TABLE IF EXISTS temp.bookmole_cover_file_before",
    ] {
        sqlx::query(sql).execute(&mut *conn).await?;
    }
    Ok(rows.into_iter().collect())
}

/// Whether the cover file at `path` is named as holding the bytes `reference` names.
pub(crate) fn shows(path: Option<&str>, reference: &[u8]) -> bool {
    let Some(path) = path else { return false };
    let Ok(file) = fongo_sync_client::protocol::FileRef::decode(reference) else {
        return false;
    };
    crate::images::named_hash(Path::new(path)) == Some(super::sha256_hex(&file.hash).as_str())
}

/// A row the kernel gave up when two books became one hands its file to the row that stays, as
/// `merge_books` does, unless that row has its own; otherwise the file is left unused.
async fn carry_cover(conn: &mut SqliteConnection, to: i64, cover: &Cover) -> Result<()> {
    sqlx::query(
        "UPDATE books SET cover_path = ?1, cover_thumb_path = ?2, cover_width = ?3,
                cover_height = ?4, cover_accent = ?5
          WHERE id = ?6 AND cover_path IS NULL",
    )
    .bind(&cover.cover_path)
    .bind(&cover.cover_thumb_path)
    .bind(cover.cover_width)
    .bind(cover.cover_height)
    .bind(cover.cover_accent)
    .bind(to)
    .execute(conn)
    .await?;
    Ok(())
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Repaired {
    /// Notes whose stored file path is never resolved to a file. Kept as rows, left out of the
    /// index.
    pub refused_notes: Vec<i64>,
    /// Books, copies and readings the apply brought in or changed so that they may be alike
    /// another. Whether they are is asked after the transaction, which this leaves light.
    pub arrived: Arrived,
}

/// Whether a note's stored path may be resolved to a file: plain, and inside `vault` when one is
/// given.
fn acceptable(vault: Option<&Path>, file_path: &str) -> bool {
    crate::notes::note_path_is_plain(file_path)
        && vault.is_none_or(|v| crate::notes::note_file(v, file_path).is_ok())
}

/// The local ids in a key as the change-capture triggers write it: `[7]`, or `[3,7]`.
pub(crate) fn ids(key: &str) -> Vec<i64> {
    serde_json::from_str::<Vec<serde_json::Value>>(key)
        .unwrap_or_default()
        .iter()
        .filter_map(serde_json::Value::as_i64)
        .collect()
}

fn keys_of<'t>(
    touched: &'t [Touched],
    collections: &'t [&str],
) -> impl Iterator<Item = Vec<i64>> + 't {
    touched
        .iter()
        .filter(|t| collections.contains(&t.collection.as_str()))
        .map(|t| ids(&t.key))
}

/// Dates each file of no book that has no date, and takes the date from each file the apply gave
/// a book again. The trigger on a book's deletion dates the files it leaves, but sync takes a
/// file from its book before it deletes the book, and a file another device left arrives as a
/// row of no book, so neither is seen by it. The date is this device's, never synced: when it
/// learned the file was left. Where the apply removed a dated record of the same bytes, or gave
/// it a book, as it does when it makes two records one, the file keeps the earliest such date.
async fn date_files_of_no_book(conn: &mut SqliteConnection, touched: &[Touched]) -> Result<()> {
    let files: Vec<i64> = keys_of(touched, &["store_files"])
        .filter_map(|k| k.first().copied())
        .collect();
    sqlx::query(
        "UPDATE store_files SET unreferenced_since = NULL
          WHERE id IN (SELECT value FROM json_each(?))
            AND book_id IS NOT NULL AND unreferenced_since IS NOT NULL",
    )
    .bind(serde_json::to_string(&files)?)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "UPDATE store_files
            SET unreferenced_since = coalesce(
                    (SELECT since FROM temp.bookmole_file_left_before AS b
                      WHERE b.sha256 = store_files.sha256),
                    unixepoch())
          WHERE book_id IS NULL AND unreferenced_since IS NULL",
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Gives the place and the ask here of each record the apply left with no book to the record of
/// the same bytes of the book its book became, where that one has none, as a fold made here does:
/// a fold elsewhere of two books holding the same bytes arrives as the record of the book that
/// went left with no book. A book removed for good became none, so its record keeps its place, as
/// on the device that removed it.
async fn places_to_kept_books(conn: &mut SqliteConnection) -> Result<()> {
    let left: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT l.id, l.book_id, m.mark
           FROM temp.bookmole_file_left_book l JOIN main.store_files f ON f.id = l.id,
                temp.bookmole_ids_gone_mark m
          WHERE f.book_id IS NULL",
    )
    .fetch_all(&mut *conn)
    .await?;
    for (file, book, mark) in left {
        if let Some(kept) = super::books::holding_since(conn, book, mark).await? {
            super::books::hand_place_to(conn, file, kept).await?;
        }
    }
    Ok(())
}

/// Stops recording what [`date_files_of_no_book`] and [`places_to_kept_books`] read.
async fn forget_files_left_before(conn: &mut SqliteConnection) -> Result<()> {
    for sql in [
        "DROP TRIGGER IF EXISTS temp.bookmole_file_left_gone",
        "DROP TRIGGER IF EXISTS temp.bookmole_file_left_taken",
        "DROP TABLE IF EXISTS temp.bookmole_file_left_before",
        "DROP TRIGGER IF EXISTS temp.bookmole_file_left_book",
        "DROP TABLE IF EXISTS temp.bookmole_file_left_book",
        "DROP TABLE IF EXISTS temp.bookmole_ids_gone_mark",
    ] {
        sqlx::query(sql).execute(&mut *conn).await?;
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// Off, the repair leaves a Zotero record on a book folded away, as a test of the fold trail
    /// alone needs.
    pub(crate) static FOLLOW_FOLDS: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

#[cfg(test)]
fn follows_folds() -> bool {
    FOLLOW_FOLDS.with(std::cell::Cell::get)
}

#[cfg(not(test))]
fn follows_folds() -> bool {
    true
}

/// Brings what this device derives from synced rows in line after an apply that wrote
/// `touched`, which ran after [`watch_covers`]: the date a file was left by its book, and its place
/// given to the record of the same bytes of the book its book became; sort keys;
/// a cover file carried from a row a merge gave up; a downloaded cover whose URL changed
/// elsewhere forgotten here, so the book reads as one whose cover is to be fetched and the old
/// file as unused (a cover from a file on this device is its own origin and stays); the notes
/// index. `vault` is where notes' files live, to check their paths against. Work is proportional
/// to `touched`, but for the dating, which reads every file of no book after an apply that wrote
/// a book or a file.
pub(crate) async fn repair(
    conn: &mut SqliteConnection,
    touched: &[Touched],
    vault: Option<&Path>,
) -> Result<Repaired> {
    super::books::ids_gone_by_sync(conn, touched).await?;
    // A fold that arrived may have joined the two ends of a tie another device was writing.
    if touched
        .iter()
        .any(|t| t.collection == "item_relations" || t.collection == "books")
    {
        super::item_relations::drop_self_ties(conn).await?;
    }
    let before = covers_before(conn).await?;
    let files_before = cover_files_before(conn).await?;
    if touched
        .iter()
        .any(|t| matches!(t.collection.as_str(), "books" | "store_files"))
    {
        date_files_of_no_book(conn, touched).await?;
        places_to_kept_books(conn).await?;
    }
    forget_files_left_before(conn).await?;
    let books: BTreeSet<i64> = keys_of(touched, &["books"])
        .filter_map(|k| k.first().copied())
        .collect();
    let notes: BTreeSet<i64> = keys_of(touched, &["notes", "note_bodies"])
        .filter_map(|k| k.first().copied())
        .collect();

    let mut kept = HashMap::new();
    for t in touched
        .iter()
        .filter(|t| t.collection == "books" && !t.deleted)
    {
        if let Some(&id) = ids(&t.key).first() {
            kept.insert(t.gid, id);
        }
    }
    let folds: Vec<(i64, i64)> = touched
        .iter()
        .filter(|t| t.collection == "books" && t.deleted)
        .filter_map(|t| {
            let (&gone, &to) = (ids(&t.key).first()?, kept.get(&t.gid)?);
            (gone != to).then_some((gone, to))
        })
        .collect();
    if follows_folds() {
        super::zotero::follow_folds_in(conn, &folds).await?;
    }
    for &id in &books {
        let exists: Option<i64> = sqlx::query_scalar("SELECT 1 FROM books WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?;
        if exists.is_some() {
            super::books::refresh_sort_keys(conn, id).await?;
            let downloaded_cover_moved = before.get(&id).is_some_and(|(url_changed, cover)| {
                *url_changed
                    && cover
                        .cover_path
                        .as_deref()
                        .is_some_and(crate::images::downloaded)
            });
            if downloaded_cover_moved || synced_cover_dropped(conn, id, &files_before).await? {
                forget_cover(conn, id).await?;
            }
            continue;
        }
        let Some((_, cover)) = before.get(&id).filter(|(_, c)| c.cover_path.is_some()) else {
            continue;
        };
        let merged_into = touched
            .iter()
            .filter(|t| t.collection == "books" && t.deleted && ids(&t.key).first() == Some(&id))
            .find_map(|t| kept.get(&t.gid).filter(|&&to| to != id));
        if let Some(&to) = merged_into {
            carry_cover(conn, to, cover).await?;
        }
    }
    // Every note sharing a path, by key, with one the apply wrote, removed or moved is decided
    // again, so who owns a file depends on the rows alone, not on the order they arrived in.
    let mut keys: BTreeSet<String> = paths_before(conn)
        .await?
        .iter()
        .map(|p| super::notes::path_key(p))
        .collect();
    let mut titles = super::notes::Titles::read();
    let mut present = Vec::new();
    for &note in &notes {
        let path: Option<String> = sqlx::query_scalar("SELECT file_path FROM notes WHERE id = ?")
            .bind(note)
            .fetch_optional(&mut *conn)
            .await?;
        match path {
            Some(path) => {
                keys.insert(super::notes::path_key(&path));
                present.push(note);
            }
            None => super::notes::reindex_stored(conn, note, &mut titles).await?,
        }
    }
    let gone = notes_gone(conn).await?;
    super::note_files::note_rows_arrived(conn, &present, &gone).await?;
    let refused_notes =
        super::notes::settle_groups(conn, &keys, |path| acceptable(vault, path), &mut titles)
            .await?;
    if touched
        .iter()
        .any(|t| ["books", "copies", "readings", "not_duplicates"].contains(&t.collection.as_str()))
    {
        forget_self_marks(conn).await?;
    }
    // Last: refreshing sort keys above is itself a change that can make two books alike.
    let arrived = arrived(conn).await?;
    Ok(Repaired {
        refused_notes,
        arrived,
    })
}

/// Deletes the marks that name one record twice: the reader marked two rows as two things on one
/// device while another declared them one. The only write here that is sent: no later change can
/// make such a mark mean anything, so its delete cannot undo one.
async fn forget_self_marks(conn: &mut SqliteConnection) -> Result<()> {
    sqlx::query(
        "DELETE FROM not_duplicates
          WHERE copy_a = copy_b OR reading_a = reading_b OR book_a = book_b",
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Whether another device let go of the cover sync carried for book `id`, so that its cover is
/// the one its URL gives, while this device still shows the cover let go of. A cover of this
/// device's own that sync never carried is kept.
async fn synced_cover_dropped(
    conn: &mut SqliteConnection,
    id: i64,
    files_before: &HashMap<i64, Option<Vec<u8>>>,
) -> Result<bool> {
    let Some(Some(was)) = files_before.get(&id) else {
        return Ok(false);
    };
    let (now, path): (Option<Vec<u8>>, Option<String>) = sqlx::query_as(&format!(
        "SELECT {}, cover_path FROM books WHERE id = ?",
        super::books::SHOWN_COVER
    ))
    .bind(id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(now.is_none() && shows(path.as_deref(), was))
}

/// Forgets the downloaded file of a book whose cover URL another device changed; only local
/// columns.
async fn forget_cover(conn: &mut SqliteConnection, id: i64) -> Result<()> {
    sqlx::query(
        "UPDATE books SET cover_path = NULL, cover_thumb_path = NULL, cover_width = NULL,
                cover_height = NULL, cover_accent = NULL
          WHERE id = ? AND cover_path IS NOT NULL",
    )
    .bind(id)
    .execute(conn)
    .await?;
    Ok(())
}
