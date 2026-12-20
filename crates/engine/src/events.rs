//! The event log: what changed in the library, in order, after it was committed.
//!
//! Every write to a table the log tells of adds an event in the same transaction, so an event
//! is there exactly when its write is, however the write was made. A consumer keeps a cursor
//! and asks for the events after it; the log keeps 30 days, and the newest 1,000 longer.
//! `docs/events.md` describes the kinds, the cursor and what remote means.

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use futures::Stream;
use futures::channel::mpsc;

use crate::error::{EngineError, Result};
use crate::storage::Storage;
use crate::storage::events::{self as log, EventRow};

/// The most events one read returns.
pub const EVENTS_PAGE_MAX: usize = 1_000;

/// What a write did to its row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventChange {
    Added,
    Changed,
    Removed,
    /// The close of a page of changes another device sent: [`EventKind::SyncApplied`].
    Applied,
    /// The library's schema was brought up to date: [`EventKind::LibraryUpgraded`].
    Upgraded,
    /// A word a newer build wrote.
    Unknown,
}

impl EventChange {
    fn parse(text: &str) -> EventChange {
        match text {
            "added" => EventChange::Added,
            "changed" => EventChange::Changed,
            "removed" => EventChange::Removed,
            "applied" => EventChange::Applied,
            "upgraded" => EventChange::Upgraded,
            _ => EventChange::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            EventChange::Added => "added",
            EventChange::Changed => "changed",
            EventChange::Removed => "removed",
            EventChange::Applied => "applied",
            EventChange::Upgraded => "upgraded",
            EventChange::Unknown => "unknown",
        }
    }
}

/// What an event tells, read from the table written and the kind of write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventKind {
    ItemAdded,
    ItemChanged,
    /// Moved to Recently deleted, or deleted outright (`change` says which: `changed` or
    /// `removed`).
    ItemRemoved,
    /// Taken back out of Recently deleted.
    ItemRestored,
    /// A reading begun, or one written already open.
    ReadingStarted,
    ReadingPutDown,
    ReadingPickedUp,
    ReadingFinished,
    ReadingChanged,
    ReadingRemoved,
    PassageAdded,
    PassageChanged,
    PassageRemoved,
    NoteCreated,
    /// The note's row, its body, a citation or its rating changed (`table` says which).
    NoteChanged,
    NoteRemoved,
    /// The list or one of its entries.
    ListChanged,
    CopyChanged,
    FlashcardChanged,
    IdentifierChanged,
    TagChanged,
    AnnotationAlternativeChanged,
    /// A permanent reference to the entity was made or went.
    RefChanged,
    /// A page of changes another device sent was applied; the events from `first_seq` to
    /// `last_seq` are what it wrote, and `entities` the kinds of entity they tell of. When
    /// `uncertain`, the apply's transaction ended part-way: the range may also hold this device's
    /// own writes, and events in it marked local may be another device's.
    SyncApplied {
        first_seq: i64,
        last_seq: i64,
        entities: Vec<String>,
        uncertain: bool,
    },
    /// The library's schema moved from `from_version` to `to_version` when it opened. What the
    /// migrations rewrote is not told: read again whatever is kept of the library.
    LibraryUpgraded {
        from_version: i64,
        to_version: i64,
    },
    /// A write to a table no kind above names: `table`, `id`, `change` and `fields` say what.
    Other,
}

/// One event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// Its place in the log.
    pub seq: i64,
    /// Unix milliseconds when the write was made.
    pub at_ms: i64,
    pub kind: EventKind,
    /// `item`, `reading`, `passage`, `note`, `list`, `copy`, `flashcard`, `rating_scale`,
    /// `not_duplicate`, `stored_file`, `shelf` or `device`; `sync` for
    /// [`EventKind::SyncApplied`], `library` for [`EventKind::LibraryUpgraded`]; for a table this
    /// build does not know, the table.
    pub entity: String,
    /// The entity's local id, where it has one. An id can be given again once its entity is
    /// removed for good.
    pub id: Option<i64>,
    /// For an entity with no id, the key that names it, never text the reader wrote: a dismissed
    /// shelf's source and this library's number for it (`goodreads:3`), a device's id.
    pub key: Option<String>,
    /// The entity's permanent reference: the smallest it had when the write was made, or, where
    /// it had none then, the one it was given later, as long as the entity was not removed.
    pub reference: Option<String>,
    /// The table written.
    pub table: String,
    pub change: EventChange,
    /// The columns a `changed` write changed; empty otherwise.
    pub fields: Vec<String>,
    /// Whether the write came from another device by sync.
    pub remote: bool,
}

/// A page of events and the cursor to ask from next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventPage {
    pub events: Vec<Event>,
    /// After the last event of the page, or the cursor asked from when the page is empty.
    pub next: String,
}

/// The entity an event of `table` tells of, for the tables this build knows.
pub(crate) fn entity_of(table: &str) -> &str {
    match table {
        "books" | "book_tags" | "item_identifiers" | "external_ids" | "item_fields"
        | "reading_events" | "book_files" | "item_refs" | "device_books" | "item_suggestions"
        | "book_removals" | "item_reader_values" | "item_relations" => "item",
        "readings" => "reading",
        "highlights" | "annotation_alternatives" | "passage_refs" => "passage",
        "notes" | "note_bodies" | "citations" | "review_ratings" | "note_refs" => "note",
        "book_lists" | "book_list_entries" | "list_refs" => "list",
        "copies" | "copy_places" => "copy",
        "flashcards" => "flashcard",
        "rating_scales" | "rating_map" => "rating_scale",
        "not_duplicates" => "not_duplicate",
        "store_files" | "store_file_places" => "stored_file",
        "dismissed_shelves" => "shelf",
        "device_names" => "device",
        other => other,
    }
}

/// The table of `entity`'s own rows, where it has permanent references.
fn referenced_table(entity: &str) -> Option<&'static str> {
    Some(match entity {
        "item" => "books",
        "passage" => "highlights",
        "note" => "notes",
        "list" => "book_lists",
        _ => return None,
    })
}

fn facet_text<'a>(facet: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    facet.get(key).and_then(serde_json::Value::as_str)
}

fn facet_flag(facet: &serde_json::Value, key: &str) -> Option<bool> {
    facet.get(key).and_then(|v| match v {
        serde_json::Value::Bool(b) => Some(*b),
        serde_json::Value::Number(n) => n.as_i64().map(|n| n != 0),
        _ => None,
    })
}

fn kind_of(row: &EventRow, change: EventChange, facet: &serde_json::Value) -> EventKind {
    use EventChange::{Added, Applied, Changed, Removed};
    use EventKind as K;
    match (row.entity.as_str(), change) {
        ("sync", Applied) => K::SyncApplied {
            first_seq: facet
                .get("first")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0),
            last_seq: facet
                .get("last")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0),
            entities: {
                let mut entities: Vec<String> = facet
                    .get("tables")
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(serde_json::Value::as_str)
                    .map(|t| entity_of(t).to_owned())
                    .collect();
                entities.sort();
                entities.dedup();
                entities
            },
            uncertain: facet_flag(facet, "uncertain").unwrap_or(false),
        },
        ("library", EventChange::Upgraded) => K::LibraryUpgraded {
            from_version: facet
                .get("from")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0),
            to_version: facet
                .get("to")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0),
        },
        (_, Applied | EventChange::Upgraded | EventChange::Unknown) => K::Other,
        ("books", Added) => K::ItemAdded,
        ("books", Removed) => K::ItemRemoved,
        ("books", Changed) => {
            match (
                facet_flag(facet, "was_removed"),
                facet_flag(facet, "removed"),
            ) {
                (Some(false), Some(true)) => K::ItemRemoved,
                (Some(true), Some(false)) => K::ItemRestored,
                _ => K::ItemChanged,
            }
        }
        (
            "item_fields" | "book_files" | "reading_events" | "device_books" | "item_suggestions"
            | "book_removals" | "item_reader_values" | "item_relations",
            _,
        ) => K::ItemChanged,
        ("item_identifiers" | "external_ids", _) => K::IdentifierChanged,
        ("book_tags", _) => K::TagChanged,
        ("readings", Removed) => K::ReadingRemoved,
        ("readings", Added) => match facet_text(facet, "status") {
            Some("finished") => K::ReadingFinished,
            Some("abandoned") => K::ReadingPutDown,
            _ => K::ReadingStarted,
        },
        ("readings", Changed) => {
            let status = facet_text(facet, "status");
            if status.is_some() && status != facet_text(facet, "was") {
                match status {
                    Some("finished") => K::ReadingFinished,
                    Some("abandoned") => K::ReadingPutDown,
                    Some("reading") => K::ReadingPickedUp,
                    _ => K::ReadingChanged,
                }
            } else {
                K::ReadingChanged
            }
        }
        ("highlights", Added) => K::PassageAdded,
        ("highlights", Changed) => K::PassageChanged,
        ("highlights", Removed) => K::PassageRemoved,
        ("annotation_alternatives", _) => K::AnnotationAlternativeChanged,
        ("notes", Added) => K::NoteCreated,
        ("notes", Changed) => K::NoteChanged,
        ("notes", Removed) => K::NoteRemoved,
        ("note_bodies" | "citations" | "review_ratings", _) => K::NoteChanged,
        ("book_lists" | "book_list_entries", _) => K::ListChanged,
        ("copies" | "copy_places", _) => K::CopyChanged,
        ("flashcards", _) => K::FlashcardChanged,
        ("item_refs" | "passage_refs" | "note_refs" | "list_refs", _) => K::RefChanged,
        _ => K::Other,
    }
}

fn owner_of(row: &EventRow) -> Option<(&'static str, i64)> {
    Some((referenced_table(entity_of(&row.entity))?, row.entity_id?))
}

fn typed(row: EventRow, read: &log::LogRead) -> Event {
    let change = EventChange::parse(&row.change);
    let facet: serde_json::Value = row
        .facet
        .as_deref()
        .and_then(|f| serde_json::from_str(f).ok())
        .unwrap_or(serde_json::Value::Null);
    let kind = kind_of(&row, change, &facet);
    let fields = row
        .fields
        .as_deref()
        .and_then(|f| serde_json::from_str::<Vec<String>>(f).ok())
        .unwrap_or_default();
    let reference = row
        .reference
        .clone()
        .or_else(|| read.references.get(&row.seq).cloned());
    let entity = if matches!(kind, EventKind::SyncApplied { .. }) {
        "sync".to_owned()
    } else {
        entity_of(&row.entity).to_owned()
    };
    Event {
        seq: row.seq,
        at_ms: row.at,
        kind,
        entity,
        id: row.entity_id,
        key: row.key,
        reference,
        table: row.entity,
        change,
        fields,
        remote: row.remote,
    }
}

/// Where a reader stopped: after the event `seq` of the log `epoch`, whose nonce is `check`.
/// No check names no event: the start of what is kept, or of an empty log.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Cursor {
    epoch: String,
    seq: i64,
    check: Option<i64>,
}

/// A cursor read from its text: `<epoch>.<seq>.<check>`, or `<epoch>.<seq>`.
fn parse_cursor(text: &str) -> Result<Cursor> {
    let refuse = || EngineError::InvalidInput(format!("not an event cursor: {text:?}"));
    let mut parts = text.trim().split('.');
    let epoch = parts.next().filter(|e| !e.is_empty()).ok_or_else(refuse)?;
    let seq: i64 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .filter(|s| *s >= 0)
        .ok_or_else(refuse)?;
    let check = match parts.next() {
        Some(c) => Some(c.parse::<i64>().map_err(|_| refuse())?),
        None => None,
    };
    if parts.next().is_some() {
        return Err(refuse());
    }
    Ok(Cursor {
        epoch: epoch.to_owned(),
        seq,
        check,
    })
}

fn cursor(epoch: &str, seq: i64, check: Option<i64>) -> String {
    match check {
        Some(check) => format!("{epoch}.{seq}.{check}"),
        None => format!("{epoch}.{seq}"),
    }
}

/// The cursor before the oldest event kept: where a reader that has seen nothing starts.
fn earliest(read: &log::LogRead) -> String {
    match read.oldest {
        Some(oldest) => cursor(&read.epoch, oldest - 1, None),
        None => cursor(&read.epoch, read.newest.0, read.newest.1),
    }
}

pub(crate) async fn cursor_now(storage: &Storage) -> Result<String> {
    let mut conn = storage.pool().acquire().await?;
    let read = log::read(&mut conn, None, 0, |_| None).await?;
    Ok(cursor(&read.epoch, read.newest.0, read.newest.1))
}

/// Whether `wanted` names a place in this log: the event it names is kept and is the one it
/// names, or it names no event and is where the log starts.
fn names_a_place(wanted: &Cursor, read: &log::LogRead) -> bool {
    if wanted.epoch != read.epoch {
        return false;
    }
    match wanted.check {
        Some(check) => read.after_nonce == Some(check),
        None => match read.oldest {
            Some(oldest) => wanted.seq == oldest - 1,
            None => wanted.seq == read.newest.0,
        },
    }
}

pub(crate) async fn after(
    storage: &Storage,
    after: Option<&str>,
    limit: usize,
) -> Result<EventPage> {
    if limit == 0 || limit > EVENTS_PAGE_MAX {
        return Err(EngineError::InvalidInput(format!(
            "an event page holds 1 to {EVENTS_PAGE_MAX} events, not {limit}"
        )));
    }
    let wanted = after.map(parse_cursor).transpose()?;
    let mut conn = storage.pool().acquire().await?;
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let from = wanted.as_ref().map(|w| w.seq);
    let mut read = log::read(&mut conn, from, limit, owner_of).await?;
    let start = match &wanted {
        Some(w) => {
            if !names_a_place(w, &read) {
                return Err(EngineError::CursorExpired {
                    oldest: earliest(&read),
                });
            }
            cursor(&w.epoch, w.seq, w.check)
        }
        None => {
            // From the start: read again from just before the oldest, which may have moved.
            if let Some(oldest) = read.oldest
                && read.rows.first().is_none_or(|r| r.seq != oldest)
            {
                read = log::read(&mut conn, Some(oldest - 1), limit, owner_of).await?;
            }
            earliest(&read)
        }
    };
    let next = read
        .rows
        .last()
        .map_or(start, |r| cursor(&read.epoch, r.seq, Some(r.nonce)));
    let events = read
        .rows
        .iter()
        .cloned()
        .map(|row| typed(row, &read))
        .collect();
    Ok(EventPage { events, next })
}

/// How long a wait sleeps between two looks at `PRAGMA data_version` for another process's
/// writes; a write of this process wakes it at once.
const POLL: Duration = Duration::from_millis(200);

pub(crate) async fn wait(
    storage: &Storage,
    from: Option<&str>,
    limit: usize,
    timeout: Duration,
) -> Result<EventPage> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut commits = storage.commits();
    let mut version = storage.data_version().await?;
    let mut page = after(storage, from, limit).await?;
    loop {
        if !page.events.is_empty() {
            return Ok(page);
        }
        let mut own = false;
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Ok(page);
            }
            let until = match version {
                Some(_) => deadline.min(now + POLL),
                None => deadline,
            };
            match tokio::time::timeout_at(until, commits.changed()).await {
                Ok(Ok(())) => {
                    own = true;
                    break;
                }
                Ok(Err(_)) => tokio::time::sleep_until(until).await,
                Err(_) => {}
            }
            if version.is_some() {
                let seen = storage.data_version().await?;
                if seen != version {
                    version = seen;
                    break;
                }
            }
        }
        page = after(storage, Some(&page.next), limit).await?;
        // The commit hook fires before the commit is visible to other connections.
        if own && page.events.is_empty() {
            tokio::time::sleep(Duration::from_millis(2)).await;
            page = after(storage, Some(&page.next), limit).await?;
        }
    }
}

/// Events as they are written, from a cursor on, for a host that runs for long. Ends after an
/// error, such as [`EngineError::CursorExpired`] when the host fell so far behind that what it
/// had not seen was pruned. Dropping it stops the task that reads the log.
pub struct EventStream {
    events: mpsc::Receiver<Result<Event>>,
    task: tokio::task::JoinHandle<()>,
}

impl EventStream {
    pub(crate) fn start(storage: Storage, from: String) -> EventStream {
        let (mut tx, rx) = mpsc::channel(EVENTS_PAGE_MAX);
        let task = tokio::spawn(async move {
            use futures::SinkExt;

            let mut from = from;
            loop {
                match wait(
                    &storage,
                    Some(&from),
                    EVENTS_PAGE_MAX,
                    Duration::from_secs(60),
                )
                .await
                {
                    Ok(page) => {
                        from = page.next;
                        for event in page.events {
                            if tx.send(Ok(event)).await.is_err() {
                                return;
                            }
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e)).await;
                        return;
                    }
                }
            }
        });
        EventStream { events: rx, task }
    }
}

impl Stream for EventStream {
    type Item = Result<Event>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.events).poll_next(cx)
    }
}

impl Drop for EventStream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl crate::Engine {
    /// The cursor after the newest event, to follow only what is written from now on.
    pub async fn event_cursor_now(&self) -> Result<String> {
        cursor_now(&self.storage).await
    }

    /// Up to `limit` (1 to [`EVENTS_PAGE_MAX`]) events after `cursor`, oldest first, or from
    /// the oldest kept when `cursor` is `None`. A cursor whose events are no longer all kept,
    /// or that is another library's, is [`EngineError::CursorExpired`], which names the
    /// earliest cursor that would be read.
    pub async fn events_after(&self, cursor: Option<&str>, limit: usize) -> Result<EventPage> {
        after(&self.storage, cursor, limit).await
    }

    /// [`Engine::events_after`], waiting up to `timeout` for the first event when none is there
    /// yet. An empty page means none came.
    pub async fn wait_for_events(
        &self,
        cursor: Option<&str>,
        limit: usize,
        timeout: Duration,
    ) -> Result<EventPage> {
        wait(&self.storage, cursor, limit, timeout).await
    }

    /// Every event after `cursor` (from now when `None`), as it is written. The cursor is
    /// checked here, so an expired one fails at once.
    pub async fn events(&self, cursor: Option<&str>) -> Result<EventStream> {
        let from = match cursor {
            Some(c) => after(&self.storage, Some(c), 1)
                .await
                .map(|_| c.to_owned())?,
            None => cursor_now(&self.storage).await?,
        };
        Ok(EventStream::start(self.storage.clone(), from))
    }
}

#[cfg(test)]
#[path = "events_tests.rs"]
mod tests;
