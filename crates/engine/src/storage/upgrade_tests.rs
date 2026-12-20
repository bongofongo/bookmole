//! Libraries an earlier build left synced, half-way through a sync, or half-way through their
//! first install take this build's update and go on syncing; and an earlier build keeps what this
//! one sends that it has no table for.

use std::str::FromStr;

use fongo_sync_sqlite::Replica;
use sqlx::migrate::Migrate;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{Connection, SqliteConnection};

use super::{MIGRATOR, Storage, capture_installed};
use crate::refs::RefKind;

/// The first migration of this build's update.
const FIRST_LATER: i64 = 58;
const PASSAGE: &str = "Who can quit young lives after being long in company with them?";

struct Older {
    _dir: tempfile::TempDir,
    url: String,
    conn: SqliteConnection,
}

/// A library on file as the build before this update left it, with `books` books each with a
/// highlight and a copy.
async fn older(books: usize, below: i64) -> Older {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("app.db").display());
    let opts = SqliteConnectOptions::from_str(&url)
        .unwrap()
        .create_if_missing(true)
        .foreign_keys(true);
    let mut conn = SqliteConnection::connect_with(&opts).await.unwrap();
    conn.ensure_migrations_table().await.unwrap();
    for m in MIGRATOR.iter().filter(|m| m.version < below) {
        conn.apply(m).await.unwrap();
    }
    for n in 0..books {
        let book: i64 = sqlx::query_scalar(
            "INSERT INTO books (title, created_at, last_modified) VALUES (?, 0, 0) RETURNING id",
        )
        .bind(format!("Middlemarch, volume {n}"))
        .fetch_one(&mut conn)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO highlights (book_id, text, source, origin, pos_kind, pos0, identity_hash,
                                     created_at)
             VALUES (?1, ?2, 'koreader', 'koreader', 'koreader_xpointer',
                     '/body/DocFragment[80]/body/p[3]/text().0', 'v2:' || ?1, 0)",
        )
        .bind(book)
        .bind(PASSAGE)
        .execute(&mut conn)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO copies (book_id, form, tenure, learned_from, created_at, updated_at)
             VALUES (?, 'print', 'own', 'user', 0, 0)",
        )
        .bind(book)
        .execute(&mut conn)
        .await
        .unwrap();
    }
    Older {
        _dir: dir,
        url,
        conn,
    }
}

async fn triggers_on(conn: &mut SqliteConnection, table: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'trigger' AND tbl_name = ? ORDER BY name",
    )
    .bind(table)
    .fetch_all(conn)
    .await
    .unwrap()
}

fn newest() -> i64 {
    MIGRATOR.iter().map(|m| m.version).max().unwrap()
}

async fn latest(conn: &mut SqliteConnection) -> i64 {
    sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations WHERE success = 1")
        .fetch_one(conn)
        .await
        .unwrap()
}

/// What a reader sees, without the local ids that differ between devices.
async fn view(s: &Storage) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT b.title || ' | ' || h.text || ' | ' || h.origin || ' | ' || c.form
           FROM books b JOIN highlights h ON h.book_id = b.id JOIN copies c ON c.book_id = b.id
          ORDER BY b.title",
    )
    .fetch_all(s.pool())
    .await
    .unwrap()
}

/// Sends what each side has to the other until neither has anything.
async fn exchange(a: &Storage, b: &Storage) {
    let replica = crate::sync::replica().unwrap();
    for _ in 0..6 {
        let mut moved = false;
        for (from, to) in [(a, b), (b, a)] {
            let mut conn = from.pool().acquire().await.unwrap();
            replica.collect(&mut conn).await.unwrap();
            let out = replica.outbox(&mut conn, 100_000).await.unwrap();
            drop(conn);
            if out.changes.is_empty() {
                continue;
            }
            moved = true;
            crate::sync::receive(to, &replica, &out.changes)
                .await
                .unwrap();
            let mut conn = from.pool().acquire().await.unwrap();
            replica.acknowledge(&mut conn, out.through).await.unwrap();
        }
        if !moved {
            return;
        }
    }
    panic!("the two libraries kept sending changes");
}

async fn installed_fresh() -> (tempfile::TempDir, Storage) {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("app.db").display());
    let s = Storage::connect(&url).await.unwrap();
    let replica = crate::sync::replica().unwrap();
    replica
        .install(&mut s.pool().acquire().await.unwrap())
        .await
        .unwrap();
    (dir, s)
}

/// The vocabularies open in place: every trigger on the two tables, sync's capture among them,
/// is there after the update, nothing the update wrote is sent, and the next write is.
#[tokio::test]
async fn a_synced_library_keeps_its_capture_through_the_update() {
    let mut old = older(3, FIRST_LATER).await;
    let replica = crate::sync::replica_of_tables(&mut old.conn).await;
    replica.install(&mut old.conn).await.unwrap();
    replica.collect(&mut old.conn).await.unwrap();
    let sent = replica.outbox(&mut old.conn, 10_000).await.unwrap();
    replica
        .acknowledge(&mut old.conn, sent.through)
        .await
        .unwrap();
    let before = [
        triggers_on(&mut old.conn, "highlights").await,
        triggers_on(&mut old.conn, "copies").await,
    ];
    assert!(
        before[0].iter().any(|t| t.starts_with("fongo_")),
        "{before:?}"
    );
    old.conn.close().await.unwrap();

    let s = Storage::connect(&old.url).await.unwrap();
    let replica = crate::sync::replica().unwrap();
    let mut conn = s.pool().acquire().await.unwrap();
    assert_eq!(latest(&mut conn).await, newest());
    assert!(capture_installed(&mut conn).await.unwrap());
    let after = [
        triggers_on(&mut conn, "highlights").await,
        triggers_on(&mut conn, "copies").await,
    ]
    .map(|names| {
        // The event log's triggers are new with the update; they are tested in storage::events.
        names
            .into_iter()
            .filter(|t| !t.starts_with("bookmole_ev_"))
            .collect::<Vec<_>>()
    });
    assert_eq!(after, before);
    assert_eq!(replica.collect(&mut conn).await.unwrap(), 0);

    sqlx::query("UPDATE highlights SET origin = 'scanned_margin' WHERE id = 1")
        .execute(&mut *conn)
        .await
        .unwrap();
    assert_eq!(replica.collect(&mut conn).await.unwrap(), 1);
}

/// Two devices of an earlier build mid-sync: one has sent highlights whose books the other has
/// not had yet, so it keeps them unwritten, and the sender has not heard that they arrived. Both take the
/// update, and the next sync brings them level.
#[tokio::test]
async fn a_library_mid_sync_finishes_its_sync_after_the_update() {
    let mut a = older(3, FIRST_LATER).await;
    let mut b = older(0, FIRST_LATER).await;
    let ra = crate::sync::replica_of_tables(&mut a.conn).await;
    let rb = crate::sync::replica_of_tables(&mut b.conn).await;
    ra.install(&mut a.conn).await.unwrap();
    rb.install(&mut b.conn).await.unwrap();
    ra.collect(&mut a.conn).await.unwrap();
    let out = ra.outbox(&mut a.conn, 10_000).await.unwrap();
    let highlights: Vec<_> = out
        .changes
        .iter()
        .filter(|c| c.collection == "highlights")
        .cloned()
        .collect();
    let applied = rb.apply(&mut b.conn, &highlights).await.unwrap();
    assert!(applied.accepted > 0);
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM highlights")
        .fetch_one(&mut b.conn)
        .await
        .unwrap();
    assert_eq!(rows, 0, "no highlight is written before its book arrives");
    a.conn.close().await.unwrap();
    b.conn.close().await.unwrap();

    let sa = Storage::connect(&a.url).await.unwrap();
    let sb = Storage::connect(&b.url).await.unwrap();
    exchange(&sa, &sb).await;
    let seen = view(&sa).await;
    assert_eq!(seen.len(), 3);
    assert_eq!(view(&sb).await, seen);
}

/// A first install an earlier build began and did not finish: the update goes ahead, and the
/// install finishes, so another device gets every row.
#[tokio::test]
async fn an_unfinished_first_install_finishes_after_the_update() {
    let mut old = older(4, FIRST_LATER).await;
    let replica = crate::sync::replica_of_tables(&mut old.conn).await;
    assert!(replica.install_step(&mut old.conn, 1).await.unwrap().more);
    old.conn.close().await.unwrap();

    let s = Storage::connect(&old.url).await.unwrap();
    let mut conn = s.pool().acquire().await.unwrap();
    assert_eq!(latest(&mut conn).await, newest());
    assert!(capture_installed(&mut conn).await.unwrap());
    drop(conn);
    let (_dir, other) = installed_fresh().await;
    exchange(&s, &other).await;
    let seen = view(&s).await;
    assert_eq!(seen.len(), 4);
    assert_eq!(view(&other).await, seen);
}

/// A device of the build before references keeps the ones a newer device sends, with nothing
/// held or refused; once it takes the update they are rows, naming its own highlight.
#[tokio::test]
async fn an_earlier_build_keeps_references_it_has_no_table_for() {
    let (_dir, newer) = installed_fresh().await;
    let book = newer
        .upsert_book(
            &crate::book::Book {
                title: Some("Middlemarch".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let h = newer
        .insert_highlight(
            book,
            &crate::storage::NewHighlight {
                text: PASSAGE.into(),
                chapter: None,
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
    let replica = crate::sync::replica().unwrap();
    let mut conn = newer.pool().acquire().await.unwrap();
    replica.collect(&mut conn).await.unwrap();
    drop(conn);
    let r = newer.ensure_ref(RefKind::Passage, h).await.unwrap();
    let mut conn = newer.pool().acquire().await.unwrap();
    replica.collect(&mut conn).await.unwrap();
    let out = replica.outbox(&mut conn, 10_000).await.unwrap();
    drop(conn);
    assert!(out.changes.iter().any(|c| c.collection == "passage_refs"));

    let mut old = older(0, FIRST_LATER + 1).await;
    let earlier: Replica = crate::sync::replica_of_tables(&mut old.conn).await;
    earlier.install(&mut old.conn).await.unwrap();
    let applied = earlier.apply(&mut old.conn, &out.changes).await.unwrap();
    assert_eq!(applied.waiting, 0);
    let there: i64 = sqlx::query_scalar("SELECT id FROM highlights")
        .fetch_one(&mut old.conn)
        .await
        .unwrap();
    old.conn.close().await.unwrap();

    let s = Storage::connect(&old.url).await.unwrap();
    assert_eq!(
        s.resolve_ref(Some(RefKind::Passage), r).await.unwrap(),
        Some((RefKind::Passage, there))
    );
}

/// An update is told once, as `upgraded` from the schema the library had; a new library and a
/// second open tell none.
#[tokio::test]
async fn an_update_is_told_once_in_the_event_log() {
    let upgrades = async |s: &Storage| -> Vec<(String, String)> {
        sqlx::query_as("SELECT entity, facet FROM events WHERE change = 'upgraded'")
            .fetch_all(s.pool())
            .await
            .unwrap()
    };
    let old = older(1, newest()).await;
    old.conn.close().await.unwrap();
    let s = Storage::connect(&old.url).await.unwrap();
    let told = [(
        "library".to_owned(),
        format!(r#"{{"from":{},"to":{}}}"#, newest() - 1, newest()),
    )];
    assert_eq!(upgrades(&s).await, told);
    s.pool().close().await;
    let s = Storage::connect(&old.url).await.unwrap();
    assert_eq!(upgrades(&s).await, told);

    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("app.db").display());
    let new = Storage::connect(&url).await.unwrap();
    assert_eq!(upgrades(&new).await, []);
}

/// A note as an earlier build stored it, with its body kept and indexed or not.
async fn old_note(
    conn: &mut SqliteConnection,
    id: i64,
    title: &str,
    body: Option<&str>,
    indexed: bool,
) {
    sqlx::query(
        "INSERT INTO notes (id, file_path, title, kind, created_at, last_modified)
         VALUES (?1, ?2 || '.md', ?2, 'note', ?1, ?1)",
    )
    .bind(id)
    .bind(title)
    .execute(&mut *conn)
    .await
    .unwrap();
    if let Some(body) = body {
        sqlx::query("INSERT INTO note_bodies (note_id, body) VALUES (?, ?)")
            .bind(id)
            .bind(body)
            .execute(&mut *conn)
            .await
            .unwrap();
    }
    if indexed {
        sqlx::query("INSERT INTO notes_fts (rowid, title, body) VALUES (?, ?, ?)")
            .bind(id)
            .bind(title)
            .bind(body.unwrap_or(""))
            .execute(&mut *conn)
            .await
            .unwrap();
    }
}

/// The update reads every indexed note's links again from the body stored for it, once: a note
/// with no stored body keeps the links it had, and each reader answers as it did.
#[tokio::test]
async fn links_are_read_again_once_from_stored_bodies() {
    const NOTE_LINKS: i64 = 62;
    const PASSAGE_REF: &str = "01hzy5k6v3g4q8w2n7j9x0rbta";
    let mut old = older(1, NOTE_LINKS).await;
    let highlight: i64 = sqlx::query_scalar("SELECT id FROM highlights")
        .fetch_one(&mut old.conn)
        .await
        .unwrap();
    sqlx::query("INSERT INTO passage_refs (ref, highlight_id, created_at) VALUES (?, ?, 0)")
        .bind(PASSAGE_REF)
        .bind(highlight)
        .execute(&mut old.conn)
        .await
        .unwrap();
    let vocation_body = format!(
        "See [[Lydgate#Choice]], [[Rosamond]] and [the passage](bookmole://passage/{PASSAGE_REF})."
    );
    // (id, title, stored body, in the full-text index)
    for (id, title, body, indexed) in [
        (1, "Vocation", Some(vocation_body.as_str()), true),
        (2, "Lydgate", Some(""), true),
        (3, "Unstored", None, true),
        (4, "Unindexed", Some("[[Vocation]]"), false),
    ] {
        old_note(&mut old.conn, id, title, body, indexed).await;
    }
    // As the earlier build kept them.
    for (from, target, to) in [
        (1, "Lydgate", Some(2)),
        (1, "Rosamond", None),
        (3, "Vocation", Some(1)),
    ] {
        sqlx::query("INSERT INTO note_links (from_note, to_note, target_title) VALUES (?, ?, ?)")
            .bind(from)
            .bind(to)
            .bind(target)
            .execute(&mut old.conn)
            .await
            .unwrap();
    }
    old.conn.close().await.unwrap();

    let s = Storage::connect(&old.url).await.unwrap();
    let due: i64 = sqlx::query_scalar("SELECT count(*) FROM note_links_due")
        .fetch_one(s.pool())
        .await
        .unwrap();
    assert_eq!(due, 0);
    let out = s.note_links_out(1).await.unwrap();
    let shape: Vec<_> = out
        .iter()
        .map(|l| {
            (
                l.form.as_str(),
                l.title.as_deref(),
                l.resolved,
                l.span.clone(),
            )
        })
        .collect();
    let at = |s: &str| {
        let start = vocation_body.find(s).unwrap();
        Some(start..start + s.len())
    };
    let uri = format!("[the passage](bookmole://passage/{PASSAGE_REF})");
    assert_eq!(
        shape,
        [
            (
                "wikilink",
                Some("Lydgate"),
                Some((RefKind::Note, 2)),
                at("[[Lydgate#Choice]]")
            ),
            ("wikilink", Some("Rosamond"), None, at("[[Rosamond]]")),
            ("uri", None, Some((RefKind::Passage, highlight)), at(&uri)),
        ]
    );
    let carried = s.note_links_out(3).await.unwrap();
    assert_eq!(carried.len(), 1);
    assert_eq!(carried[0].span, None);
    assert_eq!(carried[0].note_id, Some(1));
    assert!(s.note_links_out(4).await.unwrap().is_empty());

    let titles = |links: Vec<crate::storage::OutgoingLink>| -> Vec<String> {
        links.into_iter().map(|l| l.target_title).collect()
    };
    assert_eq!(
        titles(s.outgoing_links(1).await.unwrap()),
        ["Lydgate", "Rosamond"]
    );
    let ids = |notes: Vec<crate::storage::NoteRecord>| -> Vec<i64> {
        notes.into_iter().map(|n| n.id).collect()
    };
    assert_eq!(ids(s.backlinks(1).await.unwrap()), [3]);
    assert_eq!(ids(s.backlinks(2).await.unwrap()), [1]);

    sqlx::query("UPDATE note_bodies SET body = '' WHERE note_id = 1")
        .execute(s.pool())
        .await
        .unwrap();
    s.pool().close().await;
    let s = Storage::connect(&old.url).await.unwrap();
    assert_eq!(
        s.note_links_out(1).await.unwrap().len(),
        3,
        "a second open read the links again"
    );
}

/// How long the first open after the update takes over `notes` notes with links, each reading
/// its links again. Run by hand: `cargo test -p bookmole --lib reading_links_again -- --ignored
/// --nocapture`.
#[tokio::test]
#[ignore = "a measurement, not a check"]
async fn reading_links_again_over_a_large_library_is_timed() {
    for notes in [10_000, 20_000] {
        let mut old = older(0, 62).await;
        for sql in [
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE ? > i)
             INSERT INTO notes (id, file_path, title, kind, created_at, last_modified)
             SELECT i, 'n' || i || '.md', 'Note ' || i, 'note', i, i FROM n",
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE ? > i)
             INSERT INTO note_bodies (note_id, body)
             SELECT i, 'On [[Note ' || (1 + (i * 7) % ?1) || ']] and [[Note ' || (1 + (i * 13) % ?1)
                    || '#Prelude]], with [a passage](bookmole://passage/'
                    || printf('%026d', i) || ').' || char(10) || char(10)
                    || 'Who can quit young lives after being long in company with them? ^b' || i
               FROM n",
            "INSERT INTO notes_fts (rowid, title, body)
             SELECT n.id, n.title, b.body FROM notes n JOIN note_bodies b ON b.note_id = n.id",
            "INSERT INTO note_links (from_note, to_note, target_title)
             SELECT id, 1 + (id * 7) % ?1, 'Note ' || (1 + (id * 7) % ?1) FROM notes",
        ] {
            sqlx::query(sql)
                .bind(notes)
                .execute(&mut old.conn)
                .await
                .unwrap();
        }
        for m in MIGRATOR.iter().filter(|m| m.version >= 62) {
            old.conn.apply(m).await.unwrap();
        }
        let started = std::time::Instant::now();
        let read = super::note_links::reindex_due(&mut old.conn).await.unwrap();
        let reading = started.elapsed();
        assert_eq!(read, usize::try_from(notes).unwrap());
        old.conn.close().await.unwrap();
        let started = std::time::Instant::now();
        let s = Storage::connect(&old.url).await.unwrap();
        let open = started.elapsed();
        let links: i64 = sqlx::query_scalar("SELECT count(*) FROM note_links")
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert_eq!(links, 3 * notes);
        eprintln!("{notes} notes: reading links again took {reading:?}; the open after, {open:?}");
    }
}
