use std::time::Duration;

use crate::providers::ProviderId;

pub type Result<T> = std::result::Result<T, EngineError>;

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    #[error("migration error: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("url error: {0}")]
    Url(#[from] url::ParseError),
    #[error("timestamp format: {0}")]
    Format(#[from] time::error::Format),
    /// `message` is always scrubbed of API keys; build it via `googlebooks::scrubbed`.
    #[error("{provider} error: {message}")]
    Provider {
        provider: ProviderId,
        message: String,
    },
    #[error("{what} timed out after {}s", .after.as_secs())]
    Timeout { what: String, after: Duration },
    #[error("invalid ISBN: {0:?}")]
    InvalidIsbn(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// A write only a reader who sees the book would make, to a book in Recently deleted.
    /// Restoring the book allows it.
    #[error("book id {book_id} is in Recently deleted; restore it to change it")]
    InRecentlyDeleted { book_id: i64 },
    /// A removal for good of a book in Recently deleted, for a book in the library: never
    /// removed, or brought back before the removal. Nothing was changed.
    #[error("book id {book_id} is in the library, not in Recently deleted; nothing was removed")]
    InLibrary { book_id: i64 },
    /// A file the reader asked to remove was left as it is, for `reason`.
    #[error("{message}")]
    FileKept {
        reason: crate::removal::FileKept,
        message: String,
    },
    #[error("epub error: {0}")]
    Epub(String),
    /// The bytes are not a parseable PDF. A PDF that parses without a length is `PdfInfo { page_count:
    /// None, .. }` instead.
    #[error("pdf error: {0}")]
    Pdf(String),
    #[error("koreader sidecar error: {0}")]
    Sidecar(String),
    /// Calibre is feature-detected, so absence is an ordinary answer callers branch on, not a failure.
    #[error("calibre's `{tool}` is not installed")]
    CalibreMissing { tool: String },
    /// `message` is the tail of calibre's stderr, where the useful part is.
    #[error("calibre's `{tool}` failed: {message}")]
    Calibre { tool: String, message: String },
    #[error("not found: {0}")]
    NotFound(String),
    /// A rated review has no Goodreads mapping; callers must skip and say why, never round.
    #[error(
        "{value} on the '{scale}' scale has no Goodreads mapping (Goodreads takes 0–5 in quarters)"
    )]
    UnmappedRating { value: f64, scale: String },
    /// The platform cannot watch for mounts. Callers degrade; device screens and `ko scan`/`ko sync`
    /// still work.
    #[error("cannot watch for devices: {0}")]
    Watch(String),
    // `transparent`, not `"{0}"`: `#[from]` makes the refusal the source, so the same text would print
    // twice.
    #[error(transparent)]
    PluginRefused(#[from] crate::plugin::PluginRefusal),
    #[error(transparent)]
    WirelessRefused(#[from] crate::wireless::WirelessRefusal),
    #[error(transparent)]
    Sync(#[from] crate::sync::SyncError),
    /// The book store's folder cannot be written now: missing (perhaps a drive not mounted),
    /// read-only, or not a folder. Nothing was written and no file is taken for gone.
    #[error("the book store's folder {} is {state}", .root.display())]
    StoreUnavailable {
        root: std::path::PathBuf,
        state: crate::book_store::StoreState,
    },
    /// The folder can become this library's book store only if the reader says to adopt it.
    /// Nothing was written.
    #[error("{}: {reason}", .root.display())]
    StoreNeedsAdopting {
        root: std::path::PathBuf,
        reason: crate::book_store::AdoptRefusal,
    },
    /// A save from a stated base found the value changed since that base was read, most likely
    /// by a sync. Nothing was written; `now` is what is stored, to show beside what was typed.
    #[error("{what} changed since it was opened, most likely on another device; nothing was saved")]
    ChangedSinceRead {
        what: String,
        now: Box<crate::based::StoredNow>,
    },
    /// A tie the reader asked for would close a ring through a provider's tie that is not shown.
    /// Nothing lists that tie, so a caller says how to take it back.
    #[error("{0}")]
    TiedThroughHidden(crate::storage::HiddenTie),
    /// A note cannot take this kind: it lacks the reading or item the kind needs, or that
    /// reading or item has its one note of the kind already.
    #[error(transparent)]
    NoteKindRefused(#[from] crate::notes::KindRefusal),
    /// A query that cannot be read or run; the kind says why and the span where.
    #[error(transparent)]
    Query(#[from] crate::query::QueryError),
    /// An event cursor whose events are no longer all kept, or that another library gave.
    /// `oldest` is the earliest cursor this library's log reads from.
    #[error(
        "the events after that cursor are no longer kept, or it is another library's; \
         the oldest cursor kept is {oldest}"
    )]
    CursorExpired { oldest: String },
    #[error(
        "the library's log of changes cannot be kept, so it is not opened: {0}; \
         try again, and if it goes on, check that the disk has room"
    )]
    EventLog(String),
    #[error("{0}")]
    Other(String),
}
