//! A book removed for good on another device, as it reaches this one.
//!
//! The remover deletes the book's work (passages, readings, cards, copies, days read, list
//! places) before the book itself and clears the book from its notes and stored files, so each
//! of those reaches this device no later than the book's own deletion. Work still under the book
//! here once the deletion arrives, and not named by it, is work the remover never saw. What of
//! it this device wrote is moved, before the deletion is merged over it, to a new book in
//! Recently deleted. Work another device wrote is left to that device.

use std::collections::{HashMap, HashSet};

use fongo_sync_client::Error as ClientError;
use fongo_sync_sqlite::core::{Change, DELETED, Gid, Value};
use fongo_sync_sqlite::{Made, Replica};
use sqlx::SqliteConnection;

use crate::storage::{GoneBook, RemovalNoticeKind};

/// Minted collections of work under a book, each with the field its making writes.
const MINTED_WORK: [(&str, &str); 6] = [
    ("highlights", "created_at"),
    ("readings", "created_at"),
    ("flashcards", "created_at"),
    ("copies", "created_at"),
    ("notes", "created_at"),
    ("store_files", "added_at"),
];

/// What an apply that removes books for good is judged against, read and written in its
/// transaction before it.
#[derive(Debug, Default)]
pub(crate) struct Departing {
    books: Vec<DepartingBook>,
    /// Notes linked to a departing book, its passages or its readings, whose files were not due
    /// before the apply, with what their files are made of.
    notes: Vec<(i64, NoteShape)>,
}

#[derive(Debug)]
struct DepartingBook {
    id: i64,
    book: GoneBook,
    /// In the library here, not in Recently deleted.
    shown: bool,
    isbn_10: Option<String>,
    isbn_13: Option<String>,
    /// The new book this device's unseen work was moved to.
    moved_to: Option<i64>,
}

/// A book's title, authors, removal and ISBNs.
type BookRow = (String, String, Option<i64>, Option<String>, Option<String>);

type NoteShape = (
    Option<i64>,
    String,
    String,
    String,
    Option<i64>,
    Option<String>,
    Option<String>,
);

fn app(e: impl Into<crate::error::EngineError>) -> ClientError {
    ClientError::Application(Box::new(e.into()))
}

/// Before an apply of `changes`: finds the books here it deletes, and moves the work under them
/// that this device wrote and the remover never saw to a new book each.
pub(crate) async fn before(
    conn: &mut SqliteConnection,
    replica: &Replica,
    changes: &[Change],
    now: i64,
) -> Result<Departing, ClientError> {
    let mut gids: Vec<Gid> = changes
        .iter()
        .filter(|c| c.collection == "books" && c.field == DELETED && c.value == Value::Int(1))
        .map(|c| c.gid)
        .collect();
    gids.sort_unstable();
    gids.dedup();
    let mut books: Vec<DepartingBook> = Vec::new();
    for gid in gids {
        let Some(key) = replica.key_for_gid(&mut *conn, "books", gid).await? else {
            continue;
        };
        let Some(id) = first_key(&key) else { continue };
        if books.iter().any(|b| b.id == id) {
            continue;
        }
        // A deletion that is not a removal for good, such as a fold of two books into one,
        // takes what was written under the book with it.
        let mut names = vec![gid.to_hex()];
        if let Some(own) = replica.gid_of(&mut *conn, "books", id).await? {
            names.push(own.to_hex());
        }
        if !removed_for_good(conn, changes, &names).await? {
            continue;
        }
        let row: Option<BookRow> = sqlx::query_as(
            "SELECT title, authors, removed_at, isbn_10, isbn_13 FROM books WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?;
        let Some((title, authors, removed_at, isbn_10, isbn_13)) = row else {
            continue;
        };
        books.push(DepartingBook {
            id,
            book: GoneBook {
                title,
                authors: serde_json::from_str(&authors).unwrap_or_default(),
            },
            shown: removed_at.is_none(),
            isbn_10,
            isbn_13,
            moved_to: None,
        });
    }
    if books.is_empty() {
        return Ok(Departing::default());
    }
    let named = named_by(conn, replica, changes).await?;
    for book in &mut books {
        let unseen = unseen_work(conn, replica, book.id, &named).await?;
        let days = unseen_days(conn, replica, book.id, &named).await?;
        if unseen.values().all(Vec::is_empty) && days.is_empty() {
            continue;
        }
        let new = new_book_from(conn, book.id, now).await?;
        for (table, ids) in &unseen {
            if ids.is_empty() {
                continue;
            }
            sqlx::query(&format!(
                "UPDATE {table} SET book_id = ?1 WHERE id IN (SELECT value FROM json_each(?2))"
            ))
            .bind(new)
            .bind(serde_json::to_string(ids).map_err(app)?)
            .execute(&mut *conn)
            .await?;
        }
        move_days(conn, book.id, new, &days).await?;
        crate::storage::newer_work_in(&mut *conn, &[new], now)
            .await
            .map_err(app)?;
        book.moved_to = Some(new);
    }
    let ids: Vec<i64> = books.iter().map(|b| b.id).collect();
    let notes = note_shapes(conn, &ids).await?;
    Ok(Departing { books, notes })
}

/// After the apply and its repair: says which books went, gives each new book the ISBNs its old
/// one had, now free, and leaves the files of notes that only lost their book as they are.
pub(crate) async fn after(
    conn: &mut SqliteConnection,
    departing: &Departing,
    now: i64,
) -> Result<(), ClientError> {
    for book in &departing.books {
        let gone: bool = sqlx::query_scalar("SELECT NOT EXISTS (SELECT 1 FROM books WHERE id = ?)")
            .bind(book.id)
            .fetch_one(&mut *conn)
            .await?;
        if let Some(new) = book.moved_to {
            if gone {
                for (column, isbn) in [("isbn_10", &book.isbn_10), ("isbn_13", &book.isbn_13)] {
                    let Some(isbn) = isbn else { continue };
                    sqlx::query(&format!(
                        "UPDATE books SET {column} = ?1 WHERE id = ?2
                            AND NOT EXISTS (SELECT 1 FROM books WHERE {column} = ?1)"
                    ))
                    .bind(isbn)
                    .bind(new)
                    .execute(&mut *conn)
                    .await?;
                }
            }
            crate::storage::add_removal_notice(
                &mut *conn,
                RemovalNoticeKind::Moved,
                &book.book,
                Some(new),
                now,
            )
            .await
            .map_err(app)?;
        }
        if gone && book.shown {
            crate::storage::add_removal_notice(
                &mut *conn,
                RemovalNoticeKind::RemovedElsewhere,
                &book.book,
                None,
                now,
            )
            .await
            .map_err(app)?;
        }
    }
    for (note, before) in &departing.notes {
        let Some(after) = note_shape(conn, *note).await? else {
            continue;
        };
        let unlinked = after.0.is_none() || after.0 == before.0;
        if unlinked
            && (&after.1, &after.2, &after.3, after.4, &after.5, &after.6)
                == (
                    &before.1, &before.2, &before.3, before.4, &before.5, &before.6,
                )
        {
            sqlx::query("DELETE FROM note_files_due WHERE note_id = ?")
                .bind(note)
                .execute(&mut *conn)
                .await?;
        }
    }
    Ok(())
}

/// Whether `changes`, or what this device holds, say that the book of one of `names` (its ids in
/// sync, in hex) was removed for good.
async fn removed_for_good(
    conn: &mut SqliteConnection,
    changes: &[Change],
    names: &[String],
) -> Result<bool, ClientError> {
    if changes.iter().any(|c| {
        c.collection == "books_gone"
            && c.field == "book"
            && matches!(&c.value, Value::Text(t) if names.contains(t))
    }) {
        return Ok(true);
    }
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM books_gone WHERE book IN (SELECT value FROM json_each(?)))",
    )
    .bind(serde_json::to_string(names).map_err(app)?)
    .fetch_one(&mut *conn)
    .await?)
}

/// For each collection of work, the groups of rows `changes` deletes or takes off their book,
/// read as their groups' ids here.
async fn named_by(
    conn: &mut SqliteConnection,
    replica: &Replica,
    changes: &[Change],
) -> Result<HashMap<String, HashSet<Gid>>, ClientError> {
    let mut named: HashMap<String, HashSet<Gid>> = HashMap::new();
    for c in changes {
        let work =
            MINTED_WORK.iter().any(|(t, _)| *t == c.collection) || c.collection == "reading_events";
        if !work || !(c.field == DELETED || c.field == "book_id") {
            continue;
        }
        let (group, _) = replica.group_of(&mut *conn, &c.collection, c.gid).await?;
        let set = named.entry(c.collection.clone()).or_default();
        set.insert(c.gid);
        set.insert(group);
    }
    Ok(named)
}

/// Whether this device wrote the row the entity holds: made here, or found here when sync was
/// first installed and its making field written here.
async fn written_here(
    conn: &mut SqliteConnection,
    replica: &Replica,
    collection: &str,
    gid: Gid,
    making: &str,
) -> Result<bool, ClientError> {
    Ok(match replica.made(&mut *conn, collection, gid).await? {
        Some(Made::Here) => true,
        Some(Made::Adopted) => {
            replica
                .written_here(&mut *conn, collection, gid, &[making])
                .await?
                == Some(true)
        }
        _ => false,
    })
}

/// Rows of minted work under `book` that `named` leaves out and this device wrote, by table.
async fn unseen_work(
    conn: &mut SqliteConnection,
    replica: &Replica,
    book: i64,
    named: &HashMap<String, HashSet<Gid>>,
) -> Result<HashMap<&'static str, Vec<i64>>, ClientError> {
    let mut out = HashMap::new();
    for (table, making) in MINTED_WORK {
        let ids: Vec<i64> = sqlx::query_scalar(&format!(
            "SELECT id FROM {table} WHERE book_id = ? ORDER BY id"
        ))
        .bind(book)
        .fetch_all(&mut *conn)
        .await?;
        let mut mine = Vec::new();
        for id in ids {
            match replica.gid_of(&mut *conn, table, id).await? {
                // Never collected: written here since the last sync.
                None => mine.push(id),
                Some(gid) => {
                    if named.get(table).is_some_and(|s| s.contains(&gid)) {
                        continue;
                    }
                    if written_here(conn, replica, table, gid, making).await? {
                        mine.push(id);
                    }
                }
            }
        }
        out.insert(table, mine);
    }
    Ok(out)
}

/// Days read under `book` this device wrote that the apply's changes do not name, by key.
async fn unseen_days(
    conn: &mut SqliteConnection,
    replica: &Replica,
    book: i64,
    named: &HashMap<String, HashSet<Gid>>,
) -> Result<Vec<(String, String)>, ClientError> {
    let days: Vec<(String, String)> =
        sqlx::query_as("SELECT day, source FROM reading_events WHERE book_id = ? ORDER BY day")
            .bind(book)
            .fetch_all(&mut *conn)
            .await?;
    let mut mine = Vec::new();
    for (day, source) in days {
        let key = serde_json::to_string(&(book, &day, &source)).map_err(app)?;
        match replica
            .gid_for_key(&mut *conn, "reading_events", &key)
            .await?
        {
            None => mine.push((day, source)),
            Some(gid) => {
                if named
                    .get("reading_events")
                    .is_some_and(|s| s.contains(&gid))
                {
                    continue;
                }
                if written_here(conn, replica, "reading_events", gid, "created_at").await? {
                    mine.push((day, source));
                }
            }
        }
    }
    Ok(mine)
}

/// A day read is keyed by its book, so it moves as a new row at the new book's key.
async fn move_days(
    conn: &mut SqliteConnection,
    from: i64,
    to: i64,
    days: &[(String, String)],
) -> Result<(), ClientError> {
    if days.is_empty() {
        return Ok(());
    }
    let columns = other_columns(conn, "reading_events", &["book_id"]).await?;
    for (day, source) in days {
        sqlx::query(&format!(
            "INSERT INTO reading_events (book_id, {columns})
             SELECT ?1, {columns} FROM reading_events WHERE book_id = ?2 AND day = ?3 AND source = ?4"
        ))
        .bind(to)
        .bind(from)
        .bind(day)
        .bind(source)
        .execute(&mut *conn)
        .await?;
        sqlx::query("DELETE FROM reading_events WHERE book_id = ? AND day = ? AND source = ?")
            .bind(from)
            .bind(day)
            .bind(source)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

async fn other_columns(
    conn: &mut SqliteConnection,
    table: &str,
    except: &[&str],
) -> Result<String, ClientError> {
    let columns: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info(?)")
        .bind(table)
        .fetch_all(&mut *conn)
        .await?;
    Ok(columns
        .into_iter()
        .filter(|c| !except.contains(&c.as_str()))
        .collect::<Vec<_>>()
        .join(", "))
}

/// A new book in Recently deleted with `from`'s title and details, and no ISBN yet: `from` still
/// holds them until the apply deletes it, and sharing one would join the two.
async fn new_book_from(
    conn: &mut SqliteConnection,
    from: i64,
    now: i64,
) -> Result<i64, ClientError> {
    let columns = other_columns(
        conn,
        "books",
        &["id", "isbn_10", "isbn_13", "removed_at", "last_modified"],
    )
    .await?;
    Ok(sqlx::query_scalar(&format!(
        "INSERT INTO books ({columns}, removed_at, last_modified)
         SELECT {columns}, ?1, ?1 FROM books WHERE id = ?2 RETURNING id"
    ))
    .bind(now)
    .bind(from)
    .fetch_one(&mut *conn)
    .await?)
}

/// Notes linked to `books`, their passages or their readings, whose files are not due.
async fn note_shapes(
    conn: &mut SqliteConnection,
    books: &[i64],
) -> Result<Vec<(i64, NoteShape)>, ClientError> {
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM notes
          WHERE (book_id IN (SELECT value FROM json_each(?1))
                 OR highlight_id IN (SELECT id FROM highlights
                                      WHERE book_id IN (SELECT value FROM json_each(?1)))
                 OR reading_id IN (SELECT id FROM readings
                                    WHERE book_id IN (SELECT value FROM json_each(?1))))
            AND id NOT IN (SELECT note_id FROM note_files_due)",
    )
    .bind(serde_json::to_string(books).map_err(app)?)
    .fetch_all(&mut *conn)
    .await?;
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(shape) = note_shape(conn, id).await? {
            out.push((id, shape));
        }
    }
    Ok(out)
}

/// What a note's file is written from, besides its links: its book first, then its path, title,
/// kind, page, location and body.
async fn note_shape(
    conn: &mut SqliteConnection,
    id: i64,
) -> Result<Option<NoteShape>, ClientError> {
    Ok(sqlx::query_as(
        "SELECT n.book_id, n.file_path, n.title, n.kind, n.page, n.location, b.body
           FROM notes n LEFT JOIN note_bodies b ON b.note_id = n.id WHERE n.id = ?",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?)
}

fn first_key(key: &str) -> Option<i64> {
    serde_json::from_str::<Vec<serde_json::Value>>(key)
        .ok()?
        .first()?
        .as_i64()
}
