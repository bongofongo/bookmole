//! The event feed on the wire: `EventsAfter`, `EventCursorNow` and `WaitForEvents`. Mirrors
//! `bookmole::events`; `docs/events.md` describes the kinds, the cursor and retention.

use bookmole::{Event, EventChange, EventKind, EventPage};
use serde::{Deserialize, Serialize};

/// What an event tells. `table`, `change` and `fields` say more; `other` is a write no kind
/// names.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKindDto {
    ItemAdded,
    ItemChanged,
    /// Moved to Recently deleted (`change` is `changed`), or deleted outright (`removed`).
    ItemRemoved,
    ItemRestored,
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
    NoteChanged,
    NoteRemoved,
    ListChanged,
    CopyChanged,
    FlashcardChanged,
    IdentifierChanged,
    TagChanged,
    AnnotationAlternativeChanged,
    RefChanged,
    /// A page of changes another device sent was applied: `sync` says which events it wrote.
    SyncApplied,
    /// The library's schema was brought up to date when it opened: `upgrade` says from and to.
    /// What the update rewrote is not told, so read again whatever is kept of the library.
    LibraryUpgraded,
    Other,
    /// A kind a client's build is too old to name.
    #[serde(other)]
    Unknown,
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventChangeDto {
    Added,
    Changed,
    Removed,
    Applied,
    Upgraded,
    #[serde(other)]
    Unknown,
}

/// What a `sync_applied` event carries: the first and last `seq` of the events the page wrote,
/// and the kinds of entity they tell of.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncAppliedDto {
    pub first_seq: i64,
    pub last_seq: i64,
    pub entities: Vec<String>,
    /// The apply's transaction ended part-way: the range may hold this device's own writes too,
    /// and an event in it marked local may be another device's.
    #[serde(default)]
    pub uncertain: bool,
}

/// What a `library_upgraded` event carries: the schema versions the library went from and to.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryUpgradedDto {
    pub from_version: i64,
    pub to_version: i64,
}

/// One event. It carries no value of the row: read the entity by `id` for what it holds now.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventDto {
    /// Its place in the log.
    pub seq: i64,
    /// Unix milliseconds when the write was made.
    pub at_ms: i64,
    pub kind: EventKindDto,
    /// `item`, `reading`, `passage`, `note`, `list`, `copy`, `flashcard`, `rating_scale`,
    /// `not_duplicate`, `stored_file`, `shelf` or `device`; `sync` for `sync_applied`, `library`
    /// for `library_upgraded`; for a table a newer build added, the table.
    pub entity: String,
    /// The entity's local id, where it has one. An id can be given again once its entity is
    /// removed for good.
    pub id: Option<i64>,
    /// For an entity with no id, the key that names it, never text the reader wrote: a `shelf`'s
    /// source and this library's number for it (`goodreads:3`), a `device`'s id.
    #[serde(default)]
    pub key: Option<String>,
    /// The entity's permanent reference: the smallest it had when the write was made, or one it
    /// was given later, as long as it was not removed.
    #[serde(rename = "ref")]
    pub reference: Option<String>,
    /// The table written.
    pub table: String,
    pub change: EventChangeDto,
    /// For `changed`, the columns whose values changed; empty otherwise.
    pub fields: Vec<String>,
    /// Whether the write came from another device by sync.
    pub remote: bool,
    /// For `sync_applied` only.
    pub sync: Option<SyncAppliedDto>,
    /// For `library_upgraded` only.
    #[serde(default)]
    pub upgrade: Option<LibraryUpgradedDto>,
}

/// A page of events, oldest first, and the cursor to ask from next.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventPageDto {
    pub events: Vec<EventDto>,
    /// After the last event, or the cursor asked from when there is none.
    pub next: String,
}

impl From<&EventKind> for EventKindDto {
    fn from(k: &EventKind) -> Self {
        use EventKind as K;
        use EventKindDto as D;
        match k {
            K::ItemAdded => D::ItemAdded,
            K::ItemChanged => D::ItemChanged,
            K::ItemRemoved => D::ItemRemoved,
            K::ItemRestored => D::ItemRestored,
            K::ReadingStarted => D::ReadingStarted,
            K::ReadingPutDown => D::ReadingPutDown,
            K::ReadingPickedUp => D::ReadingPickedUp,
            K::ReadingFinished => D::ReadingFinished,
            K::ReadingChanged => D::ReadingChanged,
            K::ReadingRemoved => D::ReadingRemoved,
            K::PassageAdded => D::PassageAdded,
            K::PassageChanged => D::PassageChanged,
            K::PassageRemoved => D::PassageRemoved,
            K::NoteCreated => D::NoteCreated,
            K::NoteChanged => D::NoteChanged,
            K::NoteRemoved => D::NoteRemoved,
            K::ListChanged => D::ListChanged,
            K::CopyChanged => D::CopyChanged,
            K::FlashcardChanged => D::FlashcardChanged,
            K::IdentifierChanged => D::IdentifierChanged,
            K::TagChanged => D::TagChanged,
            K::AnnotationAlternativeChanged => D::AnnotationAlternativeChanged,
            K::RefChanged => D::RefChanged,
            K::SyncApplied { .. } => D::SyncApplied,
            K::LibraryUpgraded { .. } => D::LibraryUpgraded,
            K::Other => D::Other,
        }
    }
}

impl From<EventChange> for EventChangeDto {
    fn from(c: EventChange) -> Self {
        match c {
            EventChange::Added => EventChangeDto::Added,
            EventChange::Changed => EventChangeDto::Changed,
            EventChange::Removed => EventChangeDto::Removed,
            EventChange::Applied => EventChangeDto::Applied,
            EventChange::Upgraded => EventChangeDto::Upgraded,
            EventChange::Unknown => EventChangeDto::Unknown,
        }
    }
}

impl From<Event> for EventDto {
    fn from(e: Event) -> Self {
        let sync = match &e.kind {
            EventKind::SyncApplied {
                first_seq,
                last_seq,
                entities,
                uncertain,
            } => Some(SyncAppliedDto {
                first_seq: *first_seq,
                last_seq: *last_seq,
                entities: entities.clone(),
                uncertain: *uncertain,
            }),
            _ => None,
        };
        let upgrade = match &e.kind {
            EventKind::LibraryUpgraded {
                from_version,
                to_version,
            } => Some(LibraryUpgradedDto {
                from_version: *from_version,
                to_version: *to_version,
            }),
            _ => None,
        };
        EventDto {
            seq: e.seq,
            at_ms: e.at_ms,
            kind: (&e.kind).into(),
            entity: e.entity,
            id: e.id,
            key: e.key,
            reference: e.reference,
            table: e.table,
            change: e.change.into(),
            fields: e.fields,
            remote: e.remote,
            sync,
            upgrade,
        }
    }
}

impl From<EventPage> for EventPageDto {
    fn from(p: EventPage) -> Self {
        EventPageDto {
            events: p.events.into_iter().map(Into::into).collect(),
            next: p.next,
        }
    }
}
