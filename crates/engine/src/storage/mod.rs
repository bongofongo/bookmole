mod annotation_alternatives;
pub(crate) mod begin;
mod book_files;
mod book_search;
mod books;
mod chunk;
pub(crate) mod clashes;
mod copies;
mod device_books;
mod duplicates;
pub(crate) mod events;
mod field_provenance;
mod flashcards;
mod fts;
pub(crate) mod highlights;
mod history;
pub(crate) mod identifiers;
mod imported_highlights;
mod item_fields;
pub(crate) mod item_records;
mod item_relations;
mod lists;
mod moments;
mod note_files;
mod note_links;
pub(crate) use note_files::record_note_file_in;
#[cfg(test)]
pub(crate) use note_links::backlinks_sql;
pub(crate) use note_links::{Reached, reaching_sql};
pub(crate) use notes::{KindTaken, reindex_note_in, take_kind_in};
pub(crate) use reader_values::{SHOWN_DETAILS, kind_sql, providers_kind_sql};
mod note_rows;
mod notes;
mod paired_devices;
mod provenance;
mod query;
mod query_pages;
mod ratings;
mod reader_values;
mod reading_events;
mod readings;
pub(crate) mod refs;
mod removals;
pub(crate) mod same_items;
mod search_cache;
mod settings;
mod sidecar_seen;
mod store_files;
pub(crate) mod zotero;
pub(crate) use store_files::{Arrival, NewStoreFile, sha256_hex};
#[cfg(test)]
mod cancel_tests;
#[cfg(test)]
mod save_by_id_tests;
pub(crate) mod synced;
#[cfg(test)]
mod upgrade_tests;
#[cfg(test)]
mod waits_tests;

pub use annotation_alternatives::AnnotationAlternative;
pub use book_files::BookFile;
pub use book_search::BookMatch;
#[cfg(test)]
pub(crate) use book_search::LibraryBook;
pub(crate) use book_search::{HeldFacts, LibraryIdentities};
pub use books::{BookSort, MergeReport};
pub(crate) use books::{CoverRef, SyncedCover, same_isbn};
/// Lets enrichment name columns the merge table knows rather than column-like strings.
pub(crate) use books::{
    field_pair, field_value, fields_said, merge_columns, merge_provider_record, provider_columns,
};
pub(crate) use chunk::Chunk;
pub use copies::{in_library_sql, touched_sql};
pub use device_books::LinkedBy;
pub(crate) use duplicates::Arrived;
pub use duplicates::{
    BookDuplicates, BooksAlike, CopyDuplicates, DuplicateKind, PossibleDuplicates,
    ReadingDuplicates, ReadingsAlike,
};
pub use field_provenance::{FieldSource, Source};
pub use flashcards::FlashcardRow;
pub use fts::{SearchHit, SearchSource};
pub(crate) use fts::{fts_phrase, fts_query};
pub(crate) use highlights::{DeviceDigest, Revision, is_ko_time};
pub use highlights::{Highlight, HighlightPosition, NewHighlight};
pub use history::{DayFact, MarkStamp, ReadFacts, ReadWindow};
pub use identifiers::{
    FIRST_RETRY_WAIT, ItemCandidate, ItemIdentifier, LONGEST_RETRY_WAIT, PendingItem,
};
pub use imported_highlights::imported_identity_hash;
pub use item_fields::{
    ItemField, ItemSuggestion, MAX_FIELD_NAME_LEN, MAX_FIELD_VALUE_LEN, MAX_SUGGESTION_LEN,
};
pub use item_relations::{HiddenTie, ItemPart, MAX_LOCATOR_LEN, PART_OF};
pub(crate) use moments::run_cutoff;
pub use moments::{Moment, MomentKind, RUN_MIN_DAYS, runs_of_days};
pub(crate) use note_files::{Looked, NoteFileRecord, NoteToWrite, note_bodies_contested};
pub use note_files::{NoteFileNotice, NoteFileNoticeKind};
pub use note_links::{Backlink, BodyLink};
pub use note_rows::{LinkEdge, NoteRowFacts, NoteRowFilter, NoteStamp};
pub use notes::{
    NewNoteMeta, NoteCitations, NoteFile, NoteRecord, NoteScope, OutgoingLink, RESURFACE_REST_DAYS,
    ResurfaceReason, Resurfaced, ResurfacedPassage, parse_local_date,
};
pub(crate) use notes::{file_owners, path_key};
pub use paired_devices::PairedDevice;
pub use provenance::BookTag;
pub use query::{
    BookFilter, BookQuery, BookSummary, KindFilter, LibraryScope, ReadingFilter, ReadingQuery,
    StatusFilter,
};
pub use ratings::{GOODREADS_STEP, Rating, RatingScale, goodreads_point};
pub use reading_events::{
    ActivitySummary, Confidence, DayActivity, DayRange, FillStats, MonthActivity, NewReadingEvent,
    ReadingEvent, RefillReport, SOURCE_KOREADER, SOURCE_LOCAL, SOURCE_VAULT, day_of_ko_datetime,
    day_of_unix,
};
pub(crate) use readings::DeviceNews;
pub use readings::{
    ReadCount, ReadNumbering, Reading, ReadingRow, ReadingSort, ReadingYears, STATUS_ABANDONED,
    STATUS_FINISHED, STATUS_READING, ko_datetime_to_unix,
};
pub use removals::{
    GoneBook, LeftBookFile, REMOVAL_WAIT_SECS, RemovalNotice, RemovalNoticeKind, RemovedBook,
    present_sql, removed_sql,
};
pub(crate) use removals::{
    add_notice as add_removal_notice, arrived_in as removals_arrived,
    before_apply as removals_before_apply, keep_folds_shown, newer_work_in,
    settle_in as settle_removals_in,
};
pub(crate) use search_cache::{KeptEntry, KeptRow};
pub use search_cache::{SEARCHES_KEPT_FOR, SearchCacheStatus};
pub use settings::{SETTING_KEY_MAX, Setting, is_setting_key};
pub use sidecar_seen::SidecarFacts;
pub use store_files::{CalibreFileRow, FileHome, FileHomeRow, StoreFile, StorePlace};
pub(crate) use zotero::{CHILD_TYPES, ZoteroRow};

use std::str::FromStr;

use fongo_sync_sqlite::Resume;
use sqlx::Connection;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection, SqlitePool, SqlitePoolOptions};

use crate::error::Result;

/// How long a statement waits for another connection's write lock before it fails. A sync, an
/// install or another process can hold the lock between its steps for a second or more, and
/// several writers waiting for the same gap can each miss a few.
pub(crate) const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
/// Ids sent in one query that reads many books' rows at once.
pub(crate) const IDS_PER_QUERY: usize = 10_000;

/// Whether SQLite answered `code` because another connection held what it needed.
pub(crate) fn sqlite_busy(code: i32) -> bool {
    matches!(code & 0xff, 5 | 6)
}

/// Whether `e` is SQLite's answer that another connection held what it needed.
pub(crate) fn sqlx_busy(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .and_then(|d| d.code())
        .and_then(|c| c.parse::<i32>().ok())
        .is_some_and(sqlite_busy)
}

#[derive(Debug, Clone)]
pub struct Storage {
    pool: SqlitePool,
    /// Every write of this storage is within a [`Chunk`]'s transaction.
    pinned: bool,
    /// Counts the commits made through `pool`, from the moment each is made, so a wait for
    /// events wakes at once on a write of this process.
    commits: std::sync::Arc<tokio::sync::watch::Sender<u64>>,
    /// A connection of its own that a wait for events reads `PRAGMA data_version` on, to see
    /// commits of other processes; opened when first asked for. `None` for a database in memory,
    /// which no other connection can write.
    watcher: Option<std::sync::Arc<tokio::sync::Mutex<Watcher>>>,
    /// Seconds this library's clock for removals runs ahead of the wall clock, for tests that
    /// let days pass. Shared by every clone, so the engine, its syncs and its listener agree.
    #[cfg(test)]
    pub(crate) clock_ahead: std::sync::Arc<std::sync::atomic::AtomicI64>,
    imports: std::sync::Arc<imported_highlights::Imports>,
}

impl Storage {
    /// For tests outside the crate; behind `internals` so no frontend can open the database itself.
    #[cfg(any(test, feature = "internals"))]
    #[doc(hidden)]
    pub async fn connect(db_url: &str) -> Result<Storage> {
        Self::open(db_url).await
    }

    pub(crate) async fn open(db_url: &str) -> Result<Storage> {
        Self::open_with_vault(db_url, None).await
    }

    /// [`Storage::open`], checking the notes a sync step brings in at open against `vault`.
    pub(crate) async fn open_with_vault(
        db_url: &str,
        vault: Option<&std::path::Path>,
    ) -> Result<Storage> {
        Self::open_waiting(db_url, vault, BUSY_TIMEOUT).await
    }

    /// [`Storage::open_with_vault`], each statement waiting `busy` for another connection's lock.
    pub(crate) async fn open_waiting(
        db_url: &str,
        vault: Option<&std::path::Path>,
        busy: std::time::Duration,
    ) -> Result<Storage> {
        let opts = SqliteConnectOptions::from_str(db_url)?
            .create_if_missing(true)
            .foreign_keys(true)
            .busy_timeout(busy);
        // In-memory databases are per-connection: a >1 pool would migrate one
        // connection and query a fresh empty one.
        let in_memory = db_url.contains(":memory:");
        let file = (!in_memory).then(|| opts.get_filename().to_path_buf());
        let max = if in_memory { 1 } else { 5 };
        let commits = std::sync::Arc::new(tokio::sync::watch::channel(0u64).0);
        let pool = telling_commits(pool_options(), &commits)
            .max_connections(max)
            .connect_with(opts.clone())
            .await?;
        {
            let mut conn = pool.acquire().await?;
            #[cfg(test)]
            if in_memory {
                migrated::start_from(&mut conn).await?;
            }
            let from = schema_version(&mut conn).await?;
            let synced = crate::sync::installed(&mut conn).await?;
            if synced {
                open_synced(&mut conn, vault).await?;
            } else {
                migrate(&mut conn).await?;
                rehash(&mut conn).await;
            }
            let to = schema_version(&mut conn).await?;
            let upgraded = from.zip(to).filter(|(from, to)| from < to);
            open_events(&mut conn, upgraded).await?;
            // What is left stays queued for the next open; the links carried over serve meanwhile.
            if let Err(error) = note_links::reindex_due(&mut conn).await {
                tracing::warn!(%error, "could not read every note's links again");
            }
            #[cfg(test)]
            if in_memory && !synced {
                migrated::keep(&mut conn).await?;
            }
        }
        tracing::info!(max_connections = max, "storage connected and migrated");
        let watcher = (!in_memory).then(|| {
            std::sync::Arc::new(tokio::sync::Mutex::new(Watcher {
                options: opts,
                conn: None,
            }))
        });
        Ok(Storage {
            pool,
            pinned: false,
            commits,
            watcher,
            #[cfg(test)]
            clock_ahead: std::sync::Arc::default(),
            imports: std::sync::Arc::new(imported_highlights::Imports::beside(file.as_deref())),
        })
    }

    /// Has every idle connection read the schema again, after another dropped tables and
    /// triggers. A connection prepares against the schema it last read and reads it again only
    /// once a statement runs, so a trigger it kept that names a table it already lacks fails the
    /// prepare itself.
    pub(crate) async fn reread_schema(&self) -> Result<()> {
        let mut idle = Vec::new();
        while let Some(conn) = self.pool.try_acquire() {
            idle.push(conn);
        }
        for conn in &mut idle {
            sqlx::query("SELECT count(*) FROM main.sqlite_master")
                .execute(&mut **conn)
                .await?;
        }
        Ok(())
    }

    pub(crate) fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Moves after each commit made through this storage's connections.
    pub(crate) fn commits(&self) -> tokio::sync::watch::Receiver<u64> {
        self.commits.subscribe()
    }

    /// `PRAGMA data_version` on a connection of its own, which moves when any other connection
    /// commits; `None` for a database in memory.
    pub(crate) async fn data_version(&self) -> Result<Option<i64>> {
        let Some(watcher) = &self.watcher else {
            return Ok(None);
        };
        let mut watcher = watcher.lock().await;
        if watcher.conn.is_none() {
            watcher.conn = Some(SqliteConnection::connect_with(&watcher.options).await?);
        }
        let conn = watcher.conn.as_mut().expect("opened above");
        match events::data_version(conn).await {
            Ok(version) => Ok(Some(version)),
            Err(e) => {
                watcher.conn = None;
                Err(e)
            }
        }
    }

    /// Runs one statement with this build's `CHECK` vocabularies set aside, as a newer build's
    /// schema would take it: how a test stands in for a row a newer build wrote. Rows changed.
    #[cfg(any(test, feature = "internals"))]
    #[doc(hidden)]
    pub async fn write_as_newer_build(&self, sql: &str) -> Result<u64> {
        let mut conn = self.pool.acquire().await?;
        sqlx::query("PRAGMA ignore_check_constraints = ON")
            .execute(&mut *conn)
            .await?;
        let done = sqlx::query(sql).execute(&mut *conn).await;
        sqlx::query("PRAGMA ignore_check_constraints = OFF")
            .execute(&mut *conn)
            .await?;
        Ok(done?.rows_affected())
    }
}

#[cfg(test)]
impl Storage {
    /// This database's bytes, for [`Storage::from_image`].
    pub(crate) async fn image(&self) -> Result<Vec<u8>> {
        let mut conn = self.pool.acquire().await?;
        Ok(conn.serialize(None).await?.to_vec())
    }

    /// An in-memory database holding `image` as it is: nothing is migrated, installed or
    /// collected, which an open of a file does.
    pub(crate) async fn from_image(image: &[u8]) -> Result<Storage> {
        let opts = SqliteConnectOptions::from_str("sqlite::memory:")?.foreign_keys(true);
        let pool = pool_options().max_connections(1).connect_with(opts).await?;
        let copy = sqlx::sqlite::SqliteOwnedBuf::try_from(image)?;
        pool.acquire().await?.deserialize(None, copy, false).await?;
        Ok(Storage {
            pool,
            pinned: false,
            commits: std::sync::Arc::new(tokio::sync::watch::channel(0u64).0),
            watcher: None,
            clock_ahead: std::sync::Arc::default(),
            imports: std::sync::Arc::default(),
        })
    }
}

/// `options`, with every commit on a connection of the pool counted in `commits`.
fn telling_commits(
    options: SqlitePoolOptions,
    commits: &std::sync::Arc<tokio::sync::watch::Sender<u64>>,
) -> SqlitePoolOptions {
    let hook = commits.clone();
    options.after_connect(move |conn, _| {
        let hook = hook.clone();
        Box::pin(async move {
            conn.lock_handle().await?.set_commit_hook(move || {
                hook.send_modify(|n| *n = n.wrapping_add(1));
                true
            });
            Ok(())
        })
    })
}

/// The options every pool of the engine's starts from: a connection that comes back to its pool
/// inside a transaction is rolled back before it is handed out again, or closed.
pub(crate) fn pool_options() -> SqlitePoolOptions {
    SqlitePoolOptions::new().after_release(|conn, _| Box::pin(settle_released(conn)))
}

/// Ends a transaction no `Transaction` will end, and says to close the connection where that may
/// have failed. sqlx 0.8 leaves one when a begin is dropped after its `BEGIN` ran and before it
/// returned: the connection then holds the write lock, or a stale snapshot, while it waits in the
/// pool, and every begin on it fails.
async fn settle_released(conn: &mut SqliteConnection) -> std::result::Result<bool, sqlx::Error> {
    use sqlx::TransactionManager;
    use sqlx::sqlite::SqliteTransactionManager;

    // Runs what the connection still has queued, such as the rollback a dropped `Transaction`
    // asked for, so that only a transaction nothing will end is left.
    conn.ping().await?;
    let begun = SqliteTransactionManager::get_transaction_depth(conn) > 0;
    while SqliteTransactionManager::get_transaction_depth(conn) > 0 {
        SqliteTransactionManager::rollback(conn).await?;
    }
    if begun {
        tracing::debug!("a connection came back to its pool inside a begun transaction");
    }
    // sqlx counts only the transactions it began, not one a statement such as a savepoint began.
    match sqlx::query("ROLLBACK").execute(&mut *conn).await {
        Ok(_) => tracing::warn!("a connection came back to its pool inside a transaction"),
        Err(sqlx::Error::Database(e)) if e.message().contains("no transaction is active") => {}
        Err(_) => return Ok(false),
    }
    Ok(true)
}

static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// An in-memory database is empty at every open, and this crate's tests open thousands, a
/// property test one for each case: the first open in a test process keeps the migrated database
/// and later opens start from a copy of it, where [`migrate`] finds every migration applied.
#[cfg(test)]
mod migrated {
    use std::sync::OnceLock;

    use sqlx::sqlite::{SqliteConnection, SqliteOwnedBuf};

    use crate::error::Result;

    static KEPT: OnceLock<Vec<u8>> = OnceLock::new();

    pub(super) async fn start_from(conn: &mut SqliteConnection) -> Result<()> {
        if let Some(kept) = KEPT.get() {
            let copy = SqliteOwnedBuf::try_from(kept.as_slice())?;
            conn.deserialize(None, copy, false).await?;
        }
        Ok(())
    }

    pub(super) async fn keep(conn: &mut SqliteConnection) -> Result<()> {
        if KEPT.get().is_none() {
            let migrated = conn.serialize(None).await?;
            KEPT.get_or_init(|| migrated.to_vec());
        }
        Ok(())
    }
}

/// Applied migrations whose comments were amended: `(version, old SHA-384, current SHA-384)`.
/// The SQL must stay byte-identical; a new row also needs the file exempted from CI's
/// append-only check.
const AMENDED: &[(i64, &str, &str)] = &[
    (
        3,
        "3706bfd669cd67ae081429420a7a9b0f21e4044e576ca2dbf0f6160aaa23e34a79bea1ce2a1e251a163e1585795a1a6e",
        "85ab90eb4f36e1afe0e232ccfb1a5df5948f4fc6fdd2f4be2b590f03280c0fa89b49bd5df4c1b632d9bea562e691e45f",
    ),
    (
        4,
        "f096e0990b7824126befaa136ccc5f4e28d18f79f7aeb930000fc1ea2f092af76875e01a2c2a3c1bb453c0b87483b884",
        "5292c764c816986cd9382410e832ba23a4b343927f7b55d9e73dbc50359f63d14d196018186b15a746266c9209a10069",
    ),
    (
        8,
        "640152fd1170f9a1cdb346baf081542144edde15eac66cf18e4db55d820540b2d2de97af8122c328a3380009043cdec6",
        "a6b7d30eb2193949716606e151408ca01b30272652efaff0d26316d5bdb0b09c01c39a4423b9b0ddaa92149368b101a0",
    ),
    (
        9,
        "65fe27cf83a414c2763ef1e4ec22ca258c5b29f48a2f6e803f38340e7cd483d3327322c0d904c576ab89397554265133",
        "99dcd40b89244fba3a43e67c68e819eac7887d0797349a252bddee320c53b6daf14d4e244de99853aa2ff1557e228e8d",
    ),
    (
        11,
        "9a5f2034302deae7f72fa7f5e7e199b0e6ca97606c4c3e16a4743c26f59cb22cee1163170ac5e89041c3c8405d833d81",
        "1ef77b74096ce8721fc3b4ec43a3e2e2de031038e287aa0508f9c097d7857219a8ccd846b01a6a0fd0f0f12032ce9860",
    ),
    (
        12,
        "f293a1872552c727b9af8e31950dd0483df61974b7f42ec40f03ac58e426d776db2005d349bc38fc59685d0e3dca1d07",
        "897c1d4d36b2489c7be09e0ec3cf481b58d08a11c949f2f24ba3510eba2ec60ca9b557f78233aaad750bdd1ce281cf3a",
    ),
    (
        13,
        "eaf0bfe34cec6163f66372f68bcdfc1c167d8e7715b184e9ed7f1724f4f8e9b5a66157e826f7b7840467cf400c826f29",
        "3a62601de197f0883e7c435809efedb989ebaf2fe1c353484e8bb9d14bf82380d079824560748a5fc4eb1eacd776fd0c",
    ),
    (
        14,
        "c6e45e5e915c7f29c7297909dc0eb1c0f7ef65df3edfe54c3ab7064aa28ff36bb464db1f28122c92eb6afe894e011019",
        "d00e8afbf54ec804982e5cc0ada55b7b76d50729c87c6526a687e6a6655da7a9865bbf8900824b95ffba2d3394e2020d",
    ),
    (
        15,
        "4629afd41954a2b9695d69f2196d204743efb10efafb58a90d01993f3eac0db403ad64d4a307d32707c1dc7c93e8866b",
        "13a1c48973d20cc5eb7dbc6214c130fdbc0b7fc2d565407bb919ac26901e337450383a9f61b2d0e7c0f4a3be819bda6e",
    ),
    (
        16,
        "992d903be27a799fc9c61297704cf137df10c06b0eb401b222d42422971559b7211e8dc4cc80d24620a34b11333eedd0",
        "cb03d275966ee9e9584caf578fc1505b85c953436ed69a386f474424755ea98eae4bec1f58b88c641b8dccad58c0e5e4",
    ),
    (
        16,
        "d184936f1716d761084b21f09815a9212193969dcc2f60626e5a2b68e0476047cffe6956979500be2774239b205a926f",
        "cb03d275966ee9e9584caf578fc1505b85c953436ed69a386f474424755ea98eae4bec1f58b88c641b8dccad58c0e5e4",
    ),
    (
        17,
        "92c5eedff229d0a1c1d15cd561ac95bd41953f581938f83e2cb27769f64db2728f67ccc0dfa2673622d9f768f405275f",
        "1c3dbf229c7ad462f3cbbf07b5ec9284615b1415d1c852767cb275a678e674e0dd4365bcb515ca92e13489ede787314d",
    ),
    (
        18,
        "b6e43f31223fd4c89f60e3cc0f852eed337d41378ae93374d0ed808a3fdef0484485abd3f18be8397c203f34b3ea3441",
        "6c17d952b189c470486a40240de4ced50963782aecf604950a75f55dc4e03665bdd6145404a4057e4f01b56243cf5e09",
    ),
    (
        19,
        "42db9d65a1f6051586bead4d5ddbafde20f6eeec003f874d2e1a5ec5a148697bde33ec6e1f33b5faf80dfd897ee7ace6",
        "5ea5747e9ddf81b073f80117eaa14b27938f80393474e7ca2d47058f896150b3a6887d9a28d2c0af890c83ce2e2adda1",
    ),
    (
        19,
        "047b227bdd24968170bb10edc83e3fc778fd1590eb29c7f7a596adb13faf57b4da54518ffda11588de61a445fd94616c",
        "5ea5747e9ddf81b073f80117eaa14b27938f80393474e7ca2d47058f896150b3a6887d9a28d2c0af890c83ce2e2adda1",
    ),
    (
        20,
        "3648d8bb0e8c9959f25278a873da26d4dc3b7023edd180991c12995c282beeecad31773d5ffa66ef753121266c8a8f7c",
        "4e1a49a74473bd08df6ef54b073e9fbacf813c7a370c2ed8d9376cf14f2f33352c9de55b97743f7be8781aa5a63d0027",
    ),
    (
        21,
        "d8e4a0f3bdaef543b21bda59b53c73f23e8603313a4fb6b181fa679121056e747511ba0f1d8117fdc858ce9411fc6f2b",
        "e68f2ead7b872922dd2e3a0629530a63d77fcd9c4b4b2d9e202a279e96e940af678dee47878321c28803ccccb3676414",
    ),
    (
        22,
        "7343b9d264baddaef3cf15e610e00a55256062dd54bcc3db5854237f3ba085b0f54af28562c257243afa43c2d4b1aad5",
        "850cea6c4a586a0d3b48c0c81df0645c6ccdf1f652f637ae5443df789f70c66c260833c1a985da346f4d19da195d004f",
    ),
    (
        22,
        "35734ca3473d61e7eeee3481666b63de35232d3c2ca268e4fd7b85c7c593919327ec89c7ec14c6a532fd2c236d1d3135",
        "850cea6c4a586a0d3b48c0c81df0645c6ccdf1f652f637ae5443df789f70c66c260833c1a985da346f4d19da195d004f",
    ),
    (
        23,
        "5b279d4765ec390d8eed223cbafd188e1732a654979d0ecb8a5b6846946fb2c92b93cbcdd4bacfa994c2f6a7c8dcde10",
        "07fa6639c4460fd88068c7df8b635b729bd9458eb7cda1078b801611e461e896f666511a8c43a94c4241dcbac935ca3a",
    ),
    (
        24,
        "d5d304f34804bcec3f74abcb208eb1d3e221fcbdc8c9d561ae0782d3b88acd5d6524151982c4fcd1894a0ac13bf7c9c9",
        "f9f57dd108d0f035b276def5e0d7cc105ab2155217717f07b35a4523727e66a4a3df269af5268a8627a8d0ab10b0cdb6",
    ),
    (
        25,
        "680e7c78a2c2a5ecd716d8338a4ee76b59f57d80192443e05358271d803ee3474cbf8bf7518011bb707a4149d03154ee",
        "2b73e0091172461b4d596f339f9e7019f5a0b9182ab6ebc9e0f608a68fa7c5d148b46613fe30d789cb859cfd13ba9491",
    ),
    (
        26,
        "048532ce9d7696eeed52f9bd676fc97b87940d8658d8b3c90e4565ab8280e3b75da21813a0485bf56b198f5beeb6621a",
        "0119e7f111a2c1023f113c110b3704e6a5b71c5310a40e77c7c68ff7c8fce35e1ea320e4dcb5b2132646e1aae83ffa65",
    ),
    (
        26,
        "11fb4ddfac96c4089a720f05a4bf9c189e7bc9108bf6ca8227f43628ff700783c68166f7f72e467e476abd6497e6455a",
        "0119e7f111a2c1023f113c110b3704e6a5b71c5310a40e77c7c68ff7c8fce35e1ea320e4dcb5b2132646e1aae83ffa65",
    ),
    (
        27,
        "0bf72e682b0b4dd0e25617fc49947dccaac9f3f4f9a3a4357017f1ee1ab2cb570d2f7617b88ba46a59c5b7057f0e6e90",
        "0f6ba67be9ad51ed8cec007bd2c30fd8dd524a6e9efbe51a14a77bdabe3199ddd3bd16ab652eec92a8c3aa8e36f0e076",
    ),
    (
        28,
        "bc7afbf31bc0e22a74b6893dc8ffdfee66b15442e59b1d07073cb8879a546f68b93d667f5a9e93e37c4441542c77c29c",
        "ade7cbbb26588e7f9e8c0a88d1988c01ebe2949a8cc13b3fbf063678bf2b839cb170f93522d0e7a66ec099ad0c922084",
    ),
    (
        29,
        "38899bf5a8eb74f4e8f2303050e0608b280db18ed0762ba8fafb0bd0c70890a1a944ae6000097d4497e826ad72a6b031",
        "7895faedd98fdc8a967cb571b39d3b6f3715ef2000f37c3937ad744265d48bceac5dc6bb8e7acb500e2d40f2a13bc635",
    ),
    (
        30,
        "b2c90d3d4679815dfac170071237f394662169116a66eb8c90728da43e4b435cbe3aab2a43537cabc9c400849aa7edcc",
        "2e9a179caca2f83fb022ae13a0676a102473fa1630896485fb2fbb53633125a13466b0553ec468e2de2d80275471c1df",
    ),
    (
        31,
        "888124508c5efcbfb5203c1fb8d1f1509ff5b5f94617f5b89e91c1ec5716fe385e19f82174071d735e56f21c36899e2a",
        "8049fa6ad99a08802412ce3dba52a781e22d721059701031135c53afd227666c804a11b3935c15d72c1b987972db268e",
    ),
    (
        32,
        "452f680ead82dd1ad402fe533d24678f0932d0d5b4c42d5b54d82a526d7169a473abac97410166a4bc277f30a2b124fc",
        "ecff3236527ae424ed61552707fde685f52f40a91578fff25b1aa583ce039d8ea6e46a0f92b94e0a5163599f85343b84",
    ),
    (
        32,
        "fc799a1c0736eb9a762806d714af49d5098ebc734de0bbdf864701a20c097a48b7e670d5a97895a2ed6ef0fb7128d39c",
        "ecff3236527ae424ed61552707fde685f52f40a91578fff25b1aa583ce039d8ea6e46a0f92b94e0a5163599f85343b84",
    ),
    (
        33,
        "1ed250019f48a9dc74a68b93425d011cd97f53bad2257c1a142d9a3ee2c2376baf375781407620bdb7651fc772dbae57",
        "0f6e2548e6a9cfbb182de6edc3d241a1cbc866448d570671a5010114cdc6223f80a336f654f06235ffbb54e6b5330ba1",
    ),
];

/// Never fatal: a library must open even if the rehash cannot finish. Each batch commits alone, and
/// the next open carries on from the rows still left.
async fn rehash(conn: &mut SqliteConnection) {
    match highlights::rehash_old_identities(conn, highlights::REHASH_BATCH).await {
        Ok(0) => {}
        Ok(rehashed) => tracing::info!(
            rehashed,
            "moved highlights to the book-independent identity hash"
        ),
        Err(error) => tracing::warn!(
            %error,
            "could not move every highlight to the book-independent identity hash; \
             the next open tries again"
        ),
    }
}

/// Opens a library that syncs. Every device runs the same migrations, so the rows they rewrite
/// are kept as this device's own rather than sent; for that, what was written before them is
/// collected, then change capture is suspended around them while this connection holds the write
/// lock, so no other process writes uncaptured. Capture an earlier open left suspended, as when
/// it stopped between suspending and resuming, resumes sending differences, since anything may
/// have been written meanwhile. Every open installs the registry, which also brings the kernel's
/// tables to this build's layout. A failure to resume or install is logged, not returned: the
/// library still opens, and the next open or sync tries again. A failure to suspend is
/// returned, and nothing is migrated.
async fn open_synced(conn: &mut SqliteConnection, vault: Option<&std::path::Path>) -> Result<()> {
    if !migrations_pending(conn).await? {
        settle(conn, Resume::Send, vault).await;
        rehash(conn).await;
        return Ok(());
    }
    hold_write_lock(conn).await?;
    let paused = match pause_for_migrations(conn, vault).await {
        Ok(paused) => paused,
        Err(error) => {
            release_write_lock(conn).await?;
            return Err(crate::sync::SyncError::CannotPause(error.to_string()).into());
        }
    };
    let migrated = migrate(conn).await;
    if migrated.is_ok() {
        rehash(conn).await;
    }
    settle(
        conn,
        if paused {
            Resume::Baseline
        } else {
            Resume::Send
        },
        vault,
    )
    .await;
    let released = release_write_lock(conn).await;
    migrated?;
    released
}

/// Collects what was written before the migrations, then suspends capture, and says whether it
/// did: capture an earlier open left suspended stays so, since what was written while it was
/// cannot be told from what the migrations write.
async fn pause_for_migrations(
    conn: &mut SqliteConnection,
    vault: Option<&std::path::Path>,
) -> Result<bool> {
    let replica = crate::sync::replica()?;
    if replica.suspended(conn).await.map_err(crate::sync::kernel)? {
        return Ok(false);
    }
    if let Err(error) = collect_all(conn, &replica, vault).await {
        tracing::warn!(
            %error,
            "could not collect what was written before this library's update; \
             resuming after it sends it instead"
        );
    }
    replica.suspend(conn).await.map_err(crate::sync::kernel)?;
    Ok(true)
}

/// Collects every row written since the last collect, in steps of their own transactions. Fails
/// on a database the kernel has not yet brought to this build's layout, or whose tables do not
/// yet have what the registry names: then the marks are left for the resume.
async fn collect_all(
    conn: &mut SqliteConnection,
    replica: &fongo_sync_sqlite::Replica,
    vault: Option<&std::path::Path>,
) -> Result<()> {
    loop {
        let mut tx = begin::write_on(&mut *conn).await?;
        let (collected, _, _) = crate::sync::step_and_repair(
            &mut tx,
            replica,
            crate::sync::Step::Collect,
            crate::sync::PACE_COLLECT,
            vault,
            now_unix(),
        )
        .await
        .map_err(crate::sync::client_error)?;
        tx.commit().await?;
        if !collected.more {
            return Ok(());
        }
    }
}

/// Rows the install at open collects: it is there to install, and leaves collecting to syncs,
/// which pace their steps.
const OPEN_COLLECT: usize = 1;

/// Never fatal; see [`settle_capture`].
async fn settle(conn: &mut SqliteConnection, how: Resume, vault: Option<&std::path::Path>) {
    if let Err(error) = settle_capture(conn, how, vault).await {
        tracing::warn!(%error, "could not bring sync up to date at open; the next sync tries again");
    }
}

/// Resumes capture as `how` says where it is suspended, and otherwise installs the registry and
/// takes the smallest step of collecting, in one transaction that takes the write lock with its first
/// statement, repairing what this device derives from the rows the kernel wrote. Done only
/// while the kernel's tables are there: another engine on this database may have left sync since
/// this open looked.
pub(crate) async fn settle_capture(
    conn: &mut SqliteConnection,
    how: Resume,
    vault: Option<&std::path::Path>,
) -> Result<()> {
    let replica = crate::sync::replica()?;
    let mut tx = begin::write_on(&mut *conn).await?;
    if !crate::sync::installed(&mut tx).await? {
        return Ok(());
    }
    if replica
        .suspended(&mut tx)
        .await
        .map_err(crate::sync::kernel)?
    {
        synced::watch_covers(&mut tx).await?;
        let resumed = replica
            .resume_reported(&mut tx, how)
            .await
            .map_err(crate::sync::kernel)?;
        synced::repair(&mut tx, &resumed.touched, vault).await?;
        removals::settle_in(&mut tx, now_unix()).await?;
    } else {
        crate::sync::step_and_repair(
            &mut tx,
            &replica,
            crate::sync::Step::Install,
            OPEN_COLLECT,
            vault,
            now_unix(),
        )
        .await
        .map_err(crate::sync::client_error)?;
    }
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
pub(crate) async fn capture_installed(conn: &mut SqliteConnection) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master
                         WHERE type = 'trigger' AND name LIKE 'fongo!_%' ESCAPE '!')",
    )
    .fetch_one(conn)
    .await?)
}

async fn migrations_pending(conn: &mut SqliteConnection) -> Result<bool> {
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success = 1")
            .fetch_all(conn)
            .await?;
    Ok(MIGRATOR.iter().any(|m| !applied.contains(&m.version)))
}

/// Other processes wait on their busy timeout, then fail busy, until [`release_write_lock`].
async fn hold_write_lock(conn: &mut SqliteConnection) -> Result<()> {
    sqlx::raw_sql("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE; COMMIT;")
        .execute(conn)
        .await?;
    Ok(())
}

/// The lock goes at the first read after the mode changes back.
async fn release_write_lock(conn: &mut SqliteConnection) -> Result<()> {
    sqlx::raw_sql("PRAGMA locking_mode = NORMAL; SELECT count(*) FROM sqlite_master;")
        .execute(conn)
        .await?;
    Ok(())
}

/// The connection a wait for events watches other processes' commits on.
#[derive(Debug)]
struct Watcher {
    options: SqliteConnectOptions,
    conn: Option<SqliteConnection>,
}

/// Brings the event log's triggers to this build's tables, tells of the migrations that ran
/// (`upgraded`, from and to), clears a remote mark a crash left, and prunes the log. A library
/// opens without them only while every table it tells of still has triggers (from before a
/// change of columns): one left with a table uncaptured, as after a migration dropped them, is
/// refused rather than changed unseen.
async fn open_events(conn: &mut SqliteConnection, upgraded: Option<(i64, i64)>) -> Result<()> {
    let mut installed = events::install(conn).await;
    if installed.is_err() {
        installed = events::install(conn).await;
    }
    if let Err(error) = installed {
        if !events::covered(conn).await.unwrap_or(false) {
            return Err(crate::error::EngineError::EventLog(error.to_string()));
        }
        tracing::warn!(%error, "could not bring the event log's triggers up to date");
    }
    if let Some((from, to)) = upgraded {
        events::mark_upgraded(conn, from, to)
            .await
            .map_err(|e| crate::error::EngineError::EventLog(e.to_string()))?;
    }
    if let Err(error) = events::mark_remote(conn, false).await {
        tracing::warn!(%error, "could not clear the event log's remote mark");
    }
    if let Err(error) = events::prune(conn, events::now_ms()).await {
        tracing::warn!(%error, "could not prune the event log");
    }
    Ok(())
}

/// Repairs only the exact listed old checksums; any other mismatch is still refused. The event
/// log's triggers are dropped first where a migration is due, since they name columns a
/// migration may change, and so a migration's own rewrites tell nothing.
async fn migrate(conn: &mut SqliteConnection) -> Result<()> {
    repair_amended_checksums(conn).await?;
    if has_migrations_table(conn).await? && migrations_pending(conn).await? {
        events::uninstall(conn).await?;
    }
    MIGRATOR.run(&mut *conn).await?;
    Ok(())
}

/// The newest migration applied, or `None` for a library not yet made.
async fn schema_version(conn: &mut SqliteConnection) -> Result<Option<i64>> {
    if !has_migrations_table(conn).await? {
        return Ok(None);
    }
    Ok(
        sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations WHERE success = 1")
            .fetch_one(conn)
            .await?,
    )
}

async fn has_migrations_table(conn: &mut SqliteConnection) -> Result<bool> {
    let table: Option<(i64,)> = sqlx::query_as(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
    )
    .fetch_optional(&mut *conn)
    .await?;
    Ok(table.is_some())
}

async fn repair_amended_checksums(conn: &mut SqliteConnection) -> Result<()> {
    if !has_migrations_table(conn).await? {
        return Ok(());
    }
    for &(version, old, _) in AMENDED {
        let Some(current) = MIGRATOR.iter().find(|m| m.version == version) else {
            continue;
        };
        let done = sqlx::query(
            "UPDATE _sqlx_migrations SET checksum = ? WHERE version = ? AND checksum = ?",
        )
        .bind(current.checksum.as_ref())
        .bind(version)
        .bind(from_hex(old))
        .execute(&mut *conn)
        .await?;
        if done.rows_affected() > 0 {
            tracing::info!(version, "recorded the amended checksum of a migration");
        }
    }
    Ok(())
}

fn from_hex(hex: &str) -> Vec<u8> {
    hex.as_bytes()
        .chunks(2)
        .map(|pair| {
            let digit = |c: u8| (c as char).to_digit(16).expect("hex digit") as u8;
            digit(pair[0]) << 4 | digit(pair[1])
        })
        .collect()
}

/// Of two rows of a synced table being folded into one, the one that remains and the one that
/// goes: the older by `created_at`, then by the id sync gives the row, which every device holds
/// alike, then by the local id for rows no sync has seen. Every device holding both rows picks
/// the same, so one fold made on two devices removes one row, never both.
pub(crate) async fn survivor(
    conn: &mut SqliteConnection,
    collection: &str,
    a: i64,
    b: i64,
) -> Result<(i64, i64)> {
    Survivors::of(&mut *conn)
        .await?
        .pick(conn, collection, a, b)
        .await
}

/// [`survivor`] for many pairs, the sync registry built once.
pub(crate) struct Survivors {
    replica: Option<fongo_sync_sqlite::Replica>,
}

impl Survivors {
    pub(crate) async fn of(conn: &mut SqliteConnection) -> Result<Survivors> {
        let replica = if crate::sync::installed(conn).await? {
            Some(crate::sync::replica()?)
        } else {
            None
        };
        Ok(Survivors { replica })
    }

    pub(crate) async fn pick(
        &self,
        conn: &mut SqliteConnection,
        collection: &str,
        a: i64,
        b: i64,
    ) -> Result<(i64, i64)> {
        let (ra, rb) = (
            self.rank(conn, collection, a).await?,
            self.rank(conn, collection, b).await?,
        );
        Ok(if ra <= rb { (a, b) } else { (b, a) })
    }

    /// The key a row is ordered by: the lesser remains.
    pub(crate) async fn rank(
        &self,
        conn: &mut SqliteConnection,
        collection: &str,
        id: i64,
    ) -> Result<Rank> {
        let created: i64 =
            sqlx::query_scalar(&format!("SELECT created_at FROM {collection} WHERE id = ?"))
                .bind(id)
                .fetch_one(&mut *conn)
                .await?;
        let gid = match &self.replica {
            Some(replica) => {
                crate::sync::ids::gid_of_with(&mut *conn, replica, collection, id).await?
            }
            None => None,
        };
        Ok((created, gid.is_none(), gid, id))
    }
}

/// `(created_at, no sync id, sync id, local id)`.
pub(crate) type Rank = (i64, bool, Option<fongo_sync_sqlite::core::Gid>, i64);

/// Ends a fold of the row `goes` of `table` into `stays`, once everything that names `goes` has
/// been moved to `stays`, but rows of the tables in `leave`, which sync finds one with their twins
/// under `stays` by an identity. In a library that syncs, the two are declared one record, so every
/// device folds them, what another device adds under `goes` before it hears of this included;
/// the row `goes` is removed here without a delete being sent. Otherwise, wherever the sync
/// kernel refuses (two books with different ISBNs, a row it holds back or does not show), and
/// while change capture is suspended, `goes` is deleted, as a library that does not sync always
/// does. True when declared.
pub(crate) async fn fold_away(
    conn: &mut SqliteConnection,
    table: &str,
    stays: i64,
    goes: i64,
    leave: &[&str],
) -> Result<bool> {
    if crate::sync::installed(&mut *conn).await?
        && declare_same(conn, table, stays, goes, leave).await?
    {
        return Ok(true);
    }
    sqlx::query(&format!("DELETE FROM {table} WHERE id = ?"))
        .bind(goes)
        .execute(&mut *conn)
        .await?;
    Ok(false)
}

/// [`fold_away`] that never deletes a row sync refuses to fold: `Some(true)` where declared,
/// `Some(false)` where `goes` was deleted because the library does not sync, and `None` where
/// sync refused, having changed nothing, so the caller undoes the fold.
pub(crate) async fn fold_away_unless_refused(
    conn: &mut SqliteConnection,
    table: &str,
    stays: i64,
    goes: i64,
    leave: &[&str],
) -> Result<Option<bool>> {
    if crate::sync::installed(&mut *conn).await? {
        return Ok(declare_same(conn, table, stays, goes, leave)
            .await?
            .then_some(true));
    }
    sqlx::query(&format!("DELETE FROM {table} WHERE id = ?"))
        .bind(goes)
        .execute(&mut *conn)
        .await?;
    Ok(Some(false))
}

/// [`fold_away`]'s declaration, inside a savepoint that is rolled back unless it leaves `stays`
/// and only `stays`.
async fn declare_same(
    conn: &mut SqliteConnection,
    table: &str,
    stays: i64,
    goes: i64,
    leave: &[&str],
) -> Result<bool> {
    sqlx::query("SAVEPOINT bookmole_declare")
        .execute(&mut *conn)
        .await?;
    let declared = declare_in(conn, table, stays, goes, leave).await;
    if !matches!(declared, Ok(true)) {
        let rolled_back = sqlx::query("ROLLBACK TO bookmole_declare")
            .execute(&mut *conn)
            .await;
        // A failure of the kernel's can have ended the transaction, and the savepoint with it.
        if let Err(e) = rolled_back {
            declared?;
            return Err(e.into());
        }
    }
    sqlx::query("RELEASE bookmole_declare")
        .execute(&mut *conn)
        .await?;
    declared
}

async fn declare_in(
    conn: &mut SqliteConnection,
    table: &str,
    stays: i64,
    goes: i64,
    leave: &[&str],
) -> Result<bool> {
    // As the delete would, or the kernel moves them to `stays`, where a unique index holds them.
    let children: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT m.name, f.\"from\", f.on_delete
           FROM sqlite_master m, pragma_foreign_key_list(m.name) f
          WHERE m.type = 'table' AND f.\"table\" = ?",
    )
    .bind(table)
    .fetch_all(&mut *conn)
    .await?;
    for (child, column, on_delete) in children {
        if leave.contains(&child.as_str()) {
            continue;
        }
        let sql = match on_delete.as_str() {
            "CASCADE" => format!("DELETE FROM {child} WHERE {column} = ?"),
            "SET NULL" => format!("UPDATE {child} SET {column} = NULL WHERE {column} = ?"),
            _ => continue,
        };
        sqlx::query(&sql).bind(goes).execute(&mut *conn).await?;
    }
    let replica = crate::sync::replica()?;
    let (keep, fold) = (format!("[{stays}]"), format!("[{goes}]"));
    match replica.declare_same(&mut *conn, table, &keep, &fold).await {
        Ok(declared) => books::ids_gone_by_sync(conn, &declared.touched).await?,
        Err(fongo_sync_sqlite::Error::Refused(refusal)) => {
            tracing::debug!(table, %refusal, "not declared one; folding by delete");
            return Ok(false);
        }
        // Capture an open failed to resume: what is written now is sent once it resumes.
        Err(fongo_sync_sqlite::Error::Suspended) => {
            tracing::debug!(table, "capture suspended; folding by delete");
            return Ok(false);
        }
        Err(e) => return Err(crate::sync::kernel(e)),
    }
    let left: Vec<i64> = sqlx::query_scalar(&format!(
        "SELECT id FROM {table} WHERE id IN (?1, ?2) ORDER BY id"
    ))
    .bind(stays)
    .bind(goes)
    .fetch_all(&mut *conn)
    .await?;
    Ok(left == [stays])
}

pub(crate) fn now_unix() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn applied(s: &Storage) -> Vec<(i64, i64)> {
        sqlx::query_as("SELECT version, execution_time FROM _sqlx_migrations ORDER BY version")
            .fetch_all(s.pool())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_later_in_memory_open_starts_from_the_first_ones_migrated_database() {
        let first = Storage::connect("sqlite::memory:").await.unwrap();
        let book = first
            .upsert_book(&crate::Book::default(), None)
            .await
            .unwrap();
        let second = Storage::connect("sqlite::memory:").await.unwrap();
        let third = Storage::connect("sqlite::memory:").await.unwrap();

        let migrations = applied(&second).await;
        assert_eq!(migrations.len(), MIGRATOR.iter().count());
        assert_eq!(
            migrations,
            applied(&third).await,
            "each ran the migrations itself: the times they took differ"
        );
        assert!(first.get_book(book).await.unwrap().is_some());
        for later in [&second, &third] {
            assert!(
                later.get_book(book).await.unwrap().is_none(),
                "a copy holds nothing written after the migrations"
            );
        }
        second
            .upsert_book(&crate::Book::default(), None)
            .await
            .unwrap();
        let books: i64 = sqlx::query_scalar("SELECT count(*) FROM books")
            .fetch_one(third.pool())
            .await
            .unwrap();
        assert_eq!(books, 0, "and each copy is its own database");
    }

    // Doubles as the FTS5-availability canary: a migration creates an fts5 table.
    #[tokio::test]
    async fn migrates_in_memory() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let n: (i64,) = sqlx::query_as("SELECT count(*) FROM books")
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert_eq!(n.0, 0);
    }

    async fn checksum(pool: &SqlitePool, version: i64) -> Vec<u8> {
        sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = ?")
            .bind(version)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn set_checksum(pool: &SqlitePool, version: i64, to: &[u8]) {
        sqlx::query("UPDATE _sqlx_migrations SET checksum = ? WHERE version = ?")
            .bind(to)
            .bind(version)
            .execute(pool)
            .await
            .unwrap();
    }

    fn current(version: i64) -> Vec<u8> {
        MIGRATOR
            .iter()
            .find(|m| m.version == version)
            .unwrap()
            .checksum
            .to_vec()
    }

    /// The final pin is the append-only rule for amended files: a further edit is refused here.
    #[test]
    fn every_amended_entry_names_a_changed_migration() {
        for &(version, old, new) in AMENDED {
            let old = from_hex(old);
            assert_eq!(old.len(), 48, "version {version}: not a SHA-384");
            assert_ne!(old, current(version), "version {version} did not change");
            assert_eq!(
                from_hex(new),
                current(version),
                "migration {version} was edited again after its amendment; \
                 every library that applied it would now refuse to open"
            );
        }
    }

    /// The amended-migrations list must equal this table: a missing entry fails CI, an extra one
    /// lets an unrepaired edit through.
    #[test]
    fn the_amended_list_matches_the_repair_table() {
        let list = include_str!("../../../../.github/amended-migrations.txt");
        let listed: std::collections::BTreeSet<i64> = list
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .map(|l| {
                let name = l.rsplit('/').next().unwrap();
                name.split('_').next().unwrap().parse().unwrap()
            })
            .collect();
        let table: std::collections::BTreeSet<i64> = AMENDED.iter().map(|&(v, _, _)| v).collect();
        assert_eq!(listed, table);
    }

    #[tokio::test]
    async fn a_library_migrated_before_the_amendment_opens() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", dir.path().join("app.db").display());
        let s = Storage::connect(&url).await.unwrap();
        for &(version, old, _) in AMENDED {
            set_checksum(s.pool(), version, &from_hex(old)).await;
        }
        s.pool().close().await;

        let s = Storage::connect(&url).await.unwrap();
        for &(version, _, _) in AMENDED {
            assert_eq!(checksum(s.pool(), version).await, current(version));
        }
    }

    #[tokio::test]
    async fn any_other_checksum_is_still_refused() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        for version in [19, 22, 26, 1] {
            let honest = checksum(s.pool(), version).await;
            set_checksum(s.pool(), version, &[0xab; 48]).await;
            let err = migrate(&mut s.pool().acquire().await.unwrap())
                .await
                .unwrap_err();
            assert!(
                matches!(
                    err,
                    crate::error::EngineError::Migrate(
                        sqlx::migrate::MigrateError::VersionMismatch(v)
                    ) if v == version
                ),
                "version {version}: {err:?}"
            );
            assert_eq!(checksum(s.pool(), version).await, [0xab; 48]);
            set_checksum(s.pool(), version, &honest).await;
        }
        migrate(&mut s.pool().acquire().await.unwrap())
            .await
            .unwrap();
    }

    /// Rows a migration or the open-time rehash rewrites are rewritten alike on every device, so
    /// a synced library sends none of them; a write after the open is still sent.
    #[tokio::test]
    async fn opening_a_synced_library_sends_nothing_a_migration_rewrote() {
        use sqlx::Connection;
        use sqlx::migrate::Migrate;

        const FIRST_LATER: i64 = 35;
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", dir.path().join("app.db").display());
        let opts = SqliteConnectOptions::from_str(&url)
            .unwrap()
            .create_if_missing(true)
            .foreign_keys(true);
        let mut conn = SqliteConnection::connect_with(&opts).await.unwrap();
        conn.ensure_migrations_table().await.unwrap();
        for m in MIGRATOR.iter().filter(|m| m.version < FIRST_LATER) {
            conn.apply(m).await.unwrap();
        }
        let book: i64 = sqlx::query_scalar(
            "INSERT INTO books (title, created_at, last_modified)
             VALUES ('Middlemarch', 0, 0) RETURNING id",
        )
        .fetch_one(&mut conn)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO highlights (book_id, text, source, origin, identity_hash, created_at)
             VALUES (?1, 'Who can quit young lives after being long in company with them?',
                     'koreader', 'koreader', printf('%064x', 1), 0)",
        )
        .bind(book)
        .execute(&mut conn)
        .await
        .unwrap();
        let replica = crate::sync::replica_of_tables(&mut conn).await;
        replica.install(&mut conn).await.unwrap();
        replica.collect(&mut conn).await.unwrap();
        let sent = replica.outbox(&mut conn, 10_000).await.unwrap();
        assert!(!sent.changes.is_empty());
        replica.acknowledge(&mut conn, sent.through).await.unwrap();
        conn.close().await.unwrap();

        let s = Storage::connect(&url).await.unwrap();
        let replica = crate::sync::replica().unwrap();
        let mut conn = s.pool().acquire().await.unwrap();
        let hash: String = sqlx::query_scalar("SELECT identity_hash FROM highlights")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        assert!(hash.starts_with(highlights::IDENTITY_PREFIX), "{hash}");
        assert_eq!(replica.collect(&mut conn).await.unwrap(), 0);
        assert!(
            replica
                .outbox(&mut conn, 10)
                .await
                .unwrap()
                .changes
                .is_empty()
        );

        sqlx::query("UPDATE books SET title = 'Middlemarch: A Study of Provincial Life'")
            .execute(&mut *conn)
            .await
            .unwrap();
        assert_eq!(replica.collect(&mut conn).await.unwrap(), 1);
    }

    /// A synced library's update to open highlight vocabularies keeps every highlight the row it
    /// was to sync and leaves capture running. The kind of mark the migration back-filled is
    /// sent as the oldest write there can be, which fills the field where another device has
    /// not back-filled yet and never replaces what one wrote; the lists' removal sends nothing.
    /// A word the lists did not hold, a page label and a kind of mark written afterwards are
    /// sent as any edit.
    #[tokio::test]
    async fn an_update_opens_highlight_vocabularies_in_a_synced_library() {
        use sqlx::Connection;
        use sqlx::migrate::Migrate;

        const FIRST_LATER: i64 = 50;
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", dir.path().join("app.db").display());
        let opts = SqliteConnectOptions::from_str(&url)
            .unwrap()
            .create_if_missing(true)
            .foreign_keys(true);
        let mut conn = SqliteConnection::connect_with(&opts).await.unwrap();
        conn.ensure_migrations_table().await.unwrap();
        for m in MIGRATOR.iter().filter(|m| m.version < FIRST_LATER) {
            conn.apply(m).await.unwrap();
        }
        let book: i64 = sqlx::query_scalar(
            "INSERT INTO books (title, created_at, last_modified)
             VALUES ('Middlemarch', 0, 0) RETURNING id",
        )
        .fetch_one(&mut conn)
        .await
        .unwrap();
        let highlight: i64 = sqlx::query_scalar(
            "INSERT INTO highlights (book_id, text, source, origin, pos_kind, pos0, page,
                                     identity_hash, created_at)
             VALUES (?1, 'the roar which lies on the other side of silence', 'preview', 'preview',
                     'pdf_rect', 'p194:u:72,700,300,712', 194, 'a place in a file', 0)
             RETURNING id",
        )
        .bind(book)
        .fetch_one(&mut conn)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO flashcards (book_id, highlight_id, word, created_at)
             VALUES (?1, ?2, 'roar', 0)",
        )
        .bind(book)
        .bind(highlight)
        .execute(&mut conn)
        .await
        .unwrap();
        let earlier = crate::sync::registry().unwrap().collections().to_vec();
        let replica = crate::sync::replica_of_columns(&mut conn, earlier).await;
        replica.install(&mut conn).await.unwrap();
        replica.collect(&mut conn).await.unwrap();
        let sent = replica.outbox(&mut conn, 10_000).await.unwrap();
        assert!(!sent.changes.is_empty());
        replica.acknowledge(&mut conn, sent.through).await.unwrap();
        let gid = replica
            .gid_of(&mut conn, "highlights", highlight)
            .await
            .unwrap();
        assert!(gid.is_some());
        conn.close().await.unwrap();

        let s = Storage::connect(&url).await.unwrap();
        let replica = crate::sync::replica().unwrap();
        let mut conn = s.pool().acquire().await.unwrap();
        assert!(capture_installed(&mut conn).await.unwrap());
        let (id, mark, cards): (i64, Option<String>, i64) = sqlx::query_as(
            "SELECT h.id, h.mark, (SELECT count(*) FROM flashcards f WHERE f.highlight_id = h.id)
               FROM highlights h",
        )
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        assert_eq!(
            (id, mark.as_deref(), cards),
            (highlight, Some("underline"), 1)
        );
        assert_eq!(
            replica
                .gid_of(&mut conn, "highlights", highlight)
                .await
                .unwrap(),
            gid
        );
        while replica.install_step(&mut conn, 100).await.unwrap().more {}
        replica.collect(&mut conn).await.unwrap();
        let out = replica.outbox(&mut conn, 10_000).await.unwrap();
        let sent: Vec<(&str, &str, u64)> = out
            .changes
            .iter()
            .map(|c| (c.collection.as_str(), c.field.as_str(), c.clock.wall_ms))
            .collect();
        assert_eq!(sent, [("highlights", "mark", 0)], "{:?}", out.changes);
        replica.acknowledge(&mut conn, out.through).await.unwrap();

        sqlx::query(
            "UPDATE highlights SET origin = 'another_app', pos_kind = 'another_unit',
                                   page_label = 'xiv', mark = 'squiggle'",
        )
        .execute(&mut *conn)
        .await
        .unwrap();
        replica.collect(&mut conn).await.unwrap();
        let out = replica.outbox(&mut conn, 10_000).await.unwrap();
        let mut fields: Vec<&str> = out
            .changes
            .iter()
            .filter(|c| c.collection == "highlights")
            .map(|c| c.field.as_str())
            .collect();
        fields.sort_unstable();
        // `pos_kind` is one of the fields that make a highlight's place, which go together.
        assert_eq!(
            fields,
            [
                "identity_hash",
                "ko_datetime_updated",
                "mark",
                "origin",
                "page_label",
                "pos0",
                "pos1",
                "pos_kind",
                "text"
            ]
        );
    }

    /// A synced library's update to the build that ties parts to wholes sends nothing by
    /// itself, keeps every book the row it was to sync, and from then on sends a tie as any
    /// other write, with both of its books named as the other device knows them.
    #[tokio::test]
    async fn an_update_adds_ties_between_items_to_a_synced_library() {
        use sqlx::Connection;
        use sqlx::migrate::Migrate;

        const FIRST_LATER: i64 = 51;
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", dir.path().join("app.db").display());
        let opts = SqliteConnectOptions::from_str(&url)
            .unwrap()
            .create_if_missing(true)
            .foreign_keys(true);
        let mut conn = SqliteConnection::connect_with(&opts).await.unwrap();
        conn.ensure_migrations_table().await.unwrap();
        for m in MIGRATOR.iter().filter(|m| m.version < FIRST_LATER) {
            conn.apply(m).await.unwrap();
        }
        let mut books = Vec::new();
        for title in [
            "The Cambridge Companion to George Eliot",
            "George Eliot and Science",
        ] {
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO books (title, created_at, last_modified) VALUES (?, 0, 0)
                 RETURNING id",
            )
            .bind(title)
            .fetch_one(&mut conn)
            .await
            .unwrap();
            books.push(id);
        }
        let (volume, chapter) = (books[0], books[1]);
        let replica = crate::sync::replica_of_tables(&mut conn).await;
        replica.install(&mut conn).await.unwrap();
        replica.collect(&mut conn).await.unwrap();
        let sent = replica.outbox(&mut conn, 10_000).await.unwrap();
        assert!(!sent.changes.is_empty());
        replica.acknowledge(&mut conn, sent.through).await.unwrap();
        let mut gids = Vec::new();
        for id in [volume, chapter] {
            gids.push(replica.gid_of(&mut conn, "books", id).await.unwrap());
        }
        assert!(gids.iter().all(Option::is_some));
        conn.close().await.unwrap();

        let s = Storage::connect(&url).await.unwrap();
        let replica = crate::sync::replica().unwrap();
        let mut conn = s.pool().acquire().await.unwrap();
        assert!(capture_installed(&mut conn).await.unwrap());
        while replica.install_step(&mut conn, 100).await.unwrap().more {}
        assert_eq!(replica.collect(&mut conn).await.unwrap(), 0);
        assert!(
            replica
                .outbox(&mut conn, 10)
                .await
                .unwrap()
                .changes
                .is_empty()
        );
        for (id, gid) in [volume, chapter].into_iter().zip(&gids) {
            assert_eq!(&replica.gid_of(&mut conn, "books", id).await.unwrap(), gid);
        }
        drop(conn);

        s.set_part_of(chapter, volume, Some(6), Some("98-118"), Source::User)
            .await
            .unwrap();
        let mut conn = s.pool().acquire().await.unwrap();
        replica.collect(&mut conn).await.unwrap();
        let out = replica.outbox(&mut conn, 10_000).await.unwrap();
        assert!(
            out.changes.iter().all(|c| c.collection == "item_relations"),
            "{:?}",
            out.changes
        );
        let mut fields: Vec<&str> = out.changes.iter().map(|c| c.field.as_str()).collect();
        fields.sort_unstable();
        fields.dedup();
        for field in ["locator", "position", "source"] {
            assert!(fields.contains(&field), "{fields:?}");
        }
    }

    /// A library synced before book files did gets them on its update: each file of a book is
    /// sent once, naming its bytes as the kernel names files, and a file left behind is not.
    #[tokio::test]
    async fn an_update_sends_the_book_files_a_library_held_before_they_synced() {
        use sqlx::Connection;
        use sqlx::migrate::Migrate;

        const FIRST_LATER: i64 = 40;
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", dir.path().join("app.db").display());
        let opts = SqliteConnectOptions::from_str(&url)
            .unwrap()
            .create_if_missing(true)
            .foreign_keys(true);
        let mut conn = SqliteConnection::connect_with(&opts).await.unwrap();
        conn.ensure_migrations_table().await.unwrap();
        for m in MIGRATOR.iter().filter(|m| m.version < FIRST_LATER) {
            conn.apply(m).await.unwrap();
        }
        let book: i64 = sqlx::query_scalar(
            "INSERT INTO books (title, created_at, last_modified)
             VALUES ('Middlemarch', 0, 0) RETURNING id",
        )
        .fetch_one(&mut conn)
        .await
        .unwrap();
        let bytes = b"Middlemarch, a study of provincial life";
        let file = fongo_sync_client::protocol::FileRef::of(bytes);
        let sha = sha256_hex(&file.hash);
        for (book_id, sha) in [(Some(book), sha.as_str()), (None, &"ab".repeat(32))] {
            sqlx::query(
                "INSERT INTO store_files (book_id, format, sha256, size, added_at)
                 VALUES (?, 'epub', ?, ?, 0)",
            )
            .bind(book_id)
            .bind(sha)
            .bind(bytes.len() as i64)
            .execute(&mut conn)
            .await
            .unwrap();
        }
        let earlier = crate::sync::registry()
            .unwrap()
            .collections()
            .iter()
            .filter(|c| !matches!(c.name.as_str(), "store_files" | "device_names"))
            .cloned()
            .collect();
        let replica = crate::sync::replica_of_columns(&mut conn, earlier).await;
        replica.install(&mut conn).await.unwrap();
        replica.collect(&mut conn).await.unwrap();
        let sent = replica.outbox(&mut conn, 10_000).await.unwrap();
        replica.acknowledge(&mut conn, sent.through).await.unwrap();
        conn.close().await.unwrap();

        let s = Storage::connect(&url).await.unwrap();
        let replica = crate::sync::replica().unwrap();
        let mut conn = s.pool().acquire().await.unwrap();
        while replica.install_step(&mut conn, 100).await.unwrap().more {}
        replica.collect(&mut conn).await.unwrap();
        let out = replica.outbox(&mut conn, 10_000).await.unwrap();
        let contents: Vec<&fongo_sync_sqlite::core::Value> = out
            .changes
            .iter()
            .filter(|c| c.collection == "store_files" && c.field == "content")
            .map(|c| &c.value)
            .collect();
        assert_eq!(
            contents,
            [&fongo_sync_sqlite::core::Value::Blob(file.encode())],
            "{:?}",
            out.changes
        );
        assert_eq!(
            replica.refers(&mut conn, &[file.hash]).await.unwrap(),
            [true]
        );
    }

    /// A library held before covers synced gets them on its update, by the origin each cover's
    /// path records, in rows shaped as the first release wrote them: a cover from the book's
    /// file or calibre waits to be named as the file's, one the reader set as the reader's, and
    /// one a provider gave, or with no recorded origin (a download before downloads were named
    /// apart), stays this device's own. A cover named afterwards is sent.
    #[tokio::test]
    async fn an_update_queues_the_covers_a_library_held_by_their_origin() {
        use sqlx::Connection;
        use sqlx::migrate::Migrate;

        let covers = MIGRATOR
            .iter()
            .find(|m| m.sql.contains("CREATE TABLE cover_backfill"))
            .unwrap()
            .version;
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", dir.path().join("app.db").display());
        let opts = SqliteConnectOptions::from_str(&url)
            .unwrap()
            .create_if_missing(true)
            .foreign_keys(true);
        let mut conn = SqliteConnection::connect_with(&opts).await.unwrap();
        conn.ensure_migrations_table().await.unwrap();
        for m in MIGRATOR.iter().filter(|m| m.version < covers) {
            conn.apply(m).await.unwrap();
        }
        let named = |n: u8| format!("/data/images/{}.jpg", format!("{n:02x}").repeat(32));
        let mut ids = Vec::new();
        for (title, path, origin) in [
            ("Middlemarch", Some(named(1)), Some("epub")),
            ("Romola", Some(named(2)), Some("calibre")),
            ("Felix Holt", Some(named(3)), Some("user")),
            ("Adam Bede", Some(named(4)), Some("openlibrary")),
            ("Silas Marner", Some(named(5)), Some("googlebooks")),
            ("Daniel Deronda", Some(named(6)), None),
            ("Scenes of Clerical Life", None, Some("epub")),
        ] {
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO books (title, cover_path, created_at, last_modified)
                 VALUES (?, ?, 0, 0) RETURNING id",
            )
            .bind(title)
            .bind(path)
            .fetch_one(&mut conn)
            .await
            .unwrap();
            if let Some(origin) = origin {
                sqlx::query(
                    "INSERT INTO field_provenance (book_id, field, source, fetched_at)
                     VALUES (?, 'cover_path', ?, 0)",
                )
                .bind(id)
                .bind(origin)
                .execute(&mut conn)
                .await
                .unwrap();
            }
            ids.push(id);
        }
        let earlier = crate::sync::registry().unwrap().collections().to_vec();
        let replica = crate::sync::replica_of_columns(&mut conn, earlier).await;
        replica.install(&mut conn).await.unwrap();
        replica.collect(&mut conn).await.unwrap();
        let sent = replica.outbox(&mut conn, 10_000).await.unwrap();
        replica.acknowledge(&mut conn, sent.through).await.unwrap();
        conn.close().await.unwrap();

        let s = Storage::connect(&url).await.unwrap();
        let queued: Vec<(i64, bool)> = s
            .covers_to_name()
            .await
            .unwrap()
            .into_iter()
            .map(|(id, _, reader)| (id, reader))
            .collect();
        assert_eq!(queued, [(ids[0], false), (ids[1], false), (ids[2], true)]);
        let replica = crate::sync::replica().unwrap();
        let mut conn = s.pool().acquire().await.unwrap();
        while replica.install_step(&mut conn, 100).await.unwrap().more {}
        replica.collect(&mut conn).await.unwrap();
        let out = replica.outbox(&mut conn, 10_000).await.unwrap();
        assert!(out.changes.is_empty(), "{:?}", out.changes);
        drop(conn);

        let file = fongo_sync_client::protocol::FileRef::of(b"a cover");
        s.name_held_cover(ids[0], false, Some((&named(1), None, &file.encode())))
            .await
            .unwrap();
        let reader = fongo_sync_client::protocol::FileRef::of(b"the reader's");
        s.name_held_cover(ids[2], true, Some((&named(3), None, &reader.encode())))
            .await
            .unwrap();
        assert_eq!(s.covers_to_name().await.unwrap().len(), 1);
        let mut conn = s.pool().acquire().await.unwrap();
        replica.collect(&mut conn).await.unwrap();
        let out = replica.outbox(&mut conn, 10_000).await.unwrap();
        let sent: Vec<(&str, &fongo_sync_sqlite::core::Value)> = out
            .changes
            .iter()
            .filter(|c| c.collection == "books" && c.field.ends_with("_cover"))
            .map(|c| (c.field.as_str(), &c.value))
            .collect();
        assert_eq!(
            sent,
            [
                (
                    "file_cover",
                    &fongo_sync_sqlite::core::Value::Blob(file.encode())
                ),
                (
                    "reader_cover",
                    &fongo_sync_sqlite::core::Value::Blob(reader.encode())
                ),
            ],
            "{:?}",
            out.changes
        );
        assert_eq!(
            replica.refers(&mut conn, &[file.hash]).await.unwrap(),
            [true]
        );
    }

    /// The migration's reference is the kernel's, byte for byte, at every length of size.
    #[tokio::test]
    async fn the_migrated_reference_is_the_kernels() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let mut conn = s.pool().acquire().await.unwrap();
        let sql = include_str!("../../migrations/0040_store_file_sync.sql");
        let update =
            &sql[sql.find("UPDATE store_files").unwrap()..sql.find(";\n\n-- A device").unwrap()];
        let book: i64 = sqlx::query_scalar(
            "INSERT INTO books (title, created_at, last_modified) VALUES ('Middlemarch', 0, 0)
             RETURNING id",
        )
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        let sha = "0f".repeat(32);
        for size in [
            0i64,
            1,
            127,
            128,
            300,
            16_383,
            16_384,
            (4 << 20) + 1,
            (1 << 35) - 1,
            1 << 35,
            1 << 49,
            (1 << 56) - 1,
            1 << 56,
            i64::MAX,
        ] {
            sqlx::query("DELETE FROM store_files")
                .execute(&mut *conn)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO store_files (book_id, format, sha256, size, added_at)
                 VALUES (?, 'epub', ?, ?, 0)",
            )
            .bind(book)
            .bind(&sha)
            .bind(size)
            .execute(&mut *conn)
            .await
            .unwrap();
            sqlx::query("UPDATE store_files SET content = NULL")
                .execute(&mut *conn)
                .await
                .unwrap();
            sqlx::query(update).execute(&mut *conn).await.unwrap();
            let content: Vec<u8> = sqlx::query_scalar("SELECT content FROM store_files")
                .fetch_one(&mut *conn)
                .await
                .unwrap();
            let expected = store_files::file_ref(&sha, size).unwrap();
            assert_eq!(content, expected.encode(), "size {size}");
            assert_eq!(
                fongo_sync_client::protocol::FileRef::decode(&content).unwrap(),
                expected
            );
        }
    }

    /// The back-fill names no file where a row cannot honestly supply one: a hash not in the
    /// engine's shape, a negative size, or no book.
    #[tokio::test]
    async fn the_back_fill_leaves_what_it_cannot_name() {
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let mut conn = s.pool().acquire().await.unwrap();
        let sql = include_str!("../../migrations/0040_store_file_sync.sql");
        let update =
            &sql[sql.find("UPDATE store_files").unwrap()..sql.find(";\n\n-- A device").unwrap()];
        let book: i64 = sqlx::query_scalar(
            "INSERT INTO books (title, created_at, last_modified) VALUES ('Middlemarch', 0, 0)
             RETURNING id",
        )
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        let good = "0f".repeat(32);
        let cases: [(Option<i64>, String, i64); 6] = [
            (Some(book), "0F".repeat(32), 10),
            (Some(book), "0f".repeat(31), 10),
            (Some(book), format!("{}g", "0".repeat(63)), 10),
            (Some(book), format!("{good}00"), 10),
            (Some(book), "1f".repeat(32), -1),
            (None, good.clone(), 10),
        ];
        for (book_id, sha, size) in &cases {
            sqlx::query(
                "INSERT INTO store_files (book_id, format, sha256, size, added_at)
                 VALUES (?, 'epub', ?, ?, 0)",
            )
            .bind(book_id)
            .bind(sha)
            .bind(size)
            .execute(&mut *conn)
            .await
            .unwrap();
        }
        sqlx::query(update).execute(&mut *conn).await.unwrap();
        let named: i64 =
            sqlx::query_scalar("SELECT count(*) FROM store_files WHERE content IS NOT NULL")
                .fetch_one(&mut *conn)
                .await
                .unwrap();
        assert_eq!(named, 0);
    }

    /// What was written before an update is collected before capture is paused for its
    /// migrations: the edit is sent once, and what a migration rewrites in the same row stays
    /// this device's own rather than going out with it.
    #[tokio::test]
    async fn an_edit_made_before_an_update_is_sent_without_what_the_update_rewrites() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", dir.path().join("app.db").display());
        let s = Storage::connect(&url).await.unwrap();
        let mut conn = s.pool().acquire().await.unwrap();
        let replica = crate::sync::replica().unwrap();
        replica.install(&mut conn).await.unwrap();
        sqlx::query(
            "INSERT INTO books (title, publisher, created_at, last_modified)
             VALUES ('Middlemarch', 'Blackwood', 0, 0)",
        )
        .execute(&mut *conn)
        .await
        .unwrap();
        replica.collect(&mut conn).await.unwrap();
        let sent = replica.outbox(&mut conn, 10_000).await.unwrap();
        replica.acknowledge(&mut conn, sent.through).await.unwrap();

        sqlx::query("UPDATE books SET title = 'Middlemarch: A Study of Provincial Life'")
            .execute(&mut *conn)
            .await
            .unwrap();
        assert!(pause_for_migrations(&mut conn, None).await.unwrap());
        sqlx::query("UPDATE books SET publisher = 'William Blackwood and Sons'")
            .execute(&mut *conn)
            .await
            .unwrap();
        settle_capture(&mut conn, Resume::Baseline, None)
            .await
            .unwrap();

        let out = replica.outbox(&mut conn, 10_000).await.unwrap();
        let fields: Vec<&str> = out
            .changes
            .iter()
            .filter(|c| c.collection == "books")
            .map(|c| c.field.as_str())
            .collect();
        assert_eq!(fields, ["title"], "{:?}", out.changes);
    }

    /// An open that cannot suspend sync before migrating refuses to open and migrates nothing:
    /// here a first install in steps still waits to adopt rows, and a column it reads is gone.
    /// Once the column is back, the open suspends, migrates and resumes.
    #[tokio::test]
    async fn an_open_that_cannot_suspend_sync_migrates_nothing() {
        use sqlx::Connection;
        use sqlx::migrate::Migrate;

        const FIRST_LATER: i64 = 35;
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", dir.path().join("app.db").display());
        let opts = SqliteConnectOptions::from_str(&url)
            .unwrap()
            .create_if_missing(true)
            .foreign_keys(true);
        let mut conn = SqliteConnection::connect_with(&opts).await.unwrap();
        conn.ensure_migrations_table().await.unwrap();
        for m in MIGRATOR.iter().filter(|m| m.version < FIRST_LATER) {
            conn.apply(m).await.unwrap();
        }
        for title in ["Middlemarch", "Romola", "Adam Bede", "Silas Marner"] {
            sqlx::query(
                "INSERT INTO books (title, publisher, created_at, last_modified)
                 VALUES (?, 'Blackwood', 0, 0)",
            )
            .bind(title)
            .execute(&mut conn)
            .await
            .unwrap();
        }
        let replica = crate::sync::replica_of_tables(&mut conn).await;
        assert!(replica.install_step(&mut conn, 1).await.unwrap().more);
        let rename =
            |from: &str, to: &str| format!("ALTER TABLE books RENAME COLUMN {from} TO {to}");
        sqlx::query(&rename("publisher", "imprint"))
            .execute(&mut conn)
            .await
            .unwrap();
        conn.close().await.unwrap();

        let refused = Storage::connect(&url).await.unwrap_err();
        assert!(
            matches!(
                refused,
                crate::EngineError::Sync(crate::sync::SyncError::CannotPause(_))
            ),
            "{refused}"
        );
        let mut conn = SqliteConnection::connect_with(&opts).await.unwrap();
        let latest: i64 = sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations")
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert!(latest < FIRST_LATER, "{latest}");
        assert!(capture_installed(&mut conn).await.unwrap());
        assert!(replica.uncollected_rows(&mut conn, 10).await.unwrap() > 0);
        sqlx::query(&rename("imprint", "publisher"))
            .execute(&mut conn)
            .await
            .unwrap();
        conn.close().await.unwrap();

        let s = Storage::connect(&url).await.unwrap();
        let mut conn = s.pool().acquire().await.unwrap();
        assert!(!migrations_pending(&mut conn).await.unwrap());
        assert!(capture_installed(&mut conn).await.unwrap());
        let replica = crate::sync::replica().unwrap();
        assert_eq!(replica.uncollected_rows(&mut conn, 10).await.unwrap(), 0);
    }

    /// A library whose capture another open suspended: what was written meanwhile is sent.
    async fn synced_and_suspended(url: &str) -> fongo_sync_sqlite::Replica {
        let s = Storage::connect(url).await.unwrap();
        let replica = crate::sync::replica().unwrap();
        let mut conn = s.pool().acquire().await.unwrap();
        sqlx::query(
            "INSERT INTO books (title, created_at, last_modified) VALUES ('Middlemarch', 0, 0)",
        )
        .execute(&mut *conn)
        .await
        .unwrap();
        replica.install(&mut conn).await.unwrap();
        replica.collect(&mut conn).await.unwrap();
        let sent = replica.outbox(&mut conn, 10_000).await.unwrap();
        replica.acknowledge(&mut conn, sent.through).await.unwrap();
        replica.suspend(&mut conn).await.unwrap();
        sqlx::query("UPDATE books SET title = 'Middlemarch: A Study of Provincial Life'")
            .execute(&mut *conn)
            .await
            .unwrap();
        drop(conn);
        s.pool().close().await;
        replica
    }

    async fn sends_the_new_title(s: &Storage, replica: &fongo_sync_sqlite::Replica) {
        let mut conn = s.pool().acquire().await.unwrap();
        replica.collect(&mut conn).await.unwrap();
        let out = replica.outbox(&mut conn, 10_000).await.unwrap();
        assert!(
            out.changes.iter().any(|c| c.field == "title"
                && c.value
                    == fongo_sync_sqlite::core::Value::Text(
                        "Middlemarch: A Study of Provincial Life".into()
                    )),
            "{:?}",
            out.changes
        );
    }

    #[tokio::test]
    async fn a_write_made_while_capture_was_suspended_is_sent() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", dir.path().join("app.db").display());
        let replica = synced_and_suspended(&url).await;
        let s = Storage::connect(&url).await.unwrap();
        sends_the_new_title(&s, &replica).await;
    }

    /// A schema the registry no longer fits keeps sync off but the library open, and the open
    /// after the schema fits again sends what was written meanwhile.
    #[tokio::test]
    async fn a_sync_failure_at_open_leaves_the_library_usable() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", dir.path().join("app.db").display());
        let replica = synced_and_suspended(&url).await;
        let rename = |from: &str, to: &str| {
            format!("ALTER TABLE dismissed_shelves RENAME COLUMN {from} TO {to}")
        };
        let mut raw = <SqliteConnection as sqlx::Connection>::connect(&url)
            .await
            .unwrap();
        sqlx::query(&rename("dismissed_at", "dismissed_on"))
            .execute(&mut raw)
            .await
            .unwrap();
        sqlx::Connection::close(raw).await.unwrap();

        let s = Storage::connect(&url).await.unwrap();
        let mut conn = s.pool().acquire().await.unwrap();
        assert!(!capture_installed(&mut conn).await.unwrap());
        sqlx::query(&rename("dismissed_on", "dismissed_at"))
            .execute(&mut *conn)
            .await
            .unwrap();
        drop(conn);
        s.pool().close().await;

        let s = Storage::connect(&url).await.unwrap();
        sends_the_new_title(&s, &replica).await;
    }

    #[tokio::test]
    async fn every_connection_of_the_pool_waits_fifteen_seconds_for_the_write_lock() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", dir.path().join("app.db").display());
        let s = Storage::connect(&url).await.unwrap();
        for _ in 0..3 {
            let waits: i64 = sqlx::query_scalar("PRAGMA busy_timeout")
                .fetch_one(s.pool())
                .await
                .unwrap();
            assert_eq!(waits, 15_000);
        }
    }

    #[tokio::test]
    async fn no_other_connection_writes_while_the_lock_is_held() {
        use sqlx::Connection;

        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", dir.path().join("app.db").display());
        let s = Storage::connect(&url).await.unwrap();
        let mut holder = s.pool().acquire().await.unwrap();
        hold_write_lock(&mut holder).await.unwrap();

        let other = SqliteConnectOptions::from_str(&url)
            .unwrap()
            .busy_timeout(std::time::Duration::from_millis(50));
        let mut other = SqliteConnection::connect_with(&other).await.unwrap();
        let write =
            "INSERT INTO books (title, created_at, last_modified) VALUES ('Middlemarch', 0, 0)";
        let refused = sqlx::query(write).execute(&mut other).await.unwrap_err();
        assert!(refused.to_string().contains("locked"), "{refused}");

        release_write_lock(&mut holder).await.unwrap();
        sqlx::query(write).execute(&mut other).await.unwrap();
    }

    /// An open that found sync on resumes only while it still is: another engine on the database
    /// may have left since, and resuming would install change capture again.
    #[tokio::test]
    async fn resuming_after_sync_was_left_installs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", dir.path().join("app.db").display());
        let s = Storage::connect(&url).await.unwrap();
        let mut conn = s.pool().acquire().await.unwrap();
        settle_capture(&mut conn, Resume::Send, None).await.unwrap();
        let kernel: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM sqlite_master WHERE name LIKE 'fongo!_%' ESCAPE '!'",
        )
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        assert_eq!(kernel, 0);
    }
}
