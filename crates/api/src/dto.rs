//! Wire types: serializable mirrors of the domain types; the domain types stay free of `serde`.
//! Paths cross as lossy UTF-8 strings, so a non-UTF-8 path does not round-trip.
//! Nullable or repeated fields take `#[serde(default)]` and never `skip_serializing_if`.
//! A conversion from a domain type destructures it without `..`, binding a field it leaves off
//! the wire as `field: _`, so a new domain field does not compile until it is placed or refused.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::ApiError;

use bookmole::FoundIdentifier;
use bookmole::koreader::UnmatchedSidecar;
use bookmole::providers::ProviderId;
use bookmole::{
    ActivitySummary, AnkiExport, AnnotationAlternative, Book, BookFile, BookFilter,
    BookImportStats, BookQuery, BookSort, BookSummary, BookTag, CalibreBook, CalibreBookReport,
    CalibreMatch, CalibreReport, CloudFolder, CloudService, Confidence, CreatedNote, DayActivity,
    DayRange, DeviceBook, DeviceScan, DeviceState, Diagnostic, DiagnosticKind, EditionShape,
    EnrichCandidate, EnrichMatch, EnrichOutcome, EnrichReport, ErrorClass, ExpandedPaths,
    FieldChange, FieldClaim, FieldSource, FileIdentity, FileImportReport, FileMatch, FileOutcome,
    FillStats, FlashcardRow, FractionSource, GoodreadsBookReport, GoodreadsReport, HeldField,
    Highlight, ImportReport, InstallReport, KoStatus, LibraryLocation, LinkContext, LinkDirection,
    ListenerMode, ListenerStatus, MatchCandidate, MatchMethod, MergeReport, Moment, MomentKind,
    MonthActivity, MountSync, NewNoteInput, NoteCitations, NoteKind, NoteRecord, OutgoingLink,
    PairedDevice, Pairing, PdfUnread, PluginCondition, PluginStatus, Progress, PullReport,
    RankedResult, Rating, RatingScale, Reading, ReadingEvent, ReadingFilter, ReadingQuery,
    ReadingRow, ReadingSort, ReadingState, ReadingYears, RefillReport, SavedAnkiExport, SearchHit,
    SearchOutcome, SearchRequest, SearchSource, Severity, ShapeSource, SkippedEntries, Source,
    StatsImportReport, StatusFilter, TableOfContents, TextOutcome, TocEntry, UninstallReport,
    UnmatchedRow,
};
use bookmole::{
    BookDuplicates, BooksAlike, CopyDuplicates, DeviceProof, DuplicateKind, EngineError,
    GoodreadsMatch, PossibleDuplicates, ReadingDuplicates, ReadingsAlike, RecoveryCode,
    SyncBackoff, SyncConflict, SyncDevice, SyncDevices, SyncDue, SyncIfDue, SyncLibraryStatus,
    SyncOutcome, SyncRemoval, SyncRow, SyncRowTooLarge, SyncSchedule, SyncStanding, SyncState,
    SyncStatus, SyncTitled,
};
use bookmole::{CopyForm, HighlightOrigin, PosKind, Tenure};

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn opt_path(p: &Option<PathBuf>) -> Option<String> {
    p.as_deref().map(path_str)
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BookDto {
    #[serde(default)]
    pub id: Option<i64>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub sort_title: Option<String>,
    #[serde(default)]
    pub authors: Vec<String>,
    #[serde(default)]
    pub translators: Vec<String>,
    #[serde(default)]
    pub publisher: Option<String>,
    #[serde(default)]
    pub publish_year: Option<i64>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub isbn_10: Option<String>,
    #[serde(default)]
    pub isbn_13: Option<String>,
    #[serde(default)]
    pub openlibrary_key: Option<String>,
    #[serde(default)]
    pub googlebooks_id: Option<String>,
    #[serde(default)]
    pub cover_url: Option<String>,
    #[serde(default)]
    pub cover_path: Option<String>,
    #[serde(default)]
    pub page_count: Option<i64>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub first_sentence: Option<String>,
    /// Provider subjects, merged as a set; `[]` means "not stated", never "no subjects".
    #[serde(default)]
    pub subjects: Vec<String>,
    /// Series name; `series_index` is meaningful only beside it.
    #[serde(default)]
    pub series: Option<String>,
    #[serde(default)]
    pub series_index: Option<f64>,
    /// What the item is (`book`, `paper`, `chapter`, ...), lowercase; `null` when not known. A
    /// kind a client has no name for is still a valid one, shown as a generic item.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub kind: Option<String>,
    /// Cover a grid should load: the thumbnail if one exists, else the original, else absent.
    /// Read-only.
    #[serde(default)]
    pub cover_shelf_path: Option<String>,
    /// Cover width over height; `None` means not yet measured, not that there is no cover. Read-only.
    #[serde(default)]
    pub cover_aspect: Option<f64>,
    /// The cover's border colour as channels. Unclamped. Read-only.
    #[serde(default)]
    pub cover_accent: Option<AccentDto>,
    /// Read-only projections of the current reading; ignored by `save_book`.
    #[serde(default)]
    pub current_page: Option<i64>,
    #[serde(default)]
    pub finished: bool,
    /// The current reading's state; absent when the book has no reading. Read-only.
    #[serde(default)]
    pub reading_state: Option<ReadingStateDto>,
    #[serde(default)]
    pub date_started: Option<i64>,
    #[serde(default)]
    pub date_finished: Option<i64>,
    /// Progress through the current reading. Read-only and ignored on the way in.
    #[serde(default)]
    pub progress: ProgressDto,
    /// The series and index as a person writes it (`Dune #2`, never `Dune #2.0`). Read-only.
    #[serde(default)]
    pub series_label: Option<String>,
    /// Authors as a person says them (`Jorge Luis Borges`). Read-only.
    #[serde(default)]
    pub authors_display: Vec<String>,
    /// Surname the book files under, as the origin cased it; absent for authorless books. Read-only.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub sort_author: Option<String>,
    /// Edition shape in multiples of its own height. Read-only.
    #[serde(default)]
    pub shape: EditionShapeDto,
    /// Unix seconds: when the book was added. Send it back unchanged with the `id` to `SaveBook`,
    /// which tells by it a book from a later one that took the same id; the save never writes
    /// it, and a new book gets its own.
    #[serde(default)]
    pub created_at: Option<i64>,
    #[serde(default)]
    pub last_modified: Option<i64>,
    /// `GetBook` only: the book's place in Recently deleted, `null` when it is in the library.
    /// Every other answer, and older builds, leave it `null`. Read-only.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub recently_deleted: Option<RecentlyDeletedDto>,
    /// `SaveSearchResult` and `ImportEpub` only: whether saving brought the book back from
    /// Recently deleted. Every other answer, and older builds, leave it `null`. Read-only.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub restored_from_recently_deleted: Option<bool>,
}

/// Where a book stands in Recently deleted, as `RemovedBooks` lists it.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentlyDeletedDto {
    /// When it was removed, unix seconds, by the clock of the device that removed it.
    pub removed_at: i64,
    /// When this device removes it for good, unix seconds by its own clock; see
    /// `RemovedBookDto::goes_after`.
    pub goes_after: i64,
    /// Work on the book arrived after it was removed.
    pub newer_work: bool,
}

impl From<Book> for BookDto {
    fn from(b: Book) -> Self {
        let reading_state = b.reading_state().map(ReadingStateDto::from);
        let progress = ProgressDto::from(Progress::of_book(&b));
        let series_label = b.series_label();
        let authors_display = b.authors_in_display_order();
        let sort_author = b
            .authors
            .iter()
            .find(|a| !a.trim().is_empty())
            .map(|a| bookmole::names::last_name(a))
            .filter(|s| !s.is_empty());
        let cover_shelf_path = b.shelf_cover_path().map(str::to_string);
        let cover_aspect = b.cover_aspect();
        let cover_accent = b.cover_accent_rgb().map(AccentDto::from);
        let kind = b.shown_kind().map(str::to_string);
        let shape =
            EditionShapeDto::from(EditionShape::of_book(&b, cover_aspect.map(|a| a as f32)));
        let Book {
            id,
            title,
            sort_title,
            authors,
            translators,
            publisher,
            publish_year,
            first_published: _,
            language,
            isbn_10,
            isbn_13,
            openlibrary_key,
            googlebooks_id,
            cover_url,
            cover_path,
            page_count,
            description,
            first_sentence,
            subjects,
            series,
            series_index,
            kind: _,
            reader_kind: _,
            cover_width: _,
            cover_height: _,
            cover_accent: _,
            cover_thumb_path: _,
            current_page,
            finished,
            reading_status: _,
            ko_percent: _,
            date_started,
            date_finished,
            created_at,
            last_modified,
        } = b;
        BookDto {
            id,
            title,
            sort_title,
            authors,
            translators,
            publisher,
            publish_year,
            language,
            isbn_10,
            isbn_13,
            openlibrary_key,
            googlebooks_id,
            cover_url,
            cover_path,
            page_count,
            description,
            first_sentence,
            subjects,
            series,
            series_index,
            kind,
            cover_shelf_path,
            cover_aspect,
            cover_accent,
            current_page,
            finished,
            reading_state,
            date_started,
            date_finished,
            progress,
            series_label,
            authors_display,
            sort_author,
            shape,
            created_at: created_at.map(|t| t.unix_timestamp()),
            last_modified: last_modified.map(|t| t.unix_timestamp()),
            recently_deleted: None,
            restored_from_recently_deleted: None,
        }
    }
}

impl From<BookDto> for Book {
    /// `last_modified` is dropped: storage stamps it. `created_at` is kept only so that a save
    /// by id can tell the book it names from a later one given the same id; storage stamps a new
    /// book's own. Derived fields are ignored.
    fn from(d: BookDto) -> Self {
        let mut book = Book {
            id: d.id,
            title: d.title,
            sort_title: d.sort_title,
            authors: d.authors,
            translators: d.translators,
            publisher: d.publisher,
            publish_year: d.publish_year,
            first_published: None,
            language: d.language,
            isbn_10: d.isbn_10,
            isbn_13: d.isbn_13,
            openlibrary_key: d.openlibrary_key,
            googlebooks_id: d.googlebooks_id,
            cover_url: d.cover_url,
            cover_path: d.cover_path,
            page_count: d.page_count,
            description: d.description,
            first_sentence: d.first_sentence,
            current_page: d.current_page,
            finished: d.finished,
            reading_status: d.reading_state.map(|s| ReadingState::from(s).to_string()),
            ko_percent: None,
            date_started: d.date_started,
            date_finished: d.date_finished,
            subjects: d.subjects,
            series: d.series,
            series_index: d.series_index,
            kind: d.kind,
            reader_kind: None,
            // Cover dimensions are not on the wire: `Storage::set_cover` writes them with the file or not
            // at all.
            cover_width: None,
            cover_height: None,
            cover_accent: None,
            cover_thumb_path: None,
            created_at: None,
            last_modified: None,
        };
        book.set_created_at_unix(d.created_at);
        book
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccentDto {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl From<[u8; 3]> for AccentDto {
    fn from([r, g, b]: [u8; 3]) -> Self {
        AccentDto { r, g, b }
    }
}

/// A reading's state; `Other` carries a word this build does not know.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ReadingStateDto {
    Reading,
    Finished,
    Abandoned,
    Other { raw: String },
}

impl From<ReadingState> for ReadingStateDto {
    fn from(s: ReadingState) -> Self {
        match s {
            ReadingState::Reading => ReadingStateDto::Reading,
            ReadingState::Finished => ReadingStateDto::Finished,
            ReadingState::Abandoned => ReadingStateDto::Abandoned,
            ReadingState::Other(raw) => ReadingStateDto::Other { raw },
        }
    }
}

impl From<ReadingStateDto> for ReadingState {
    fn from(s: ReadingStateDto) -> Self {
        match s {
            ReadingStateDto::Reading => ReadingState::Reading,
            ReadingStateDto::Finished => ReadingState::Finished,
            ReadingStateDto::Abandoned => ReadingState::Abandoned,
            ReadingStateDto::Other { raw } => ReadingState::Other(raw),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FractionSourceDto {
    Pages,
    Device,
}

impl From<FractionSource> for FractionSourceDto {
    fn from(s: FractionSource) -> Self {
        match s {
            FractionSource::Pages => FractionSourceDto::Pages,
            FractionSource::Device => FractionSourceDto::Device,
        }
    }
}

/// How far into a book a reading is. `percent` is carried because integer division and float
/// flooring differ.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "progress", rename_all = "snake_case")]
pub enum ProgressDto {
    /// Nothing recorded; not zero and not unread.
    #[default]
    Untouched,
    Started {
        #[serde(default)]
        page: Option<i64>,
        /// The length; never `Some(0)`.
        #[serde(default)]
        of: Option<i64>,
        /// `0.0..=1.0`, or absent when the length is unknown.
        #[serde(default)]
        fraction: Option<f64>,
        #[serde(default)]
        percent: Option<i64>,
        #[serde(default)]
        source: Option<FractionSourceDto>,
    },
    Finished,
}

impl From<Progress> for ProgressDto {
    fn from(p: Progress) -> Self {
        match p {
            Progress::Untouched => ProgressDto::Untouched,
            Progress::Finished => ProgressDto::Finished,
            Progress::Started { page, of, fraction } => {
                let (fraction, source) = match fraction {
                    Some(bookmole::Fraction { value, source }) => {
                        (Some(value), Some(source.into()))
                    }
                    None => (None, None),
                };
                ProgressDto::Started {
                    page,
                    of,
                    fraction,
                    percent: p.percent(),
                    source,
                }
            }
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BookSortDto {
    #[default]
    LastModified,
    Title,
    Progress,
    /// Alphabetically by first author's surname, authorless books last.
    Author,
    Year,
}

impl From<BookSortDto> for BookSort {
    fn from(s: BookSortDto) -> Self {
        match s {
            BookSortDto::LastModified => BookSort::LastModified,
            BookSortDto::Title => BookSort::Title,
            BookSortDto::Progress => BookSort::Progress,
            BookSortDto::Author => BookSort::Author,
            BookSortDto::Year => BookSort::Year,
        }
    }
}

/// Which books a list is about. Every field absent means every book.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookFilterDto {
    #[serde(default)]
    pub status: Option<StatusFilterDto>,
    /// Case-insensitive title substring; not the full-text index.
    #[serde(default)]
    pub title: Option<String>,
    /// Case-insensitive substring of the stored author list.
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub year: Option<i64>,
    #[serde(default)]
    pub language: Option<String>,
    /// A minted shelf name from `book_tags`, not `subjects`.
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub has_cover: Option<bool>,
}

impl From<BookFilterDto> for BookFilter {
    fn from(f: BookFilterDto) -> Self {
        BookFilter {
            status: f.status.map(Into::into),
            title: f.title,
            author: f.author,
            year: f.year,
            language: f.language,
            tag: f.tag,
            // Only the library listing converts this DTO; a book known only from a search is not in the
            // library.
            library: bookmole::LibraryScope::InLibrary,
            has_cover: f.has_cover,
            kind: None,
        }
    }
}

/// Required state of the current reading. Absence is `NoReading`, not a state.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "match", rename_all = "snake_case")]
pub enum StatusFilterDto {
    State { is: ReadingStateDto },
    NoReading,
}

impl From<StatusFilterDto> for StatusFilter {
    fn from(s: StatusFilterDto) -> Self {
        match s {
            StatusFilterDto::State { is } => StatusFilter::Is(is.into()),
            StatusFilterDto::NoReading => StatusFilter::NoReading,
        }
    }
}

/// One page of the library: filter, order and slice. `Request::ListBooks` carries these flat.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookQueryDto {
    #[serde(default)]
    pub sort: BookSortDto,
    #[serde(default)]
    pub filter: Option<BookFilterDto>,
    /// Negative means no limit.
    pub limit: i64,
    /// Rows to skip; offset paging, since two sorts have no cursor key.
    #[serde(default)]
    pub offset: i64,
}

impl From<BookQueryDto> for BookQuery {
    fn from(q: BookQueryDto) -> Self {
        BookQuery {
            sort: q.sort.into(),
            filter: q.filter.unwrap_or_default().into(),
            limit: q.limit,
            offset: q.offset,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookSummaryDto {
    pub book_id: i64,
    pub highlights: i64,
    pub notes: i64,
    pub files: i64,
}

impl From<BookSummary> for BookSummaryDto {
    fn from(s: BookSummary) -> Self {
        let BookSummary {
            book_id,
            highlights,
            notes,
            files,
        } = s;
        BookSummaryDto {
            book_id,
            highlights,
            notes,
            files,
        }
    }
}

/// Edition shape in multiples of its own height (height is 1.0).
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EditionShapeDto {
    pub width_over_height: f32,
    pub width_source: ShapeSourceDto,
    pub thickness_over_height: f32,
    pub thickness_source: ShapeSourceDto,
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShapeSourceDto {
    Recorded,
    Assumed,
}

impl From<ShapeSource> for ShapeSourceDto {
    fn from(s: ShapeSource) -> Self {
        match s {
            ShapeSource::Recorded => ShapeSourceDto::Recorded,
            ShapeSource::Assumed => ShapeSourceDto::Assumed,
        }
    }
}

impl Default for EditionShapeDto {
    // Goes through the engine's own fallback so the two cannot drift.
    fn default() -> Self {
        EditionShape::new(None, None).into()
    }
}

impl From<EditionShape> for EditionShapeDto {
    fn from(s: EditionShape) -> Self {
        let EditionShape {
            width_over_height,
            width_source,
            thickness_over_height,
            thickness_source,
        } = s;
        EditionShapeDto {
            width_over_height,
            width_source: width_source.into(),
            thickness_over_height,
            thickness_source: thickness_source.into(),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookTagDto {
    pub tag: String,
    pub source: String,
    /// The origin's own shelf string, before normalization.
    #[serde(default)]
    pub raw: Option<String>,
}

impl From<BookTag> for BookTagDto {
    fn from(t: BookTag) -> Self {
        let BookTag { tag, source, raw } = t;
        BookTagDto { tag, source, raw }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeReportDto {
    pub src_existed: bool,
    /// The book that remains, holding `dst`'s details: `dst` or `src`, the same on every device
    /// that folds the same two. `null` only from a build that does not say, where it is `dst`.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub remains: Option<i64>,
    pub highlights_moved: usize,
    pub highlights_dropped: usize,
    pub notes_moved: usize,
    pub readings_moved: usize,
    pub flashcards_moved: usize,
    pub flashcards_dropped: usize,
    pub device_links_moved: usize,
    pub files_moved: usize,
    #[serde(default)]
    pub orphaned_cover: Option<String>,
}

impl From<MergeReport> for MergeReportDto {
    fn from(r: MergeReport) -> Self {
        let MergeReport {
            src_existed,
            remains,
            highlights_moved,
            highlights_dropped,
            notes_moved,
            readings_moved,
            flashcards_moved,
            flashcards_dropped,
            device_links_moved,
            files_moved,
            orphaned_cover,
        } = r;
        MergeReportDto {
            src_existed,
            remains: Some(remains),
            highlights_moved,
            highlights_dropped,
            notes_moved,
            readings_moved,
            flashcards_moved,
            flashcards_dropped,
            device_links_moved,
            files_moved,
            orphaned_cover,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReadingDto {
    pub id: i64,
    pub book_id: i64,
    #[serde(default)]
    pub started_at: Option<i64>,
    /// `null` means open; at most one reading per book may be open.
    #[serde(default)]
    pub finished_at: Option<i64>,
    pub status: ReadingStateDto,
    /// `manual` | `koreader` | `migrated` | `goodreads` | `calibre`; a `String` because importers
    /// add values.
    pub source: String,
    #[serde(default)]
    pub current_page: Option<i64>,
    #[serde(default)]
    pub ko_status: Option<KoStatusDto>,
    #[serde(default)]
    pub ko_percent: Option<f64>,
    #[serde(default)]
    pub ko_rating: Option<i64>,
    pub created_at: i64,
    pub last_modified: i64,
    /// This reading's progress, not the book's.
    pub progress: ProgressDto,
    /// When the reader put this read down. Set only while `status` is `abandoned`; `null` there means
    /// it was put down before the date was recorded.
    #[serde(default)]
    pub put_down_at: Option<i64>,
}

impl ReadingDto {
    /// A reading beside its computed progress. No `From<Reading>`: a reading alone cannot give
    /// progress.
    pub fn new(r: Reading, progress: Progress) -> ReadingDto {
        ReadingDto {
            progress: progress.into(),
            ..ReadingDto::bare(r)
        }
    }

    fn bare(r: Reading) -> ReadingDto {
        let Reading {
            id,
            book_id,
            started_at,
            finished_at,
            status,
            source,
            current_page,
            ko_status,
            ko_percent,
            ko_rating,
            created_at,
            last_modified,
            put_down_at,
        } = r;
        ReadingDto {
            progress: ProgressDto::Untouched,
            put_down_at,
            id,
            book_id,
            started_at,
            finished_at,
            status: ReadingState::from(status.as_str()).into(),
            source,
            current_page,
            ko_status: ko_status.map(|s| KoStatus::from(s.as_str()).into()),
            ko_percent,
            ko_rating,
            created_at,
            last_modified,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighlightDto {
    pub id: i64,
    pub book_id: i64,
    pub text: String,
    #[serde(default)]
    pub chapter: Option<String>,
    #[serde(default)]
    pub page: Option<i64>,
    /// KOReader's note; rewritten toward the device on every import.
    #[serde(default)]
    pub ko_note: Option<String>,
    /// The reader's own annotation; never touched by an import.
    #[serde(default)]
    pub annotation: Option<String>,
    #[serde(default)]
    pub ko_datetime: Option<String>,
    /// The reading this was captured during, when dates could place it; `null` is an ordinary answer.
    #[serde(default)]
    pub reading_id: Option<i64>,
    pub source: String,
    pub created_at: i64,
    /// The page as the document numbers it (`xiv`, `1234`), which a citation gives; `page` is
    /// the page's position in the file. Absent where the source gave no label.
    #[serde(default)]
    pub page_label: Option<String>,
    /// What kind of mark it is; absent where the source did not say, or names a kind a client's
    /// build is too old to read.
    #[serde(default, deserialize_with = "known_or_none")]
    pub mark: Option<HighlightMarkDto>,
}

impl From<Highlight> for HighlightDto {
    fn from(h: Highlight) -> Self {
        let Highlight {
            id,
            book_id,
            text,
            chapter,
            page,
            origin_note,
            annotation,
            ko_datetime,
            reading_id,
            source,
            origin: _,
            copy_id: _,
            origin_id: _,
            pos_kind: _,
            text_unavailable: _,
            created_at,
            page_label,
            mark,
        } = h;
        HighlightDto {
            id,
            book_id,
            text,
            chapter,
            page,
            ko_note: origin_note,
            annotation,
            ko_datetime,
            reading_id,
            source,
            created_at,
            page_label,
            mark: mark.map(Into::into),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteKindDto {
    #[default]
    Note,
    Session,
    Reflection,
    Review,
    Question,
    Claim,
    /// The one note about an item as a source; needs `book_id`.
    Literature,
}

impl From<NoteKindDto> for NoteKind {
    fn from(k: NoteKindDto) -> Self {
        match k {
            NoteKindDto::Note => NoteKind::Note,
            NoteKindDto::Session => NoteKind::Session,
            NoteKindDto::Reflection => NoteKind::Reflection,
            NoteKindDto::Review => NoteKind::Review,
            NoteKindDto::Question => NoteKind::Question,
            NoteKindDto::Claim => NoteKind::Claim,
            NoteKindDto::Literature => NoteKind::Literature,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteDto {
    pub id: i64,
    #[serde(default)]
    pub book_id: Option<i64>,
    #[serde(default)]
    pub reading_id: Option<i64>,
    #[serde(default)]
    pub highlight_id: Option<i64>,
    #[serde(default)]
    pub page: Option<i64>,
    #[serde(default)]
    pub location: Option<String>,
    /// Relative to the vault root; `note_path` is the absolute path.
    pub file_path: String,
    pub title: String,
    /// `note` | `session` | `reflection` | `review` | `question` | `claim` | `literature`, or a
    /// word a newer build wrote, which behaves as `note`.
    pub kind: String,
    #[serde(default)]
    pub created_at: Option<i64>,
    /// Unix seconds; stamped by the engine on every insert and body save.
    #[serde(default)]
    pub last_modified: Option<i64>,
    /// The base of the note's body, for `UpdateNoteBodyFrom` and `UpdateNotePartFrom`. Filled by
    /// `GetNote` only; `null` in every list, or from a build that does not say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub body_base: Option<String>,
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResurfaceReasonDto {
    OpenBook,
    Notebook,
}

impl From<bookmole::ResurfaceReason> for ResurfaceReasonDto {
    fn from(r: bookmole::ResurfaceReason) -> Self {
        match r {
            bookmole::ResurfaceReason::OpenBook => ResurfaceReasonDto::OpenBook,
            bookmole::ResurfaceReason::Notebook => ResurfaceReasonDto::Notebook,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResurfacedDto {
    pub note: NoteDto,
    pub reason: ResurfaceReasonDto,
}

impl From<bookmole::Resurfaced> for ResurfacedDto {
    fn from(r: bookmole::Resurfaced) -> Self {
        let bookmole::Resurfaced { note, reason } = r;
        ResurfacedDto {
            note: note.into(),
            reason: reason.into(),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResurfacedPassageDto {
    pub highlight: HighlightDto,
    pub reason: ResurfaceReasonDto,
}

impl From<bookmole::ResurfacedPassage> for ResurfacedPassageDto {
    fn from(r: bookmole::ResurfacedPassage) -> Self {
        let bookmole::ResurfacedPassage { highlight, reason } = r;
        ResurfacedPassageDto {
            highlight: highlight.into(),
            reason: reason.into(),
        }
    }
}

impl From<NoteRecord> for NoteDto {
    fn from(n: NoteRecord) -> Self {
        let NoteRecord {
            id,
            book_id,
            reading_id,
            highlight_id,
            page,
            location,
            file_path,
            title,
            kind,
            created_at,
            last_modified,
        } = n;
        NoteDto {
            id,
            book_id,
            reading_id,
            highlight_id,
            page,
            location,
            file_path,
            title,
            kind,
            created_at: created_at.map(|t| t.unix_timestamp()),
            last_modified: last_modified.map(|t| t.unix_timestamp()),
            body_base: None,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewNoteDto {
    #[serde(default)]
    pub book_id: Option<i64>,
    #[serde(default)]
    pub reading_id: Option<i64>,
    #[serde(default)]
    pub highlight_id: Option<i64>,
    #[serde(default)]
    pub page: Option<i64>,
    #[serde(default)]
    pub location: Option<String>,
    #[serde(default)]
    pub kind: NoteKindDto,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub body: String,
}

impl From<NewNoteDto> for NewNoteInput {
    fn from(d: NewNoteDto) -> Self {
        NewNoteInput {
            book_id: d.book_id,
            reading_id: d.reading_id,
            highlight_id: d.highlight_id,
            page: d.page,
            location: d.location,
            kind: d.kind.into(),
            title: d.title,
            body: d.body,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedNoteDto {
    pub id: i64,
    pub title: String,
    /// Absolute path of the markdown file.
    pub file: String,
    pub links: Vec<String>,
}

impl From<CreatedNote> for CreatedNoteDto {
    fn from(n: CreatedNote) -> Self {
        let CreatedNote {
            id,
            title,
            file,
            links,
        } = n;
        CreatedNoteDto {
            id,
            title,
            file: path_str(&file),
            links,
        }
    }
}

/// Which index a search covers, or `null` for both. A filter; ordering is never the caller's.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchSourceDto {
    Note,
    Highlight,
}

impl From<SearchSourceDto> for SearchSource {
    fn from(s: SearchSourceDto) -> Self {
        match s {
            SearchSourceDto::Note => SearchSource::Note,
            SearchSourceDto::Highlight => SearchSource::Highlight,
        }
    }
}

/// One hit in the ranked list, tagged on `kind`; exactly one of note or highlight is present.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SearchHitDto {
    Note {
        note: NoteDto,
        /// The matching text with `>>` and `<<` around the terms.
        snippet: String,
    },
    Highlight {
        highlight: HighlightDto,
        snippet: String,
    },
}

impl From<SearchHit> for SearchHitDto {
    fn from(h: SearchHit) -> Self {
        match h {
            SearchHit::Note { note, snippet } => SearchHitDto::Note {
                note: note.into(),
                snippet,
            },
            SearchHit::Highlight { highlight, snippet } => SearchHitDto::Highlight {
                highlight: highlight.into(),
                snippet,
            },
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingLinkDto {
    pub target_title: String,
    /// The note it resolves to; `null` is a forward reference, not an error.
    #[serde(default)]
    pub note: Option<NoteDto>,
}

impl From<OutgoingLink> for OutgoingLinkDto {
    fn from(l: OutgoingLink) -> Self {
        let OutgoingLink { target_title, to } = l;
        OutgoingLinkDto {
            target_title,
            note: to.map(Into::into),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkDirectionDto {
    Incoming,
    Outgoing,
}

impl From<LinkDirection> for LinkDirectionDto {
    fn from(d: LinkDirection) -> Self {
        match d {
            LinkDirection::Incoming => Self::Incoming,
            LinkDirection::Outgoing => Self::Outgoing,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookFaceDto {
    pub id: i64,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub cover_path: Option<String>,
    #[serde(default)]
    pub cover_shelf_path: Option<String>,
}

impl From<Book> for BookFaceDto {
    fn from(b: Book) -> Self {
        let cover_shelf_path = b.shelf_cover_path().map(str::to_string);
        let Book {
            id,
            title,
            cover_path,
            sort_title: _,
            authors: _,
            translators: _,
            publisher: _,
            publish_year: _,
            first_published: _,
            language: _,
            isbn_10: _,
            isbn_13: _,
            openlibrary_key: _,
            googlebooks_id: _,
            cover_url: _,
            page_count: _,
            description: _,
            first_sentence: _,
            subjects: _,
            series: _,
            series_index: _,
            kind: _,
            reader_kind: _,
            cover_width: _,
            cover_height: _,
            cover_accent: _,
            cover_thumb_path: _,
            current_page: _,
            finished: _,
            reading_status: _,
            ko_percent: _,
            date_started: _,
            date_finished: _,
            created_at: _,
            last_modified: _,
        } = b;
        BookFaceDto {
            id: id.unwrap_or_default(),
            title,
            cover_path,
            cover_shelf_path,
        }
    }
}

/// One link of a note, either direction. `paragraph` is the reader's own writing; never log
/// above `trace!`.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkContextDto {
    pub direction: LinkDirectionDto,
    /// The `[[wikilink]]` target as written; for an outgoing forward reference, the only name the
    /// other note has.
    pub target_title: String,
    /// The other note; `null` only for an outgoing forward reference.
    #[serde(default)]
    pub note: Option<NoteDto>,
    #[serde(default)]
    pub book: Option<BookFaceDto>,
    /// Incoming only: the paragraph holding the link, cut to about 600 bytes on a char boundary;
    /// `null` otherwise.
    #[serde(default)]
    pub paragraph: Option<String>,
    /// Byte offsets `[start, end)` of the `[[...]]` token in `paragraph`; bytes, not UTF-16 units.
    /// Present iff `paragraph` is.
    #[serde(default)]
    pub link_range: Option<(usize, usize)>,
    /// Some of the paragraph was cut, at either end.
    #[serde(default)]
    pub truncated: bool,
    /// The cut took the paragraph's head. Implies `truncated`.
    #[serde(default)]
    pub truncated_start: bool,
}

impl From<LinkContext> for LinkContextDto {
    fn from(l: LinkContext) -> Self {
        let LinkContext {
            paragraph,
            direction,
            target_title,
            note,
            book,
        } = l;
        let (paragraph, link_range, truncated, truncated_start) = match paragraph {
            Some(bookmole::LinkParagraph {
                text,
                link_range,
                truncated,
                truncated_start,
            }) => (Some(text), Some(link_range), truncated, truncated_start),
            None => (None, None, false, false),
        };
        LinkContextDto {
            direction: direction.into(),
            target_title,
            note: note.map(Into::into),
            book: book.map(Into::into),
            paragraph,
            link_range,
            truncated,
            truncated_start,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenReadingDto {
    pub book: BookDto,
    pub reading: ReadingDto,
}

impl From<(Book, Reading)> for OpenReadingDto {
    fn from((book, reading): (Book, Reading)) -> Self {
        let progress = Progress::of_reading(&reading, book.page_count);
        OpenReadingDto {
            book: book.into(),
            reading: ReadingDto::new(reading, progress),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadingSortDto {
    /// Most recently finished first; open readings last.
    #[default]
    Finished,
    Started,
    LastModified,
}

impl From<ReadingSortDto> for ReadingSort {
    fn from(s: ReadingSortDto) -> Self {
        match s {
            ReadingSortDto::Finished => ReadingSort::Finished,
            ReadingSortDto::Started => ReadingSort::Started,
            ReadingSortDto::LastModified => ReadingSort::LastModified,
        }
    }
}

/// Which readings a list is about. Every field absent means every reading.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadingFilterDto {
    #[serde(default)]
    pub book_id: Option<i64>,
    #[serde(default)]
    pub status: Option<ReadingStateDto>,
    /// `true` is a reading still open. Abandoned readings stay open, so this is not redundant with
    /// `status`.
    #[serde(default)]
    pub open: Option<bool>,
    /// Readings that finished inside this span of days, UTC; an inverted span is `InvalidInput`.
    #[serde(default)]
    pub finished_in: Option<DayRangeDto>,
}

impl TryFrom<ReadingFilterDto> for ReadingFilter {
    type Error = bookmole::EngineError;

    // Fallible because the engine validates the day range; this layer must not route around that.
    fn try_from(f: ReadingFilterDto) -> Result<Self, Self::Error> {
        Ok(ReadingFilter {
            book_id: f.book_id,
            status: f.status.map(Into::into),
            open: f.open,
            finished_in: f
                .finished_in
                .map(|r| DayRange::new(&r.from, &r.to))
                .transpose()?,
        })
    }
}

/// A page of the library's readings: filter, order and slice. The request carries these flat.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadingQueryDto {
    #[serde(default)]
    pub sort: ReadingSortDto,
    #[serde(default)]
    pub filter: Option<ReadingFilterDto>,
    /// Negative means no limit. No serde default: an omitted `0` would silently be an empty page.
    pub limit: i64,
    #[serde(default)]
    pub offset: i64,
}

impl Default for ReadingQueryDto {
    // Hand-written: a derived `Default` would give `limit: 0` against the engine's `-1`.
    fn default() -> Self {
        let q = ReadingQuery::default();
        ReadingQueryDto {
            sort: ReadingSortDto::default(),
            filter: None,
            limit: q.limit,
            offset: q.offset,
        }
    }
}

impl TryFrom<ReadingQueryDto> for ReadingQuery {
    type Error = bookmole::EngineError;

    fn try_from(q: ReadingQueryDto) -> Result<Self, Self::Error> {
        Ok(ReadingQuery {
            sort: q.sort.into(),
            filter: q
                .filter
                .map(TryInto::try_into)
                .transpose()?
                .unwrap_or_default(),
            limit: q.limit,
            offset: q.offset,
        })
    }
}

/// One row of the library-wide readings list.
/// The book's progress fields describe its current read; `reading.progress` is this read's.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReadingRowDto {
    pub book: BookDto,
    pub reading: ReadingDto,
    /// Which read this is, 1-based, oldest first over every reading of the book, never over the
    /// page. Never optional.
    pub read_number: i64,
    pub of_reads: i64,
    /// The passage a card shows for this reading, or `null` when its highlights are all unattributed.
    #[serde(default)]
    pub passage: Option<HighlightDto>,
}

impl From<ReadingRow> for ReadingRowDto {
    fn from(r: ReadingRow) -> Self {
        let ReadingRow {
            book,
            reading,
            progress,
            count,
            passage,
        } = r;
        let bookmole::ReadCount {
            number: read_number,
            of: of_reads,
        } = count;
        ReadingRowDto {
            book: book.into(),
            reading: ReadingDto::new(reading, progress),
            read_number,
            of_reads,
            passage: passage.map(Into::into),
        }
    }
}

/// Years a wall's readings ended in, and whether any is still open. Open readings are in no year.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadingYearsDto {
    /// Newest first; a year is listed iff a matching reading closed in it.
    pub years: Vec<i32>,
    pub open: bool,
}

impl From<ReadingYears> for ReadingYearsDto {
    fn from(y: ReadingYears) -> Self {
        let ReadingYears { years, open } = y;
        ReadingYearsDto { years, open }
    }
}

/// One row of a note list. `excerpt` is the reader's own writing, about 280 bytes on a char
/// boundary; never log it.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteRowDto {
    pub note: NoteDto,
    #[serde(default)]
    pub book: Option<BookFaceDto>,
    /// `null` unless the body opens with `# heading` or the title was typed; always `null` for
    /// reflections and reviews.
    #[serde(default)]
    pub heading: Option<String>,
    pub excerpt: String,
    /// `1` for an ordinary note.
    pub parts: i64,
    /// Unix seconds: the newest part's date; the list's order.
    pub latest_part_at: i64,
    /// The latest part's page, else the note's.
    #[serde(default)]
    pub latest_part_page: Option<i64>,
    /// Distinct targets the body names, written or not.
    pub links_out: i64,
    pub links_in: i64,
    /// The hub note id of its thread; `null` when it links nothing and nothing links it.
    #[serde(default)]
    pub thread: Option<i64>,
    /// Which read of its book the note's reading is (1-based, oldest first); `null` for a note
    /// that names no reading.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub read_number: Option<i64>,
    /// How many reads that book has; `null` beside a `null` `read_number`.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub of_reads: Option<i64>,
}

impl From<bookmole::NoteRow> for NoteRowDto {
    fn from(r: bookmole::NoteRow) -> Self {
        let bookmole::NoteRow {
            note,
            book,
            heading,
            excerpt,
            parts,
            latest_part_at,
            latest_part_page,
            links_out,
            links_in,
            thread,
            read,
        } = r;
        let (read_number, of_reads) = match read {
            Some(bookmole::ReadCount { number, of }) => (Some(number), Some(of)),
            None => (None, None),
        };
        NoteRowDto {
            note: note.into(),
            book: book.map(Into::into),
            heading,
            excerpt,
            parts,
            latest_part_at,
            latest_part_page,
            links_out,
            links_in,
            thread,
            read_number,
            of_reads,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotePeriodDto {
    pub year: i32,
    /// 1-12.
    pub month: u8,
}

/// A thread (connected component of resolved links, at least two notes). Its id is its hub's.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadDto {
    /// The member with the most distinct neighbours (ties to the newest, then the lowest id).
    pub hub: NoteRowDto,
    pub notes: i64,
    /// Distinct, in order of first appearance among members newest first.
    pub books: Vec<BookFaceDto>,
    /// Members whose latest part is at or after `since`; `0` without one.
    pub joined: i64,
    pub members: Vec<i64>,
}

impl From<bookmole::ThreadSummary> for ThreadDto {
    fn from(t: bookmole::ThreadSummary) -> Self {
        let bookmole::ThreadSummary {
            hub,
            notes,
            books,
            joined,
            members,
        } = t;
        ThreadDto {
            hub: hub.into(),
            notes,
            books: map(books),
            joined,
            members,
        }
    }
}

/// One wikilink a note wrote. `to` is `null` for a note not yet written.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteLinkDto {
    pub from: NoteRowDto,
    pub target_title: String,
    #[serde(default)]
    pub to: Option<NoteDto>,
}

impl From<bookmole::NoteLink> for NoteLinkDto {
    fn from(l: bookmole::NoteLink) -> Self {
        let bookmole::NoteLink {
            from,
            target_title,
            to,
        } = l;
        NoteLinkDto {
            from: from.into(),
            target_title,
            to: to.map(Into::into),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum GraphScopeDto {
    Everything,
    Recent {
        since: i64,
    },
    Book {
        book_id: i64,
    },
    /// One note and its neighbours out to `steps` (1 or 2, else `invalid_input`), plus up to five
    /// unlinked mentions.
    Around {
        note_id: i64,
        steps: u8,
    },
}

impl From<GraphScopeDto> for bookmole::GraphScope {
    fn from(s: GraphScopeDto) -> Self {
        use bookmole::GraphScope as G;
        match s {
            GraphScopeDto::Everything => G::Everything,
            GraphScopeDto::Recent { since } => G::Recent { since },
            GraphScopeDto::Book { book_id } => G::Book { book_id },
            GraphScopeDto::Around { note_id, steps } => G::Around { note_id, steps },
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphEdgeKindDto {
    Link,
    /// `from` mentions `to`'s title without linking it; `around` only.
    Mention,
}

impl From<bookmole::GraphEdgeKind> for GraphEdgeKindDto {
    fn from(k: bookmole::GraphEdgeKind) -> Self {
        match k {
            bookmole::GraphEdgeKind::Link => GraphEdgeKindDto::Link,
            bookmole::GraphEdgeKind::Mention => GraphEdgeKindDto::Mention,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphNodeDto {
    /// `n<id>` for a note, `t<lowercased title>` for an unwritten link; opaque except as edges name it.
    pub key: String,
    /// `null` for an unwritten link.
    #[serde(default)]
    pub row: Option<NoteRowDto>,
    pub title: String,
    /// Distinct nodes it shares an edge with in this graph.
    pub degree: i64,
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphEdgeDto {
    pub from: String,
    pub to: String,
    pub kind: GraphEdgeKindDto,
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteGraphDto {
    pub nodes: Vec<GraphNodeDto>,
    /// Deduped per `(from, to)`; every end is a node in `nodes`.
    pub edges: Vec<GraphEdgeDto>,
}

impl From<bookmole::NoteGraphView> for NoteGraphDto {
    fn from(g: bookmole::NoteGraphView) -> Self {
        let bookmole::NoteGraphView { nodes, edges } = g;
        NoteGraphDto {
            nodes: nodes
                .into_iter()
                .map(|n| {
                    let bookmole::GraphNodeView {
                        key,
                        row,
                        title,
                        degree,
                    } = n;
                    GraphNodeDto {
                        key,
                        row: row.map(Into::into),
                        title,
                        degree,
                    }
                })
                .collect(),
            edges: edges
                .into_iter()
                .map(|e| {
                    let bookmole::GraphEdgeView { from, to, kind } = e;
                    GraphEdgeDto {
                        from,
                        to,
                        kind: kind.into(),
                    }
                })
                .collect(),
        }
    }
}

/// One dated part of a note. `n` is the 1-based position `UpdateNotePart` addresses. `body` is
/// the reader's writing.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotePartDto {
    pub n: i64,
    /// Unix seconds.
    pub at: i64,
    #[serde(default)]
    pub page: Option<i64>,
    pub body: String,
}

impl From<bookmole::NotePart> for NotePartDto {
    fn from(p: bookmole::NotePart) -> Self {
        let bookmole::NotePart { n, at, page, body } = p;
        NotePartDto { n, at, page, body }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkPreviewDto {
    pub outgoing: Vec<OutgoingLinkDto>,
    pub incoming: Vec<LinkContextDto>,
}

impl From<bookmole::LinkPreview> for LinkPreviewDto {
    fn from(p: bookmole::LinkPreview) -> Self {
        let bookmole::LinkPreview { outgoing, incoming } = p;
        LinkPreviewDto {
            outgoing: map(outgoing),
            incoming: map(incoming),
        }
    }
}

fn map<T, U: From<T>>(items: Vec<T>) -> Vec<U> {
    items.into_iter().map(U::from).collect()
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RatingScaleDto {
    pub id: i64,
    pub name: String,
    pub min: f64,
    pub max: f64,
    pub step: f64,
}

impl From<RatingScale> for RatingScaleDto {
    fn from(s: RatingScale) -> Self {
        let RatingScale {
            id,
            name,
            min,
            max,
            step,
        } = s;
        RatingScaleDto {
            id,
            name,
            min,
            max,
            step,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RatingDto {
    /// The scale travels with the value: the Goodreads map is user-editable, so a bare number is
    /// not re-derivable.
    pub scale: RatingScaleDto,
    pub value: f64,
}

impl From<Rating> for RatingDto {
    fn from(r: Rating) -> Self {
        let Rating { scale, value } = r;
        RatingDto {
            scale: scale.into(),
            value,
        }
    }
}

/// One entry of the Goodreads lookup table; a scale point with no entry is not listed.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RatingMapEntryDto {
    pub value: f64,
    /// 0-5 in quarters.
    pub goodreads: f64,
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookFileDto {
    pub sha256: String,
    pub book_id: i64,
    pub format: String,
    #[serde(default)]
    pub original_name: Option<String>,
    pub size: i64,
    pub added_at: i64,
}

impl From<BookFile> for BookFileDto {
    fn from(f: BookFile) -> Self {
        let BookFile {
            sha256,
            book_id,
            format,
            original_name,
            size,
            added_at,
        } = f;
        BookFileDto {
            sha256,
            book_id,
            format,
            original_name,
            size,
            added_at,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileMatchDto {
    Sha256,
    Isbn,
    /// A DOI or arXiv id the file names as its own, which the book holds.
    Identifier,
    Md5,
    Title,
    /// A rung a client's build is too old to name.
    #[serde(other)]
    Other,
}

impl From<FileMatch> for FileMatchDto {
    fn from(m: FileMatch) -> Self {
        match m {
            FileMatch::Sha256 => FileMatchDto::Sha256,
            FileMatch::Isbn => FileMatchDto::Isbn,
            FileMatch::Identifier => FileMatchDto::Identifier,
            FileMatch::Md5 => FileMatchDto::Md5,
            FileMatch::Title => FileMatchDto::Title,
        }
    }
}

/// Why a PDF's text was not read: the file is still added, titled from its name.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PdfUnreadDto {
    /// Reading it takes more memory than this device gives a reading, or the file is too large.
    TooLarge,
    /// Reading it took too long, or stopped the reader some other way.
    TooComplex,
    Encrypted,
    /// It is damaged, or not a PDF.
    Unreadable,
    /// The PDF reader could not start.
    ReaderNotStarted,
    /// A reason a client's build is too old to name.
    #[serde(other)]
    Other,
}

impl From<PdfUnread> for PdfUnreadDto {
    fn from(u: PdfUnread) -> Self {
        match u {
            PdfUnread::TooLarge => PdfUnreadDto::TooLarge,
            PdfUnread::TooComplex => PdfUnreadDto::TooComplex,
            PdfUnread::Encrypted => PdfUnreadDto::Encrypted,
            PdfUnread::Unreadable => PdfUnreadDto::Unreadable,
            PdfUnread::ReaderNotStarted => PdfUnreadDto::ReaderNotStarted,
        }
    }
}

/// An identifier a file names as its own, and where in the file it was read.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundIdentifierDto {
    /// `doi`, `arxiv` or `isbn`.
    pub scheme: String,
    /// As the scheme normalises it.
    pub value: String,
    /// `xmp`, `info`, `arxiv-stamp`, `first-page`, `copyright-page` or `epub`; text, so a place a
    /// newer engine reads still parses.
    pub found_in: String,
}

impl From<FoundIdentifier> for FoundIdentifierDto {
    fn from(f: FoundIdentifier) -> Self {
        let FoundIdentifier {
            scheme,
            value,
            found_in,
        } = f;
        FoundIdentifierDto {
            scheme: scheme.to_string(),
            value,
            found_in: found_in.as_str().to_string(),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileOutcomeDto {
    Stored,
    AlreadyOwned,
    Unmatched,
}

impl From<FileOutcome> for FileOutcomeDto {
    fn from(o: FileOutcome) -> Self {
        match o {
            FileOutcome::Stored => FileOutcomeDto::Stored,
            FileOutcome::AlreadyOwned => FileOutcomeDto::AlreadyOwned,
            FileOutcome::Unmatched => FileOutcomeDto::Unmatched,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileIdentityDto {
    pub path: String,
    pub sha256: String,
    pub partial_md5: String,
    pub format: String,
    pub size: i64,
    #[serde(default)]
    pub title: Option<String>,
    /// Page count the file declares (pdf only). Absent is not zero.
    #[serde(default)]
    pub page_count: Option<i64>,
    #[serde(default)]
    pub matched_book_id: Option<i64>,
    #[serde(default)]
    pub matched_by: Option<FileMatchDto>,
    #[serde(default)]
    pub candidates: Vec<MatchCandidateDto>,
    /// Identifiers the file names as its own, strongest first. `null` from older builds.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub identifiers: Option<Vec<FoundIdentifierDto>>,
    /// PDF only: why its text was not read. `null` where it was read, and from older builds.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub unread: Option<PdfUnreadDto>,
}

impl From<FileIdentity> for FileIdentityDto {
    // The domain's `(i64, FileMatch)` tuple becomes two named nullable fields so a later element
    // cannot shift positions.
    fn from(i: FileIdentity) -> Self {
        let FileIdentity {
            path,
            sha256,
            partial_md5,
            format,
            size,
            title,
            page_count,
            matched,
            candidates,
            identifiers,
            // The file's own titles are checked against a provider's record below the seam; no
            // screen shows them apart from `title`.
            title_evidence: _,
            unread,
        } = i;
        FileIdentityDto {
            path: path_str(&path),
            sha256,
            partial_md5,
            format,
            size,
            title,
            page_count,
            matched_book_id: matched.map(|(id, _)| id),
            matched_by: matched.map(|(_, m)| m.into()),
            candidates: candidates.into_iter().map(Into::into).collect(),
            identifiers: Some(identifiers.into_iter().map(Into::into).collect()),
            unread: unread.map(Into::into),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileImportReportDto {
    pub outcome: FileOutcomeDto,
    #[serde(default)]
    pub book_id: Option<i64>,
    #[serde(default)]
    pub matched_by: Option<FileMatchDto>,
    pub created_book: bool,
    pub sha256: String,
    #[serde(default)]
    pub stored_path: Option<String>,
    #[serde(default)]
    pub candidates: Vec<MatchCandidateDto>,
    /// When Bookmole is the home of files: the file as the book store now holds it.
    #[serde(default)]
    pub store_file: Option<StoredFileDto>,
    /// When Bookmole is the home and the book store could not take the file now; the import
    /// itself stands.
    #[serde(default)]
    pub store_error: Option<String>,
    /// The file brought its book back from Recently deleted (`ImportFile`); `AddFileToBook`
    /// attaches to the book named and never does. `null` from older builds.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub restored_from_recently_deleted: Option<bool>,
    /// The identifier the file names whose provider's record was taken as the item's, and where
    /// in the file it was read. `null` when no record was taken, and from older builds.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub identified_by: Option<FoundIdentifierDto>,
    /// PDF only: why its text was not read. `null` where it was read, and from older builds.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub unread: Option<PdfUnreadDto>,
}

impl From<FileImportReport> for FileImportReportDto {
    fn from(r: FileImportReport) -> Self {
        let FileImportReport {
            outcome,
            book_id,
            matched_by,
            created_book,
            sha256,
            stored_path,
            candidates,
            store_file,
            store_error,
            restored,
            identified_by,
            marks_unread: _,
            unread,
        } = r;
        FileImportReportDto {
            unread: unread.map(Into::into),
            identified_by: identified_by.map(Into::into),
            store_file: store_file.map(Into::into),
            store_error,
            restored_from_recently_deleted: Some(restored),
            outcome: outcome.into(),
            book_id,
            matched_by: matched_by.map(Into::into),
            created_book,
            sha256,
            stored_path: opt_path(&stored_path),
            candidates: candidates.into_iter().map(Into::into).collect(),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlashcardDto {
    pub id: i64,
    /// The book this card was captured from. No serde default: `0` is not a book.
    pub book_id: i64,
    /// The passage the word came from; `null` or absent means the card is not anchored.
    #[serde(default)]
    pub highlight_id: Option<i64>,
    pub word: String,
    #[serde(default)]
    pub context: Option<String>,
    pub book_title: String,
    pub exported: bool,
}

impl From<FlashcardRow> for FlashcardDto {
    fn from(c: FlashcardRow) -> Self {
        let FlashcardRow {
            id,
            book_id,
            highlight_id,
            word,
            context,
            book_title,
            exported,
        } = c;
        FlashcardDto {
            id,
            book_id,
            highlight_id,
            word,
            context,
            book_title,
            exported,
        }
    }
}

/// One Anki export as text: contents, card count and a name to save under. The caller owns the
/// file.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnkiExportDto {
    pub text: String,
    pub count: usize,
    pub filename: String,
}

impl From<AnkiExport> for AnkiExportDto {
    fn from(e: AnkiExport) -> Self {
        let AnkiExport {
            text,
            count,
            filename,
        } = e;
        AnkiExportDto {
            text,
            count,
            filename,
        }
    }
}

/// An Anki export written into `exports/` beside the vault; `path` is `null` when no card went out.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedAnkiExportDto {
    pub path: Option<String>,
    pub count: usize,
}

impl From<SavedAnkiExport> for SavedAnkiExportDto {
    fn from(e: SavedAnkiExport) -> Self {
        let SavedAnkiExport { path, count } = e;
        SavedAnkiExportDto {
            path: opt_path(&path),
            count,
        }
    }
}

/// Another annotation the reader wrote on a highlight, held beside the one it shows. Arrives when
/// two highlights turn out to be one, or when another is promoted over it.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnnotationAlternativeDto {
    pub highlight_id: i64,
    /// Also its handle: `PromoteAnnotationAlternative` and `RemoveAnnotationAlternative` name it
    /// by highlight and text.
    pub text: String,
    /// Unix seconds.
    pub set_aside_at: i64,
}

impl From<AnnotationAlternative> for AnnotationAlternativeDto {
    fn from(a: AnnotationAlternative) -> Self {
        let AnnotationAlternative {
            highlight_id,
            text,
            set_aside_at,
        } = a;
        AnnotationAlternativeDto {
            highlight_id,
            text,
            set_aside_at,
        }
    }
}

/// Ids of the passages one note cites, not rows, so private text is not resent per citing note.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteCitationsDto {
    pub note_id: i64,
    /// In book reading order. Empty is an answer.
    pub highlight_ids: Vec<i64>,
}

impl From<NoteCitations> for NoteCitationsDto {
    fn from(c: NoteCitations) -> Self {
        let NoteCitations {
            note_id,
            highlight_ids,
        } = c;
        NoteCitationsDto {
            note_id,
            highlight_ids,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchRequestDto {
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub publisher: Option<String>,
    #[serde(default)]
    pub translator: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub year: Option<i64>,
    #[serde(default)]
    pub isbn: Option<String>,
    #[serde(default)]
    pub limit: u32,
}

impl From<SearchRequestDto> for SearchRequest {
    fn from(d: SearchRequestDto) -> Self {
        SearchRequest {
            query: d.query,
            title: d.title,
            author: d.author,
            publisher: d.publisher,
            translator: d.translator,
            language: d.language,
            year: d.year,
            isbn: d.isbn,
            limit: d.limit,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderIdDto {
    OpenLibrary,
    GoogleBooks,
    /// Answers a DOI only; never asked by a search.
    Crossref,
    /// Answers an arXiv id only; never asked by a search.
    Arxiv,
    /// Asked a DOI or an arXiv id its owner has no record of; never asked by a search.
    Openalex,
    /// A provider a client's build is too old to name. Refused where a request names it.
    #[serde(other)]
    Other,
}

impl From<ProviderId> for ProviderIdDto {
    fn from(p: ProviderId) -> Self {
        match p {
            ProviderId::OpenLibrary => ProviderIdDto::OpenLibrary,
            ProviderId::GoogleBooks => ProviderIdDto::GoogleBooks,
            ProviderId::Crossref => ProviderIdDto::Crossref,
            ProviderId::Arxiv => ProviderIdDto::Arxiv,
            ProviderId::OpenAlex => ProviderIdDto::Openalex,
        }
    }
}

impl TryFrom<ProviderIdDto> for ProviderId {
    type Error = bookmole::EngineError;

    fn try_from(p: ProviderIdDto) -> Result<Self, Self::Error> {
        Ok(match p {
            ProviderIdDto::OpenLibrary => ProviderId::OpenLibrary,
            ProviderIdDto::GoogleBooks => ProviderId::GoogleBooks,
            ProviderIdDto::Crossref => ProviderId::Crossref,
            ProviderIdDto::Arxiv => ProviderId::Arxiv,
            ProviderIdDto::Openalex => ProviderId::OpenAlex,
            ProviderIdDto::Other => {
                return Err(bookmole::EngineError::InvalidInput(
                    "a provider this build does not know".into(),
                ));
            }
        })
    }
}

/// One field of a search result and the provider whose value it holds. `field` uses the names
/// `FieldSourceDto::field` reports. Only a provider can be named, never the user.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldClaimDto {
    pub field: String,
    pub provider: ProviderIdDto,
}

impl From<FieldClaim> for FieldClaimDto {
    fn from(c: FieldClaim) -> Self {
        let FieldClaim { field, provider } = c;
        FieldClaimDto {
            field,
            provider: provider.into(),
        }
    }
}

impl TryFrom<FieldClaimDto> for FieldClaim {
    type Error = bookmole::EngineError;

    fn try_from(c: FieldClaimDto) -> Result<Self, Self::Error> {
        let FieldClaimDto { field, provider } = c;
        Ok(FieldClaim {
            field,
            provider: provider.try_into()?,
        })
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RankedResultDto {
    pub book: BookDto,
    pub sources: Vec<ProviderIdDto>,
    pub score: f64,
    /// The library's copy of this book, matched on ISBN; tells a frontend whether choosing it adds
    /// or opens.
    #[serde(default)]
    pub shelf_id: Option<i64>,
    /// Which provider supplied each field of `book`. Sent back unchanged with `save_search_result`
    /// or `add_search_result_to_list`, it records where the saved book's fields came from. `null`
    /// only from an engine that does not report it.
    #[serde(default)]
    pub claims: Option<Vec<FieldClaimDto>>,
}

impl From<RankedResult> for RankedResultDto {
    fn from(r: RankedResult) -> Self {
        let RankedResult {
            book,
            sources,
            score,
            shelf_id,
            claims,
        } = r;
        RankedResultDto {
            book: book.into(),
            sources: sources.into_iter().map(Into::into).collect(),
            score,
            shelf_id,
            claims: Some(claims.into_iter().map(Into::into).collect()),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SearchOutcomeDto {
    pub results: Vec<RankedResultDto>,
    pub warnings: Vec<DiagnosticDto>,
}

impl From<SearchOutcome> for SearchOutcomeDto {
    fn from(o: SearchOutcome) -> Self {
        let SearchOutcome { results, warnings } = o;
        SearchOutcomeDto {
            results: results.into_iter().map(Into::into).collect(),
            warnings: warnings.into_iter().map(Into::into).collect(),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeverityDto {
    Warning,
    Error,
}

impl From<Severity> for SeverityDto {
    fn from(s: Severity) -> Self {
        match s {
            Severity::Warning => SeverityDto::Warning,
            Severity::Error => SeverityDto::Error,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClassDto {
    Network,
    Timeout,
    RateLimited,
    Decode,
    Parse,
    Io,
    #[serde(other)]
    Other,
}

impl From<ErrorClass> for ErrorClassDto {
    fn from(c: ErrorClass) -> Self {
        match c {
            ErrorClass::Network => ErrorClassDto::Network,
            ErrorClass::Timeout => ErrorClassDto::Timeout,
            ErrorClass::RateLimited => ErrorClassDto::RateLimited,
            ErrorClass::Decode => ErrorClassDto::Decode,
            ErrorClass::Parse => ErrorClassDto::Parse,
            ErrorClass::Io => ErrorClassDto::Io,
            ErrorClass::Other => ErrorClassDto::Other,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DiagnosticKindDto {
    ProviderFailed {
        provider: ProviderIdDto,
        class: ErrorClassDto,
    },
    ProviderTimedOut {
        provider: ProviderIdDto,
        after_secs: u64,
    },
    ProviderRateLimited {
        provider: ProviderIdDto,
        /// Seconds until it is asked again, rounded up.
        retry_after_secs: u64,
    },
    /// The provider did not answer and a cached answer was shown; `fetched_at` is unix seconds.
    ProviderAnsweredFromCache {
        provider: ProviderIdDto,
        fetched_at: i64,
    },
    KeptRecordUnreadable {
        provider: ProviderIdDto,
    },
    /// A detail or identifier of a provider's record the library cannot hold was left out.
    ProviderRecordTrimmed {
        provider: ProviderIdDto,
        field: String,
    },
    /// The offline index of well-known works could not be used; `class` is null when this build
    /// has none.
    OfflineIndexUnavailable {
        class: Option<ErrorClassDto>,
    },
    SidecarUnreadable {
        path: String,
        class: ErrorClassDto,
    },
    SidecarUnparsable {
        path: String,
    },
    NoSidecarsFound {
        path: String,
    },
    UnknownDeviceStatus {
        path: String,
        status: String,
    },
    SidecarNotIdentified {
        path: String,
    },
    /// Reported once per file, however many highlights it names.
    SidecarAnchorsUnsupported {
        path: String,
        entries: usize,
    },
    GoodreadsRowSkipped {
        row: usize,
    },
    GoodreadsReviewDiverged {
        title: String,
    },
    GoodreadsRatingDiverged {
        title: String,
    },
    GoodreadsUnanchoredReview {
        title: String,
    },
    GoodreadsUndatableRereads {
        title: String,
        dropped: usize,
    },
    GoodreadsRatingUnmapped {
        title: String,
    },
    GoodreadsRereadsDropped {
        title: String,
        dropped: usize,
    },
    CalibreRowSkipped {
        calibre_id: i64,
    },
    CalibreRowNotIdentified {
        calibre_id: i64,
    },
    CalibreCoverUnreadable {
        path: String,
    },
    // Five variants rather than one "unavailable": absence is ordinary here and the next move
    // differs for each.
    StatisticsDbAbsent {
        path: String,
    },
    StatisticsDbUnreadable {
        path: String,
        class: ErrorClassDto,
    },
    StatisticsSchemaUnknown {
        path: String,
        version: i64,
    },
    StatisticsBookUnmatched {
        md5: String,
    },
    StatisticsBookNotIdentified {
        title: String,
    },
    /// A provider's cover URL would not download; the URL is not carried across the wire.
    CoverUnavailable {
        class: ErrorClassDto,
    },
    /// A PDF's annotations could not be read; nothing was imported or removed.
    PdfUnreadable {
        path: String,
        class: ErrorClassDto,
    },
    PdfEncrypted {
        path: String,
    },
    /// Highlights whose annotation is gone from the PDF but carry the reader's own text, so they
    /// were kept.
    PdfAnnotationsKept {
        path: String,
        count: u32,
    },
    /// The PDF was read only in part, so nothing was removed.
    PdfScanIncomplete {
        path: String,
    },
    /// No Apple Books database in the folder searched; not an error.
    AppleBooksAbsent {
        path: String,
    },
    AppleBooksPermissionDenied {
        path: String,
    },
    AppleBooksDbUnreadable {
        path: String,
        class: ErrorClassDto,
    },
    AppleBooksSchemaUnknown {
        path: String,
        table: String,
    },
    /// A table lacks optional columns; its rows imported without them.
    AppleBooksColumnsMissing {
        path: String,
        table: String,
        columns: Vec<String>,
    },
    AppleBooksHighlightsKept {
        asset_id: String,
        count: u32,
    },
    KindleClippingsUnreadable {
        path: String,
        class: ErrorClassDto,
    },
    /// Entries in a language or layout this build does not read, or broken; one per file, not imported.
    KindleEntriesUnparsed {
        path: String,
        count: u32,
    },
    /// A clippings title with no matching book; its entries wait to be attached.
    KindleTitleUnmatched {
        title: String,
        entries: u32,
    },
    KindleNotebookUnreadable {
        path: String,
        class: ErrorClassDto,
    },
    KindleNotebookUnmatched {
        path: String,
        title: Option<String>,
    },
    /// An import that adds books matched one in Recently deleted, and brought it back.
    BookRestored {
        book_id: i64,
        title: String,
    },
    /// A pull from a reader's device matched a book in Recently deleted: what was new is kept
    /// under it, and it stays there.
    BookInRecentlyDeleted {
        book_id: i64,
        title: String,
    },
    /// The book an import was writing highlights to was removed for good meanwhile: `skipped` of
    /// them were not imported, and the import went on with the next book.
    BookRemovedWhileImporting {
        book_id: i64,
        title: String,
        skipped: u32,
    },
    /// A note's file could not be read, so the note keeps the text last indexed.
    NoteUnreadable {
        note_id: i64,
        path: String,
        class: ErrorClassDto,
    },
}

impl From<DiagnosticKind> for DiagnosticKindDto {
    #[expect(clippy::too_many_lines)]
    fn from(k: DiagnosticKind) -> Self {
        use DiagnosticKind as K;
        match k {
            K::ProviderFailed { provider, class } => DiagnosticKindDto::ProviderFailed {
                provider: provider.into(),
                class: class.into(),
            },
            K::ProviderTimedOut { provider, after } => DiagnosticKindDto::ProviderTimedOut {
                provider: provider.into(),
                after_secs: after.as_secs(),
            },
            K::ProviderRateLimited {
                provider,
                retry_after,
            } => DiagnosticKindDto::ProviderRateLimited {
                provider: provider.into(),
                retry_after_secs: retry_after.as_secs() + u64::from(retry_after.subsec_nanos() > 0),
            },
            K::ProviderAnsweredFromCache {
                provider,
                fetched_at,
            } => DiagnosticKindDto::ProviderAnsweredFromCache {
                provider: provider.into(),
                fetched_at,
            },
            K::KeptRecordUnreadable { provider } => DiagnosticKindDto::KeptRecordUnreadable {
                provider: provider.into(),
            },
            K::ProviderRecordTrimmed { provider, field } => {
                DiagnosticKindDto::ProviderRecordTrimmed {
                    provider: provider.into(),
                    field,
                }
            }
            K::OfflineIndexUnavailable { class } => DiagnosticKindDto::OfflineIndexUnavailable {
                class: class.map(Into::into),
            },
            K::SidecarUnreadable { path, class } => DiagnosticKindDto::SidecarUnreadable {
                path: path_str(&path),
                class: class.into(),
            },
            K::SidecarUnparsable { path } => DiagnosticKindDto::SidecarUnparsable {
                path: path_str(&path),
            },
            K::NoSidecarsFound { path } => DiagnosticKindDto::NoSidecarsFound {
                path: path_str(&path),
            },
            K::UnknownDeviceStatus { path, status } => DiagnosticKindDto::UnknownDeviceStatus {
                path: path_str(&path),
                status,
            },
            K::SidecarNotIdentified { path } => DiagnosticKindDto::SidecarNotIdentified {
                path: path_str(&path),
            },
            K::SidecarAnchorsUnsupported { path, entries } => {
                DiagnosticKindDto::SidecarAnchorsUnsupported {
                    path: path_str(&path),
                    entries,
                }
            }
            K::GoodreadsRowSkipped { row } => DiagnosticKindDto::GoodreadsRowSkipped { row },
            K::GoodreadsReviewDiverged { title } => {
                DiagnosticKindDto::GoodreadsReviewDiverged { title }
            }
            K::GoodreadsRatingDiverged { title } => {
                DiagnosticKindDto::GoodreadsRatingDiverged { title }
            }
            K::GoodreadsUnanchoredReview { title } => {
                DiagnosticKindDto::GoodreadsUnanchoredReview { title }
            }
            K::GoodreadsUndatableRereads { title, dropped } => {
                DiagnosticKindDto::GoodreadsUndatableRereads { title, dropped }
            }
            K::GoodreadsRatingUnmapped { title } => {
                DiagnosticKindDto::GoodreadsRatingUnmapped { title }
            }
            K::GoodreadsRereadsDropped { title, dropped } => {
                DiagnosticKindDto::GoodreadsRereadsDropped { title, dropped }
            }
            K::CalibreRowSkipped { calibre_id } => {
                DiagnosticKindDto::CalibreRowSkipped { calibre_id }
            }
            K::CalibreRowNotIdentified { calibre_id } => {
                DiagnosticKindDto::CalibreRowNotIdentified { calibre_id }
            }
            K::CalibreCoverUnreadable { path } => DiagnosticKindDto::CalibreCoverUnreadable {
                path: path_str(&path),
            },
            K::StatisticsDbAbsent { path } => DiagnosticKindDto::StatisticsDbAbsent {
                path: path_str(&path),
            },
            K::StatisticsDbUnreadable { path, class } => {
                DiagnosticKindDto::StatisticsDbUnreadable {
                    path: path_str(&path),
                    class: class.into(),
                }
            }
            K::StatisticsSchemaUnknown { path, version } => {
                DiagnosticKindDto::StatisticsSchemaUnknown {
                    path: path_str(&path),
                    version,
                }
            }
            K::StatisticsBookUnmatched { md5 } => {
                DiagnosticKindDto::StatisticsBookUnmatched { md5 }
            }
            K::StatisticsBookNotIdentified { title } => {
                DiagnosticKindDto::StatisticsBookNotIdentified { title }
            }
            K::CoverUnavailable { class } => DiagnosticKindDto::CoverUnavailable {
                class: class.into(),
            },
            K::PdfUnreadable { path, class } => DiagnosticKindDto::PdfUnreadable {
                path: path_str(&path),
                class: class.into(),
            },
            K::PdfEncrypted { path } => DiagnosticKindDto::PdfEncrypted {
                path: path_str(&path),
            },
            K::PdfAnnotationsKept { path, count } => DiagnosticKindDto::PdfAnnotationsKept {
                path: path_str(&path),
                count: u32::try_from(count).unwrap_or(u32::MAX),
            },
            K::PdfScanIncomplete { path } => DiagnosticKindDto::PdfScanIncomplete {
                path: path_str(&path),
            },
            K::AppleBooksAbsent { path } => DiagnosticKindDto::AppleBooksAbsent {
                path: path_str(&path),
            },
            K::AppleBooksPermissionDenied { path } => {
                DiagnosticKindDto::AppleBooksPermissionDenied {
                    path: path_str(&path),
                }
            }
            K::AppleBooksDbUnreadable { path, class } => {
                DiagnosticKindDto::AppleBooksDbUnreadable {
                    path: path_str(&path),
                    class: class.into(),
                }
            }
            K::AppleBooksSchemaUnknown { path, table } => {
                DiagnosticKindDto::AppleBooksSchemaUnknown {
                    path: path_str(&path),
                    table,
                }
            }
            K::AppleBooksColumnsMissing {
                path,
                table,
                columns,
            } => DiagnosticKindDto::AppleBooksColumnsMissing {
                path: path_str(&path),
                table,
                columns,
            },
            K::AppleBooksHighlightsKept { asset_id, count } => {
                DiagnosticKindDto::AppleBooksHighlightsKept {
                    asset_id,
                    count: u32::try_from(count).unwrap_or(u32::MAX),
                }
            }
            K::KindleClippingsUnreadable { path, class } => {
                DiagnosticKindDto::KindleClippingsUnreadable {
                    path: path_str(&path),
                    class: class.into(),
                }
            }
            K::KindleEntriesUnparsed { path, count } => DiagnosticKindDto::KindleEntriesUnparsed {
                path: path_str(&path),
                count: u32::try_from(count).unwrap_or(u32::MAX),
            },
            K::KindleTitleUnmatched { title, entries } => DiagnosticKindDto::KindleTitleUnmatched {
                title,
                entries: u32::try_from(entries).unwrap_or(u32::MAX),
            },
            K::KindleNotebookUnreadable { path, class } => {
                DiagnosticKindDto::KindleNotebookUnreadable {
                    path: path_str(&path),
                    class: class.into(),
                }
            }
            K::KindleNotebookUnmatched { path, title } => {
                DiagnosticKindDto::KindleNotebookUnmatched {
                    path: path_str(&path),
                    title,
                }
            }
            K::BookRestored { book_id, title } => {
                DiagnosticKindDto::BookRestored { book_id, title }
            }
            K::BookInRecentlyDeleted { book_id, title } => {
                DiagnosticKindDto::BookInRecentlyDeleted { book_id, title }
            }
            K::BookRemovedWhileImporting {
                book_id,
                title,
                skipped,
            } => DiagnosticKindDto::BookRemovedWhileImporting {
                book_id,
                title,
                skipped: u32::try_from(skipped).unwrap_or(u32::MAX),
            },
            K::NoteUnreadable {
                note_id,
                path,
                class,
            } => DiagnosticKindDto::NoteUnreadable {
                note_id,
                path: path_str(&path),
                class: class.into(),
            },
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticDto {
    #[serde(flatten)]
    pub kind: DiagnosticKindDto,
    pub severity: SeverityDto,
    pub detail: String,
    /// `Diagnostic`'s `Display`, byte-for-byte what the CLI prints, so clients do not re-derive it.
    pub display: String,
}

impl From<Diagnostic> for DiagnosticDto {
    fn from(d: Diagnostic) -> Self {
        let display = d.to_string();
        let Diagnostic {
            kind,
            severity,
            detail,
        } = d;
        DiagnosticDto {
            display,
            kind: kind.into(),
            severity: severity.into(),
            detail,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
/// A library book offered as a choice when an import cannot match; a client sends `book_id`
/// back to link it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatchCandidateDto {
    pub book_id: i64,
    pub title: String,
    #[serde(default)]
    pub authors_display: Vec<String>,
    /// The year, where the record has one; separates same-author variants.
    #[serde(default)]
    pub publish_year: Option<i64>,
    pub score: f64,
    /// The book is in Recently deleted: choosing it in an import that adds books brings it back;
    /// a pull from a reader's device keeps what is new under it there. `null` from a build
    /// before Recently deleted.
    #[serde(default)]
    pub in_recently_deleted: Option<bool>,
}

impl From<MatchCandidate> for MatchCandidateDto {
    fn from(c: MatchCandidate) -> Self {
        let MatchCandidate {
            book_id,
            title,
            authors_display,
            publish_year,
            score,
            in_recently_deleted,
        } = c;
        MatchCandidateDto {
            book_id,
            title,
            authors_display,
            publish_year,
            score,
            in_recently_deleted: Some(in_recently_deleted),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchMethodDto {
    Md5,
    Isbn,
    Title,
    New,
}

impl From<MatchMethod> for MatchMethodDto {
    fn from(m: MatchMethod) -> Self {
        match m {
            MatchMethod::Md5 => MatchMethodDto::Md5,
            MatchMethod::Isbn => MatchMethodDto::Isbn,
            MatchMethod::Title => MatchMethodDto::Title,
            MatchMethod::New => MatchMethodDto::New,
        }
    }
}

/// The device's own status; `Other` keeps the raw string.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum KoStatusDto {
    Reading,
    Abandoned,
    Complete,
    Other { raw: String },
}

impl From<KoStatus> for KoStatusDto {
    fn from(s: KoStatus) -> Self {
        match s {
            KoStatus::Reading => KoStatusDto::Reading,
            KoStatus::Abandoned => KoStatusDto::Abandoned,
            KoStatus::Complete => KoStatusDto::Complete,
            KoStatus::Other(raw) => KoStatusDto::Other { raw },
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BookImportStatsDto {
    pub book_id: i64,
    pub book_title: String,
    pub inserted: usize,
    /// Rows whose device-owned fields the sidecar disagreed with; never includes `annotation`,
    /// which is ours.
    pub updated: usize,
    pub skipped: usize,
    pub flashcards: usize,
    pub matched_by: MatchMethodDto,
    #[serde(default)]
    pub percent_finished: Option<f64>,
    #[serde(default)]
    pub status: Option<KoStatusDto>,
    #[serde(default)]
    pub rating: Option<i64>,
}

impl From<BookImportStats> for BookImportStatsDto {
    fn from(s: BookImportStats) -> Self {
        let BookImportStats {
            book_id,
            book_title,
            inserted,
            updated,
            skipped,
            flashcards,
            matched_by,
            percent_finished,
            status,
            rating,
        } = s;
        BookImportStatsDto {
            book_id,
            book_title,
            inserted,
            updated,
            skipped,
            flashcards,
            matched_by: matched_by.into(),
            percent_finished,
            status: status.map(Into::into),
            rating,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnmatchedSidecarDto {
    pub path: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub partial_md5: Option<String>,
    #[serde(default)]
    pub candidates: Vec<MatchCandidateDto>,
}

impl From<UnmatchedSidecar> for UnmatchedSidecarDto {
    fn from(u: UnmatchedSidecar) -> Self {
        let UnmatchedSidecar {
            path,
            title,
            partial_md5,
            candidates,
        } = u;
        UnmatchedSidecarDto {
            path: path_str(&path),
            title,
            partial_md5,
            candidates: candidates.into_iter().map(Into::into).collect(),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ImportReportDto {
    pub imported: Vec<BookImportStatsDto>,
    pub unmatched: Vec<UnmatchedSidecarDto>,
    pub warnings: Vec<DiagnosticDto>,
}

impl From<ImportReport> for ImportReportDto {
    fn from(r: ImportReport) -> Self {
        let ImportReport {
            imported,
            unmatched,
            warnings,
        } = r;
        ImportReportDto {
            imported: imported.into_iter().map(Into::into).collect(),
            unmatched: unmatched.into_iter().map(Into::into).collect(),
            warnings: warnings.into_iter().map(Into::into).collect(),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PullReportDto {
    pub stats: BookImportStatsDto,
    pub warnings: Vec<DiagnosticDto>,
}

impl From<PullReport> for PullReportDto {
    fn from(r: PullReport) -> Self {
        let PullReport { stats, warnings } = r;
        PullReportDto {
            stats: stats.into(),
            warnings: warnings.into_iter().map(Into::into).collect(),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DeviceStateDto {
    New {
        candidates: Vec<MatchCandidateDto>,
    },
    Unchanged,
    Updated {
        new_highlights: usize,
        refreshed: usize,
    },
    Unreadable {
        diagnostic: DiagnosticDto,
    },
}

impl From<DeviceState> for DeviceStateDto {
    fn from(s: DeviceState) -> Self {
        match s {
            DeviceState::New { candidates } => DeviceStateDto::New {
                candidates: candidates.into_iter().map(Into::into).collect(),
            },
            DeviceState::Unchanged => DeviceStateDto::Unchanged,
            DeviceState::Updated {
                new_highlights,
                refreshed,
            } => DeviceStateDto::Updated {
                new_highlights,
                refreshed,
            },
            DeviceState::Unreadable(d) => DeviceStateDto::Unreadable {
                diagnostic: d.into(),
            },
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceBookDto {
    pub path: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub authors: Option<String>,
    #[serde(default)]
    pub partial_md5: Option<String>,
    #[serde(default)]
    pub book_id: Option<i64>,
    #[serde(default)]
    pub matched_by: Option<MatchMethodDto>,
    pub state: DeviceStateDto,
    #[serde(default)]
    pub ko_percent: Option<f64>,
    #[serde(default)]
    pub ko_status: Option<KoStatusDto>,
}

impl From<DeviceBook> for DeviceBookDto {
    fn from(b: DeviceBook) -> Self {
        let DeviceBook {
            path,
            title,
            authors,
            partial_md5,
            book_id,
            matched_by,
            state,
            ko_percent,
            ko_status,
        } = b;
        DeviceBookDto {
            path: path_str(&path),
            title,
            authors,
            partial_md5,
            book_id,
            matched_by: matched_by.map(Into::into),
            state: state.into(),
            ko_percent,
            ko_status: ko_status.map(Into::into),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DeviceScanDto {
    pub root: String,
    pub books: Vec<DeviceBookDto>,
    pub warnings: Vec<DiagnosticDto>,
    /// Sidecars this scan evaluated, and sidecars answered from the `sidecar_seen` cache.
    pub parsed: usize,
    pub cached: usize,
}

impl From<DeviceScan> for DeviceScanDto {
    fn from(s: DeviceScan) -> Self {
        let DeviceScan {
            root,
            books,
            warnings,
            parsed,
            cached,
        } = s;
        DeviceScanDto {
            root: path_str(&root),
            books: books.into_iter().map(Into::into).collect(),
            warnings: warnings.into_iter().map(Into::into).collect(),
            parsed,
            cached,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginConditionDto {
    Absent,
    Current,
    Upgradable,
    Unversioned,
    Obstructed,
}

impl From<PluginCondition> for PluginConditionDto {
    fn from(c: PluginCondition) -> Self {
        match c {
            PluginCondition::Absent => PluginConditionDto::Absent,
            PluginCondition::Current => PluginConditionDto::Current,
            PluginCondition::Upgradable => PluginConditionDto::Upgradable,
            PluginCondition::Unversioned => PluginConditionDto::Unversioned,
            PluginCondition::Obstructed => PluginConditionDto::Obstructed,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginStatusDto {
    pub mount: String,
    /// Exactly where an install would write; shown before asking.
    pub plugin_dir: String,
    pub installed: bool,
    pub installed_version: Option<i64>,
    pub our_version: i64,
    pub paired: bool,
    /// Our id for this reader; `None` when none of its pairings is ours.
    pub device_id: Option<String>,
    /// Every computer this reader is paired with, in file order. Carries no token.
    pub pairings: Vec<PairingDto>,
    pub modified: Vec<String>,
    pub unrecognised: Vec<String>,
    pub condition: PluginConditionDto,
}

impl From<PluginStatus> for PluginStatusDto {
    fn from(s: PluginStatus) -> Self {
        // Read before the struct is taken apart: `condition()` borrows fields the moves below consume.
        let condition = s.condition().into();
        let PluginStatus {
            mount,
            plugin_dir,
            installed,
            installed_version,
            our_version,
            paired,
            device_id,
            pairings,
            modified,
            unrecognised,
        } = s;
        PluginStatusDto {
            condition,
            mount: path_str(&mount),
            plugin_dir: path_str(&plugin_dir),
            installed,
            installed_version,
            our_version,
            paired,
            device_id,
            pairings: pairings.into_iter().map(Into::into).collect(),
            modified,
            unrecognised,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ListenerModeDto {
    Off,
    /// Bound until `until` (unix seconds) or until a push completes, whichever is first.
    Window {
        until: i64,
    },
    Always,
}

impl From<ListenerMode> for ListenerModeDto {
    fn from(m: ListenerMode) -> Self {
        match m {
            ListenerMode::Off => ListenerModeDto::Off,
            ListenerMode::Window { until } => ListenerModeDto::Window { until },
            ListenerMode::Always => ListenerModeDto::Always,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListenerStatusDto {
    pub mode: ListenerModeDto,
    pub tcp_port: Option<u16>,
    /// Completed pushes since this host started; a count of things done, never of things waiting.
    pub pushes: u64,
    pub last_push_at: Option<i64>,
    /// This computer's LAN address, for a person to type into a reader. A hint: nothing may store
    /// it or join on it.
    pub lan_address: Option<String>,
}

impl ListenerStatusDto {
    // Not a `From<ListenerStatus>`: the listener does not know the address, so a conversion would
    // report none.
    pub fn new(s: ListenerStatus, lan_address: Option<String>) -> Self {
        let ListenerStatus {
            mode,
            tcp_port,
            pushes,
            last_push_at,
        } = s;
        ListenerStatusDto {
            mode: mode.into(),
            tcp_port,
            pushes,
            last_push_at,
            lan_address,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingDto {
    /// Who this reader is to that computer; each computer mints its own.
    pub device_id: String,
    /// The computer's hostname at install time; `None` for older plugins.
    pub name: Option<String>,
    pub paired_at: Option<i64>,
}

impl From<Pairing> for PairingDto {
    fn from(p: Pairing) -> Self {
        let Pairing {
            device_id,
            name,
            paired_at,
        } = p;
        PairingDto {
            device_id,
            name,
            paired_at,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallReportDto {
    pub plugin_dir: String,
    pub device_id: String,
    pub version: i64,
    /// Relative to `plugin_dir`.
    pub written: Vec<String>,
    pub upgraded_from: Option<i64>,
}

impl From<InstallReport> for InstallReportDto {
    fn from(r: InstallReport) -> Self {
        let InstallReport {
            plugin_dir,
            device_id,
            version,
            written,
            upgraded_from,
        } = r;
        InstallReportDto {
            plugin_dir: path_str(&plugin_dir),
            device_id,
            version,
            written,
            upgraded_from,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UninstallReportDto {
    pub plugin_dir: String,
    pub removed: Vec<String>,
    pub forgot_device: Option<String>,
}

impl From<UninstallReport> for UninstallReportDto {
    fn from(r: UninstallReport) -> Self {
        let UninstallReport {
            plugin_dir,
            removed,
            forgot_device,
            removed_pairings: _,
        } = r;
        UninstallReportDto {
            plugin_dir: path_str(&plugin_dir),
            removed,
            forgot_device,
        }
    }
}

/// A paired reader without its token, which is a secret that must not reach clients or logs.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedDeviceDto {
    pub device_id: String,
    pub label: Option<String>,
    pub plugin_version: i64,
    pub installed_at: i64,
    /// Where it was last plugged in; a breadcrumb, nothing may key on it.
    pub last_mount_path: Option<String>,
    /// When this reader was last in our hands; stamped by `plugin_status`.
    pub last_seen_at: Option<i64>,
    /// When everything this reader had was last brought across; only `SyncMount` stamps it. `None`
    /// means not since tracking began.
    pub last_synced_at: Option<i64>,
    /// When this reader last reached us over the network; distinct from `last_seen_at` and
    /// `last_synced_at`.
    pub last_wireless_at: Option<i64>,
    /// The reader's address when it last reached us; a breadcrumb, nothing may join on it.
    pub last_lan_addr: Option<String>,
}

impl From<PairedDevice> for PairedDeviceDto {
    fn from(d: PairedDevice) -> Self {
        let PairedDevice {
            device_id,
            label,
            plugin_version,
            installed_at,
            last_mount_path,
            last_seen_at,
            last_synced_at,
            last_wireless_at,
            last_lan_addr,
            token: _,
        } = d;
        PairedDeviceDto {
            device_id,
            label,
            plugin_version,
            installed_at,
            last_mount_path,
            last_seen_at,
            last_synced_at,
            last_wireless_at,
            last_lan_addr,
        }
    }
}

/// What one whole-device sync did. `found` and `synced` differ: nothing to bring across versus
/// nothing on the device.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MountSyncDto {
    pub mount: String,
    /// The paired reader this mount is, when it is one; `None` is not a failure and books still import.
    pub device_id: Option<String>,
    pub found: usize,
    pub synced: usize,
    pub reports: Vec<PullReportDto>,
    pub warnings: Vec<DiagnosticDto>,
}

impl From<MountSync> for MountSyncDto {
    fn from(s: MountSync) -> Self {
        let MountSync {
            mount,
            device_id,
            found,
            synced,
            reports,
            warnings,
        } = s;
        MountSyncDto {
            mount: path_str(&mount),
            device_id,
            found,
            synced,
            reports: reports.into_iter().map(Into::into).collect(),
            warnings: warnings.into_iter().map(Into::into).collect(),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoodreadsMatchDto {
    ExternalId,
    Isbn,
    Title,
    New,
}

impl From<GoodreadsMatch> for GoodreadsMatchDto {
    fn from(m: GoodreadsMatch) -> Self {
        match m {
            GoodreadsMatch::ExternalId => GoodreadsMatchDto::ExternalId,
            GoodreadsMatch::Isbn => GoodreadsMatchDto::Isbn,
            GoodreadsMatch::Title => GoodreadsMatchDto::Title,
            GoodreadsMatch::New => GoodreadsMatchDto::New,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextOutcomeDto {
    Absent,
    Written,
    Unchanged,
    KeptOurs,
}

impl From<TextOutcome> for TextOutcomeDto {
    fn from(o: TextOutcome) -> Self {
        match o {
            TextOutcome::Absent => TextOutcomeDto::Absent,
            TextOutcome::Written => TextOutcomeDto::Written,
            TextOutcome::Unchanged => TextOutcomeDto::Unchanged,
            TextOutcome::KeptOurs => TextOutcomeDto::KeptOurs,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoodreadsBookReportDto {
    #[serde(default)]
    pub book_id: Option<i64>,
    pub title: String,
    pub matched_by: GoodreadsMatchDto,
    pub readings_added: usize,
    pub tags_added: usize,
    pub review: TextOutcomeDto,
    pub private_notes: TextOutcomeDto,
    #[serde(default)]
    pub rating: Option<f64>,
}

impl From<GoodreadsBookReport> for GoodreadsBookReportDto {
    fn from(r: GoodreadsBookReport) -> Self {
        let GoodreadsBookReport {
            book_id,
            title,
            matched_by,
            readings_added,
            tags_added,
            review,
            private_notes,
            rating,
        } = r;
        GoodreadsBookReportDto {
            book_id,
            title,
            matched_by: matched_by.into(),
            readings_added,
            tags_added,
            review: review.into(),
            private_notes: private_notes.into(),
            rating,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnmatchedRowDto {
    pub row: usize,
    pub title: String,
    pub authors: Vec<String>,
    #[serde(default)]
    pub external_id: Option<String>,
    #[serde(default)]
    pub candidates: Vec<MatchCandidateDto>,
}

impl From<UnmatchedRow> for UnmatchedRowDto {
    fn from(u: UnmatchedRow) -> Self {
        let UnmatchedRow {
            row,
            title,
            authors,
            external_id,
            candidates,
        } = u;
        UnmatchedRowDto {
            row,
            title,
            authors,
            external_id,
            candidates: candidates.into_iter().map(Into::into).collect(),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GoodreadsReportDto {
    pub dry_run: bool,
    pub rows: usize,
    pub books: Vec<GoodreadsBookReportDto>,
    pub unmatched: Vec<UnmatchedRowDto>,
    pub warnings: Vec<DiagnosticDto>,
}

impl From<GoodreadsReport> for GoodreadsReportDto {
    fn from(r: GoodreadsReport) -> Self {
        let GoodreadsReport {
            dry_run,
            rows,
            books,
            unmatched,
            warnings,
        } = r;
        GoodreadsReportDto {
            dry_run,
            rows,
            books: books.into_iter().map(Into::into).collect(),
            unmatched: unmatched.into_iter().map(Into::into).collect(),
            warnings: warnings.into_iter().map(Into::into).collect(),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibreStatusDto {
    /// Absolute path of `ebook-convert`, when found.
    #[serde(default)]
    pub ebook_convert: Option<String>,
    #[serde(default)]
    pub calibredb: Option<String>,
}

impl From<&bookmole::Calibre> for CalibreStatusDto {
    fn from(c: &bookmole::Calibre) -> Self {
        CalibreStatusDto {
            ebook_convert: c.convert_path().map(path_str),
            calibredb: c.calibredb_path().map(path_str),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CalibreBookDto {
    pub calibre_id: i64,
    #[serde(default)]
    pub uuid: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub authors: Vec<String>,
    #[serde(default)]
    pub publisher: Option<String>,
    #[serde(default)]
    pub publish_year: Option<i64>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub isbn_10: Option<String>,
    #[serde(default)]
    pub isbn_13: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub cover: Option<String>,
    #[serde(default)]
    pub formats: Vec<String>,
    #[serde(default)]
    pub series: Option<String>,
    #[serde(default)]
    pub added: Option<i64>,
}

impl From<CalibreBook> for CalibreBookDto {
    fn from(b: CalibreBook) -> Self {
        let CalibreBook {
            calibre_id,
            uuid,
            title,
            authors,
            publisher,
            publish_year,
            language,
            isbn_10,
            isbn_13,
            description,
            tags,
            cover,
            formats,
            series,
            series_index: _,
            added,
        } = b;
        CalibreBookDto {
            calibre_id,
            uuid,
            title,
            authors,
            publisher,
            publish_year,
            language,
            isbn_10,
            isbn_13,
            description,
            tags,
            cover: opt_path(&cover),
            formats: formats.iter().map(|p| path_str(p)).collect(),
            series,
            added,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalibreMatchDto {
    Uuid,
    Isbn,
    Md5,
    Title,
    New,
}

impl From<CalibreMatch> for CalibreMatchDto {
    fn from(m: CalibreMatch) -> Self {
        match m {
            CalibreMatch::Uuid => CalibreMatchDto::Uuid,
            CalibreMatch::Isbn => CalibreMatchDto::Isbn,
            CalibreMatch::Md5 => CalibreMatchDto::Md5,
            CalibreMatch::Title => CalibreMatchDto::Title,
            CalibreMatch::New => CalibreMatchDto::New,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibreBookReportDto {
    pub calibre_id: i64,
    #[serde(default)]
    pub book_id: Option<i64>,
    pub title: String,
    pub matched_by: CalibreMatchDto,
    pub tags_added: usize,
    pub cover: bool,
    pub files_linked: usize,
}

impl From<CalibreBookReport> for CalibreBookReportDto {
    fn from(r: CalibreBookReport) -> Self {
        let CalibreBookReport {
            calibre_id,
            book_id,
            title,
            matched_by,
            tags_added,
            cover,
            files_linked,
        } = r;
        CalibreBookReportDto {
            calibre_id,
            book_id,
            title,
            matched_by: matched_by.into(),
            tags_added,
            cover,
            files_linked,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnmatchedCalibreBookDto {
    pub calibre_id: i64,
    #[serde(default)]
    pub uuid: Option<String>,
    pub title: String,
    pub authors: Vec<String>,
    #[serde(default)]
    pub candidates: Vec<MatchCandidateDto>,
}

impl From<bookmole::UnmatchedCalibreBook> for UnmatchedCalibreBookDto {
    fn from(u: bookmole::UnmatchedCalibreBook) -> Self {
        let bookmole::UnmatchedCalibreBook {
            calibre_id,
            uuid,
            title,
            authors,
            candidates,
        } = u;
        UnmatchedCalibreBookDto {
            calibre_id,
            uuid,
            title,
            authors,
            candidates: candidates.into_iter().map(Into::into).collect(),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CalibreReportDto {
    pub dry_run: bool,
    pub rows: usize,
    pub books: Vec<CalibreBookReportDto>,
    pub unmatched: Vec<UnmatchedCalibreBookDto>,
    pub warnings: Vec<DiagnosticDto>,
    /// When Bookmole is the home of files: these books' files copied into the book store. Absent
    /// when calibre is the home, or for a dry run.
    #[serde(default)]
    pub store_copy: Option<Vec<CalibreCopyEntryDto>>,
    /// Why the book store could not take them now; what was copied is kept.
    #[serde(default)]
    pub store_copy_error: Option<String>,
}

impl From<CalibreReport> for CalibreReportDto {
    fn from(r: CalibreReport) -> Self {
        let CalibreReport {
            dry_run,
            rows,
            books,
            unmatched,
            warnings,
            store_copy,
            store_copy_error,
        } = r;
        CalibreReportDto {
            store_copy: store_copy.map(|v| v.into_iter().map(Into::into).collect()),
            store_copy_error,
            dry_run,
            rows,
            books: books.into_iter().map(Into::into).collect(),
            unmatched: unmatched.into_iter().map(Into::into).collect(),
            warnings: warnings.into_iter().map(Into::into).collect(),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TocEntryDto {
    pub label: String,
    pub depth: usize,
    /// The book's own name for the place (`OEBPS/ch2.xhtml#part-two`), not a local path.
    pub target: String,
    /// Where `target` sits in the spine, when it names a spine item. Not a page number.
    #[serde(default)]
    pub spine_index: Option<usize>,
}

impl From<TocEntry> for TocEntryDto {
    fn from(e: TocEntry) -> Self {
        let TocEntry {
            label,
            depth,
            target,
            spine_index,
        } = e;
        TocEntryDto {
            label,
            depth,
            target,
            spine_index,
        }
    }
}

/// A book's chapter list and the file it was read from; derived per call, with `sha256`
/// identifying which file.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableOfContentsDto {
    pub sha256: String,
    pub entries: Vec<TocEntryDto>,
}

impl From<TableOfContents> for TableOfContentsDto {
    fn from(t: TableOfContents) -> Self {
        let TableOfContents { sha256, entries } = t;
        TableOfContentsDto {
            sha256,
            entries: entries.into_iter().map(Into::into).collect(),
        }
    }
}

/// How much a row claims; an unrecognised stored token reads back as `inferred`, never `measured`.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfidenceDto {
    Measured,
    Inferred,
}

impl From<Confidence> for ConfidenceDto {
    fn from(c: Confidence) -> Self {
        match c {
            Confidence::Measured => ConfidenceDto::Measured,
            Confidence::Inferred => ConfidenceDto::Inferred,
        }
    }
}

/// One day of one book as one source saw it. Absent `minutes`/`pages` means not known, never zero.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadingEventDto {
    pub book_id: i64,
    /// Which read this day belongs to, when the evidence agrees on one; absent if none or two
    /// windows hold it.
    #[serde(default)]
    pub reading_id: Option<i64>,
    /// `YYYY-MM-DD`, UTC.
    pub day: String,
    #[serde(default)]
    pub minutes: Option<i64>,
    #[serde(default)]
    pub pages: Option<i64>,
    /// Free text (`koreader`, `vault`, a reading's own source); not an enum so the vocabulary can grow.
    pub source: String,
    pub confidence: ConfidenceDto,
    pub created_at: i64,
}

impl From<ReadingEvent> for ReadingEventDto {
    fn from(e: ReadingEvent) -> Self {
        let ReadingEvent {
            book_id,
            reading_id,
            day,
            minutes,
            pages,
            source,
            confidence,
            created_at,
        } = e;
        ReadingEventDto {
            book_id,
            reading_id,
            day,
            minutes,
            pages,
            source,
            confidence: confidence.into(),
            created_at,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FillStatsDto {
    pub inserted: u64,
    pub updated: u64,
}

impl From<FillStats> for FillStatsDto {
    fn from(s: FillStats) -> Self {
        let FillStats { inserted, updated } = s;
        FillStatsDto { inserted, updated }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefillReportDto {
    pub highlights: FillStatsDto,
    pub notes: FillStatsDto,
    pub readings: FillStatsDto,
}

impl From<RefillReport> for RefillReportDto {
    fn from(r: RefillReport) -> Self {
        let RefillReport {
            highlights,
            notes,
            readings,
        } = r;
        RefillReportDto {
            highlights: highlights.into(),
            notes: notes.into(),
            readings: readings.into(),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DayRangeDto {
    pub from: String,
    pub to: String,
}

impl From<&DayRange> for DayRangeDto {
    fn from(r: &DayRange) -> Self {
        DayRangeDto {
            from: r.from().to_string(),
            to: r.to().to_string(),
        }
    }
}

/// What is known about a period. `minutes` and `pages` absent means no data, not zero.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivitySummaryDto {
    pub range: DayRangeDto,
    pub books_finished: i64,
    pub activity_days: i64,
    pub notes_created: i64,
    pub links_created: i64,
    #[serde(default)]
    pub minutes: Option<i64>,
    #[serde(default)]
    pub pages: Option<i64>,
}

impl From<ActivitySummary> for ActivitySummaryDto {
    fn from(s: ActivitySummary) -> Self {
        let ActivitySummary {
            range,
            books_finished,
            activity_days,
            notes_created,
            links_created,
            minutes,
            pages,
        } = s;
        ActivitySummaryDto {
            range: DayRangeDto::from(&range),
            books_finished,
            activity_days,
            notes_created,
            links_created,
            minutes,
            pages,
        }
    }
}

/// One day of a period. Only days carrying an event appear; gaps are the client's to draw.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DayActivityDto {
    pub day: String,
    pub books: i64,
    #[serde(default)]
    pub minutes: Option<i64>,
    #[serde(default)]
    pub pages: Option<i64>,
}

impl From<DayActivity> for DayActivityDto {
    fn from(d: DayActivity) -> Self {
        let DayActivity {
            day,
            books,
            minutes,
            pages,
        } = d;
        DayActivityDto {
            day,
            books,
            minutes,
            pages,
        }
    }
}

/// One month of a period. Only months carrying an event appear; not a client bucketing of
/// days, since null minutes would collapse to 0.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonthActivityDto {
    /// `YYYY-MM`.
    pub month: String,
    pub books: i64,
    pub activity_days: i64,
    #[serde(default)]
    pub minutes: Option<i64>,
    #[serde(default)]
    pub pages: Option<i64>,
}

impl From<MonthActivity> for MonthActivityDto {
    fn from(m: MonthActivity) -> Self {
        let MonthActivity {
            month,
            books,
            activity_days,
            minutes,
            pages,
        } = m;
        MonthActivityDto {
            month,
            books,
            activity_days,
            minutes,
            pages,
        }
    }
}

/// What happened, adjacently tagged on `kind`.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MomentKindDto {
    ReadingClosed,
    FirstAnnotation,
    ReflectionReached {
        note_id: i64,
        reached_book_id: i64,
    },
    /// A run of consecutive days with activity that has already ended; there is no variant for a
    /// run in progress.
    RunEnded {
        from: String,
        to: String,
        /// How many days it held; past tense, never a target.
        days: i64,
    },
}

impl From<MomentKind> for MomentKindDto {
    fn from(k: MomentKind) -> Self {
        match k {
            MomentKind::ReadingClosed => MomentKindDto::ReadingClosed,
            MomentKind::FirstAnnotation => MomentKindDto::FirstAnnotation,
            MomentKind::ReflectionReached {
                note_id,
                reached_book_id,
            } => MomentKindDto::ReflectionReached {
                note_id,
                reached_book_id,
            },
            MomentKind::RunEnded { from, to, days } => MomentKindDto::RunEnded { from, to, days },
        }
    }
}

/// One thing worth noticing, derived on every ask and stored nowhere. `reading_id` is absent
/// when no single read fits.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MomentDto {
    /// Opaque. Give it back to acknowledge; do not read it.
    pub id: String,
    pub kind: MomentKindDto,
    /// Absent only for `run_ended`, which is about the library.
    #[serde(default)]
    pub book_id: Option<i64>,
    #[serde(default)]
    pub reading_id: Option<i64>,
    /// `YYYY-MM-DD`, UTC.
    pub day: String,
    /// Unix seconds; the list arrives newest first by this.
    pub occurred_at: i64,
}

impl From<Moment> for MomentDto {
    fn from(m: Moment) -> Self {
        let Moment {
            id,
            kind,
            book_id,
            reading_id,
            day,
            occurred_at,
        } = m;
        MomentDto {
            id,
            kind: kind.into(),
            book_id,
            reading_id,
            day,
            occurred_at,
        }
    }
}

/// What an import of the device's `statistics.sqlite3` did; a device without the plugin gives
/// zero counts and a warning, not an error.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatsImportReportDto {
    #[serde(default)]
    pub schema_version: Option<i64>,
    pub books_in_db: usize,
    pub books_matched: usize,
    pub days: usize,
    pub events: FillStatsDto,
    pub warnings: Vec<DiagnosticDto>,
}

impl From<StatsImportReport> for StatsImportReportDto {
    fn from(r: StatsImportReport) -> Self {
        let StatsImportReport {
            schema_version,
            books_in_db,
            books_matched,
            days,
            events,
            warnings,
        } = r;
        StatsImportReportDto {
            schema_version,
            books_in_db,
            books_matched,
            days,
            events: events.into(),
            warnings: warnings.into_iter().map(Into::into).collect(),
        }
    }
}

/// Who supplied a field; `user` outranks every provider.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceDto {
    OpenLibrary,
    GoogleBooks,
    Calibre,
    Epub,
    /// A PDF we own; supplies a length and nothing else, unlike `Epub`.
    Pdf,
    Koreader,
    Goodreads,
    Crossref,
    Arxiv,
    Openalex,
    /// The reader's Zotero.
    Zotero,
    User,
    /// A source a client's build is too old to name.
    #[serde(other)]
    Other,
}

impl From<Source> for SourceDto {
    fn from(s: Source) -> Self {
        match s {
            Source::OpenLibrary => SourceDto::OpenLibrary,
            Source::GoogleBooks => SourceDto::GoogleBooks,
            Source::Calibre => SourceDto::Calibre,
            Source::Epub => SourceDto::Epub,
            Source::Pdf => SourceDto::Pdf,
            Source::KOReader => SourceDto::Koreader,
            Source::Goodreads => SourceDto::Goodreads,
            Source::Crossref => SourceDto::Crossref,
            Source::Arxiv => SourceDto::Arxiv,
            Source::OpenAlex => SourceDto::Openalex,
            Source::Zotero => SourceDto::Zotero,
            Source::User => SourceDto::User,
        }
    }
}

/// Where one field came from, and when. An absent entry means unclaimed: render
/// "unattributed", not "unknown provider".
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldSourceDto {
    pub field: String,
    /// The stored token, as text so a value a newer engine wrote still parses.
    pub source: String,
    pub fetched_at: i64,
}

impl From<FieldSource> for FieldSourceDto {
    fn from(f: FieldSource) -> Self {
        let FieldSource {
            field,
            source,
            fetched_at,
        } = f;
        FieldSourceDto {
            field,
            source,
            fetched_at,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnrichMatchDto {
    /// By ISBN, an identity: this edition.
    Isbn,
    Title {
        score: f64,
    },
}

impl From<EnrichMatch> for EnrichMatchDto {
    fn from(m: EnrichMatch) -> Self {
        match m {
            EnrichMatch::Isbn => EnrichMatchDto::Isbn,
            EnrichMatch::Title(score) => EnrichMatchDto::Title { score },
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnrichCandidateDto {
    pub book: BookDto,
    pub score: f64,
    pub sources: Vec<ProviderIdDto>,
}

impl From<EnrichCandidate> for EnrichCandidateDto {
    fn from(c: EnrichCandidate) -> Self {
        let EnrichCandidate {
            book,
            score,
            sources,
        } = c;
        EnrichCandidateDto {
            book: book.into(),
            score,
            sources: sources.into_iter().map(Into::into).collect(),
        }
    }
}

/// What happened, at the granularity a frontend branches on; the variants are not interchangeable.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnrichOutcomeDto {
    Enriched { matched_by: EnrichMatchDto },
    Refused { candidates: Vec<EnrichCandidateDto> },
    NothingFound,
    NoAnswer,
    Unaskable,
}

impl From<EnrichOutcome> for EnrichOutcomeDto {
    fn from(o: EnrichOutcome) -> Self {
        match o {
            EnrichOutcome::Enriched(how) => EnrichOutcomeDto::Enriched {
                matched_by: how.into(),
            },
            EnrichOutcome::Refused { candidates } => EnrichOutcomeDto::Refused {
                candidates: candidates.into_iter().map(Into::into).collect(),
            },
            EnrichOutcome::NothingFound => EnrichOutcomeDto::NothingFound,
            EnrichOutcome::NoAnswer => EnrichOutcomeDto::NoAnswer,
            EnrichOutcome::Unaskable => EnrichOutcomeDto::Unaskable,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldChangeDto {
    pub field: String,
    /// Absent where the write could not name an origin.
    #[serde(default)]
    pub source: Option<SourceDto>,
    #[serde(default)]
    pub before: Option<String>,
    pub after: String,
}

impl From<FieldChange> for FieldChangeDto {
    fn from(c: FieldChange) -> Self {
        let FieldChange {
            field,
            source,
            before,
            after,
        } = c;
        FieldChangeDto {
            field: field.to_string(),
            source: source.map(Into::into),
            before,
            after,
        }
    }
}

/// A field a provider offered and was not allowed to write; carries the offered value.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeldFieldDto {
    pub field: String,
    pub offered: String,
    #[serde(default)]
    pub offered_by: Option<SourceDto>,
    /// What was kept instead; absent where the user owns the field's pair rather than the field.
    #[serde(default)]
    pub kept: Option<String>,
}

impl From<HeldField> for HeldFieldDto {
    fn from(h: HeldField) -> Self {
        let HeldField {
            field,
            offered,
            offered_by,
            kept,
        } = h;
        HeldFieldDto {
            field: field.to_string(),
            offered,
            offered_by: offered_by.map(Into::into),
            kept,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnrichReportDto {
    pub book_id: i64,
    pub outcome: EnrichOutcomeDto,
    pub filled: Vec<FieldChangeDto>,
    pub held: Vec<HeldFieldDto>,
    #[serde(default)]
    pub cover: Option<String>,
    pub warnings: Vec<DiagnosticDto>,
}

impl From<EnrichReport> for EnrichReportDto {
    fn from(r: EnrichReport) -> Self {
        let EnrichReport {
            book_id,
            outcome,
            filled,
            held,
            cover,
            warnings,
        } = r;
        EnrichReportDto {
            book_id,
            outcome: outcome.into(),
            filled: filled.into_iter().map(Into::into).collect(),
            held: held.into_iter().map(Into::into).collect(),
            cover: opt_path(&cover),
            warnings: warnings.into_iter().map(Into::into).collect(),
        }
    }
}

/// The paths a settings screen shows; informational for a client on another machine.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathsDto {
    pub db_url: String,
    pub images_dir: String,
    pub vault_dir: String,
    pub files_dir: String,
    pub log_dir: String,
    pub exports_dir: String,
}

/// Where the library's database is and whether that folder is inside a cloud-synced location;
/// `None` for in-memory.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryLocationDto {
    pub database_dir: Option<String>,
    /// `null` when the folder is in no synced location this build recognises.
    pub cloud_folder: Option<CloudFolderDto>,
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudFolderDto {
    pub service: CloudServiceDto,
    /// The synced root, spelled as the database's path spells it.
    pub root: String,
}

/// Which kind of synced location; `cloud_storage` is a client under `~/Library/CloudStorage`
/// this build does not name.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudServiceDto {
    #[serde(rename = "icloud_drive")]
    ICloudDrive,
    Dropbox,
    GoogleDrive,
    OneDrive,
    ProtonDrive,
    Box,
    CloudStorage,
}

impl From<CloudService> for CloudServiceDto {
    fn from(s: CloudService) -> Self {
        match s {
            CloudService::ICloudDrive => CloudServiceDto::ICloudDrive,
            CloudService::Dropbox => CloudServiceDto::Dropbox,
            CloudService::GoogleDrive => CloudServiceDto::GoogleDrive,
            CloudService::OneDrive => CloudServiceDto::OneDrive,
            CloudService::ProtonDrive => CloudServiceDto::ProtonDrive,
            CloudService::Box => CloudServiceDto::Box,
            CloudService::CloudStorage => CloudServiceDto::CloudStorage,
        }
    }
}

impl From<CloudFolder> for CloudFolderDto {
    fn from(f: CloudFolder) -> Self {
        let CloudFolder { service, root } = f;
        CloudFolderDto {
            service: service.into(),
            root: path_str(&root),
        }
    }
}

impl From<LibraryLocation> for LibraryLocationDto {
    fn from(l: LibraryLocation) -> Self {
        let LibraryLocation {
            database_dir,
            cloud_folder,
        } = l;
        LibraryLocationDto {
            database_dir: opt_path(&database_dir),
            cloud_folder: cloud_folder.map(Into::into),
        }
    }
}

/// What `ExpandBookPaths` made of a list of paths: files to stage, calibre libraries not
/// walked, skips and any cut-off.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpandedPathsDto {
    pub files: Vec<String>,
    /// Folders holding calibre's `metadata.db`; calibre owns those files, so a frontend points at
    /// the calibre importer.
    pub calibre_libraries: Vec<String>,
    pub skipped: SkippedEntriesDto,
    /// `Some(n)` when the walk stopped at `n` files; `null` when nothing was left behind.
    pub cut_off_at: Option<usize>,
}

/// Entries in the walked folders that are not among the files, counted by reason; counts,
/// never paths.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedEntriesDto {
    pub hidden: usize,
    pub not_books: usize,
    /// Links to folders, never followed.
    pub linked_folders: usize,
    /// Folders below the walk's depth, not read.
    pub too_deep: usize,
    pub unreadable: usize,
}

impl From<SkippedEntries> for SkippedEntriesDto {
    fn from(s: SkippedEntries) -> Self {
        let SkippedEntries {
            hidden,
            not_books,
            linked_folders,
            too_deep,
            unreadable,
        } = s;
        SkippedEntriesDto {
            hidden,
            not_books,
            linked_folders,
            too_deep,
            unreadable,
        }
    }
}

impl From<ExpandedPaths> for ExpandedPathsDto {
    fn from(e: ExpandedPaths) -> Self {
        let ExpandedPaths {
            files,
            calibre_libraries,
            skipped,
            cut_off_at,
        } = e;
        ExpandedPathsDto {
            files: files.iter().map(|p| path_str(p)).collect(),
            calibre_libraries: calibre_libraries.iter().map(|p| path_str(p)).collect(),
            skipped: skipped.into(),
            cut_off_at,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingDto {
    pub key: String,
    /// JSON text; the engine never parses it.
    pub value: String,
}

impl From<bookmole::Setting> for SettingDto {
    fn from(s: bookmole::Setting) -> Self {
        let bookmole::Setting { key, value } = s;
        SettingDto { key, value }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShelfBookDto {
    pub id: i64,
    #[serde(default)]
    pub title: Option<String>,
    /// Each author as a person says the name; the join is the frontend's.
    #[serde(default)]
    pub authors_display: Vec<String>,
    /// The first author's surname, for a run heading. To sort, use `author_order`.
    #[serde(default)]
    pub sort_author: Option<String>,
    #[serde(default)]
    pub page_count: Option<i64>,
    #[serde(default)]
    pub cover_path: Option<String>,
    #[serde(default)]
    pub cover_shelf_path: Option<String>,
    #[serde(default)]
    pub cover_aspect: Option<f64>,
    #[serde(default)]
    pub cover_accent: Option<AccentDto>,
}

impl From<Book> for ShelfBookDto {
    fn from(b: Book) -> Self {
        let full = BookDto::from(b);
        ShelfBookDto {
            id: full.id.unwrap_or_default(),
            title: full.title,
            authors_display: full.authors_display,
            sort_author: full.sort_author,
            page_count: full.page_count,
            cover_path: full.cover_path,
            cover_shelf_path: full.cover_shelf_path,
            cover_aspect: full.cover_aspect,
            cover_accent: full.cover_accent,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReadSummaryDto {
    pub reading: ReadingDto,
    /// 1-based, oldest first, over every sibling.
    pub read_number: i64,
    pub of_reads: i64,
    /// When it was put down; `null` for a read not put down and for one put down before the column
    /// existed (not recorded).
    #[serde(default)]
    pub put_down_at: Option<i64>,
    /// Finished at, or put down at; `null` while open.
    #[serde(default)]
    pub ended_at: Option<i64>,
    /// Timeline position (unix seconds): `ended_at`, else now for an open read, else
    /// `last_modified` as an upper bound.
    pub at: i64,
    /// Whole UTC days from start to end; `null` without both ends.
    #[serde(default)]
    pub days: Option<i64>,
    #[serde(default)]
    pub rating: Option<RatingDto>,
    pub passages: i64,
    /// Notes written during this read: a reflection or review names it, an ordinary note is placed
    /// by its writing window.
    pub notes: i64,
    /// `YYYY-MM` (UTC) from start to `at`, oldest first.
    pub months: Vec<String>,
}

impl From<bookmole::HistoryRead> for ReadSummaryDto {
    fn from(r: bookmole::HistoryRead) -> Self {
        let bookmole::HistoryRead {
            book: _,
            reading,
            progress,
            state: _,
            count:
                bookmole::ReadCount {
                    number: read_number,
                    of: of_reads,
                },
            put_down_at,
            ended_at,
            at,
            days,
            rating,
            passages,
            notes,
            months,
        } = r;
        ReadSummaryDto {
            reading: ReadingDto::new(reading, progress),
            read_number,
            of_reads,
            put_down_at,
            ended_at,
            at,
            days,
            rating: rating.map(Into::into),
            passages,
            notes,
            months,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryReadDto {
    pub book: ShelfBookDto,
    pub read: ReadSummaryDto,
}

impl From<bookmole::HistoryRead> for HistoryReadDto {
    fn from(r: bookmole::HistoryRead) -> Self {
        HistoryReadDto {
            book: r.book.clone().into(),
            // The rest of the record crosses through `ReadSummaryDto`, which destructures it.
            read: r.into(),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceNameDto {
    pub key: String,
    pub label: String,
}

impl From<bookmole::SourceName> for SourceNameDto {
    fn from(s: bookmole::SourceName) -> Self {
        let bookmole::SourceName { key, label } = s;
        SourceNameDto { key, label }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DayRunDto {
    pub days: i64,
    pub first: String,
    pub last: String,
}

/// Headline figures for a span. No current run: only ended runs are reported, so nothing counts up.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryFiguresDto {
    pub books_finished: i64,
    pub reading_now: i64,
    pub put_down: i64,
    /// `null` when nothing measured pages in the span; not zero.
    #[serde(default)]
    pub pages: Option<i64>,
    /// Days of the span so far; the per-day denominator.
    pub elapsed_days: i64,
    #[serde(default)]
    pub pages_per_day: Option<f64>,
    /// `null` when nothing measured minutes.
    #[serde(default)]
    pub minutes: Option<i64>,
    pub minutes_from: Vec<SourceNameDto>,
    pub passages: i64,
    #[serde(default)]
    pub passages_per_finished_book: Option<f64>,
    pub notes: i64,
    pub reviews: i64,
    pub reflections: i64,
    #[serde(default)]
    pub longest_run: Option<DayRunDto>,
}

impl From<bookmole::HistoryFigures> for HistoryFiguresDto {
    fn from(f: bookmole::HistoryFigures) -> Self {
        let bookmole::HistoryFigures {
            books_finished,
            reading_now,
            put_down,
            pages,
            elapsed_days,
            pages_per_day,
            minutes,
            minutes_from,
            passages,
            passages_per_finished_book,
            notes,
            reviews,
            reflections,
            longest_run,
        } = f;
        HistoryFiguresDto {
            books_finished,
            reading_now,
            put_down,
            pages,
            elapsed_days,
            pages_per_day,
            minutes,
            minutes_from: map(minutes_from),
            passages,
            passages_per_finished_book,
            notes,
            reviews,
            reflections,
            longest_run: longest_run.map(|bookmole::DayRun { days, first, last }| DayRunDto {
                days,
                first,
                last,
            }),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryRecordDto {
    pub read: HistoryReadDto,
    #[serde(default)]
    pub pages: Option<i64>,
    /// Pages over days; a same-day read counts one day.
    #[serde(default)]
    pub pages_per_day: Option<f64>,
    pub marks: i64,
    pub tied_with: Vec<HistoryReadDto>,
}

impl From<bookmole::HistoryRecord> for HistoryRecordDto {
    fn from(r: bookmole::HistoryRecord) -> Self {
        let bookmole::HistoryRecord {
            read,
            pages,
            pages_per_day,
            marks,
            tied_with,
        } = r;
        HistoryRecordDto {
            read: read.into(),
            pages,
            pages_per_day,
            marks,
            tied_with: map(tied_with),
        }
    }
}

/// Records over the reads finished in the span; every tie goes to the most recent finish.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryRecordsDto {
    #[serde(default)]
    pub fastest: Option<HistoryRecordDto>,
    #[serde(default)]
    pub longest: Option<HistoryRecordDto>,
    #[serde(default)]
    pub most_marked: Option<HistoryRecordDto>,
    /// Ratings compare as a fraction of their own scale.
    #[serde(default)]
    pub best_rated: Option<HistoryRecordDto>,
}

impl From<bookmole::HistoryRecords> for HistoryRecordsDto {
    fn from(r: bookmole::HistoryRecords) -> Self {
        let bookmole::HistoryRecords {
            fastest,
            longest,
            most_marked,
            best_rated,
        } = r;
        HistoryRecordsDto {
            fastest: fastest.map(Into::into),
            longest: longest.map(Into::into),
            most_marked: most_marked.map(Into::into),
            best_rated: best_rated.map(Into::into),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryMetricDto {
    Pages,
    Minutes,
    BooksFinished,
    Passages,
    Notes,
}

impl From<HistoryMetricDto> for bookmole::HistoryMetric {
    fn from(m: HistoryMetricDto) -> Self {
        use bookmole::HistoryMetric as M;
        match m {
            HistoryMetricDto::Pages => M::Pages,
            HistoryMetricDto::Minutes => M::Minutes,
            HistoryMetricDto::BooksFinished => M::BooksFinished,
            HistoryMetricDto::Passages => M::Passages,
            HistoryMetricDto::Notes => M::Notes,
        }
    }
}

/// The bucket a chart groups by. Weeks start on Monday.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryGroupDto {
    Day,
    Week,
    Month,
}

impl From<HistoryGroupDto> for bookmole::HistoryGroup {
    fn from(g: HistoryGroupDto) -> Self {
        use bookmole::HistoryGroup as G;
        match g {
            HistoryGroupDto::Day => G::Day,
            HistoryGroupDto::Week => G::Week,
            HistoryGroupDto::Month => G::Month,
        }
    }
}

/// How a bucket is split; `device` splits by the log's claimant, not a finer device identity.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistorySplitDto {
    #[serde(rename = "none")]
    Unsplit,
    Book,
    Device,
}

impl From<HistorySplitDto> for bookmole::HistorySplit {
    fn from(s: HistorySplitDto) -> Self {
        use bookmole::HistorySplit as S;
        match s {
            HistorySplitDto::Unsplit => S::Unsplit,
            HistorySplitDto::Book => S::Book,
            HistorySplitDto::Device => S::Device,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryCompareDto {
    #[serde(rename = "none")]
    Nothing,
    /// The same bucket a year earlier (52 weeks for a week).
    LastYear,
    Average,
}

impl From<HistoryCompareDto> for bookmole::HistoryCompare {
    fn from(c: HistoryCompareDto) -> Self {
        use bookmole::HistoryCompare as C;
        match c {
            HistoryCompareDto::Nothing => C::Nothing,
            HistoryCompareDto::LastYear => C::LastYear,
            HistoryCompareDto::Average => C::Average,
        }
    }
}

/// One part of a split bucket; `key` is a book id (or `none`) or a claimant.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesPartDto {
    pub key: String,
    pub label: String,
    pub value: i64,
}

/// One bucket of a chart. Days are `YYYY-MM-DD`, UTC.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeriesBucketDto {
    /// The calendar bucket's own first day (a Monday, a 1st).
    pub period: String,
    /// First and last day counted: the bucket clipped to the span and to today; buckets partition
    /// the span.
    pub start: String,
    pub end: String,
    pub value: i64,
    /// Pages/minutes: `false` means nothing measured; draw an absence, not a zero. Always `true`
    /// for counted metrics.
    pub known: bool,
    /// Largest first; empty when unsplit; sums to `value`.
    pub parts: Vec<SeriesPartDto>,
    #[serde(default)]
    pub compare: Option<f64>,
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistorySeriesDto {
    pub buckets: Vec<SeriesBucketDto>,
    pub total: i64,
    pub known: bool,
    #[serde(default)]
    pub average: Option<f64>,
    /// Index into `buckets` of the largest (earliest of equals); `null` when every bucket is zero.
    #[serde(default)]
    pub busiest: Option<i64>,
    /// `last_year` only: the comparison summed, last year to date.
    #[serde(default)]
    pub compare_total: Option<i64>,
    #[serde(default)]
    pub compare_change: Option<f64>,
}

impl From<bookmole::HistorySeries> for HistorySeriesDto {
    fn from(s: bookmole::HistorySeries) -> Self {
        let bookmole::HistorySeries {
            buckets,
            total,
            known,
            average,
            busiest,
            compare_total,
            compare_change,
        } = s;
        HistorySeriesDto {
            buckets: buckets
                .into_iter()
                .map(|b| {
                    let bookmole::SeriesBucket {
                        period,
                        start,
                        end,
                        value,
                        known,
                        parts,
                        compare,
                    } = b;
                    SeriesBucketDto {
                        period,
                        start,
                        end,
                        value,
                        known,
                        parts: parts
                            .into_iter()
                            .map(|p| {
                                let bookmole::SeriesPart { key, label, value } = p;
                                SeriesPartDto { key, label, value }
                            })
                            .collect(),
                        compare,
                    }
                })
                .collect(),
            total,
            known,
            average,
            busiest: busiest.map(|i| i as i64),
            compare_total,
            compare_change,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeptRowDto {
    pub book: ShelfBookDto,
    pub passages: i64,
    pub notes: i64,
}

impl From<bookmole::KeptRow> for KeptRowDto {
    fn from(k: bookmole::KeptRow) -> Self {
        let bookmole::KeptRow {
            book,
            passages,
            notes,
        } = k;
        KeptRowDto {
            book: book.into(),
            passages,
            notes,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedCsvDto {
    pub path: String,
    /// Data rows, header excluded.
    pub rows: i64,
}

impl From<bookmole::SavedCsv> for SavedCsvDto {
    fn from(s: bookmole::SavedCsv) -> Self {
        let bookmole::SavedCsv { path, rows } = s;
        SavedCsvDto {
            path: path_str(&path),
            rows,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LibraryRowDto {
    pub book: ShelfBookDto,
    /// 0-based position in the engine's Title order (leading article dropped, `NOCASE`); sort by this.
    pub title_order: i64,
    /// 0-based position in the engine's Author order (surname, then whole name; authorless last).
    pub author_order: i64,
    /// The current read (open if any, else the most recent); `null` for a book never started.
    #[serde(default)]
    pub latest: Option<ReadSummaryDto>,
    pub passages: i64,
    pub notes: i64,
}

/// The status chips; they partition `all`.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryCountsDto {
    pub all: i64,
    pub reading: i64,
    pub read: i64,
    pub put_down: i64,
    /// A latest read in a status this build does not model.
    pub other: i64,
    pub no_reading: i64,
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LibraryTableDto {
    pub rows: Vec<LibraryRowDto>,
    pub counts: LibraryCountsDto,
    pub total_pages: i64,
}

impl From<bookmole::LibraryTable> for LibraryTableDto {
    fn from(t: bookmole::LibraryTable) -> Self {
        let bookmole::LibraryTable {
            rows,
            counts,
            total_pages,
        } = t;
        let bookmole::LibraryCounts {
            all,
            reading,
            read,
            put_down,
            other,
            no_reading,
        } = counts;
        LibraryTableDto {
            rows: rows
                .into_iter()
                .map(|r| {
                    let bookmole::LibraryRow {
                        book,
                        title_order,
                        author_order,
                        latest,
                        passages,
                        notes,
                    } = r;
                    LibraryRowDto {
                        book: book.into(),
                        title_order,
                        author_order,
                        latest: latest.map(Into::into),
                        passages,
                        notes,
                    }
                })
                .collect(),
            counts: LibraryCountsDto {
                all,
                reading,
                read,
                put_down,
                other,
                no_reading,
            },
            total_pages,
        }
    }
}

/// A keyset cursor into a note list: the last row seen, by `latest_part_at DESC, id DESC`.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteCursorDto {
    pub at: i64,
    pub id: i64,
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteBookDto {
    pub book: BookFaceDto,
    pub notes: i64,
}

/// One mark of a read, internally tagged on `kind`. `at` is unix seconds.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReadMarkDto {
    Note {
        at: i64,
        row: Box<NoteRowDto>,
    },
    /// `highlight.text` is the reader's private passage.
    Passage {
        at: i64,
        highlight: Box<HighlightDto>,
    },
}

impl From<bookmole::ReadMark> for ReadMarkDto {
    fn from(m: bookmole::ReadMark) -> Self {
        match m {
            bookmole::ReadMark::Note { at, row } => ReadMarkDto::Note {
                at,
                row: Box::new((*row).into()),
            },
            bookmole::ReadMark::Passage { at, highlight } => ReadMarkDto::Passage {
                at,
                highlight: Box::new((*highlight).into()),
            },
        }
    }
}

/// Maps an engine enum to its snake_case wire twin. The ts-rs export attribute is written at
/// each use: the type-count check greps its literal text, so do not spell it here.
macro_rules! wire_enum {
    ($(#[$m:meta])* $dto:ident <=> $eng:path { $($(#[$vm:meta])* $var:ident),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $dto { $($(#[$vm])* $var),+ }

        impl From<$dto> for $eng {
            fn from(d: $dto) -> Self {
                match d { $($dto::$var => <$eng>::$var),+ }
            }
        }
        impl From<$eng> for $dto {
            fn from(e: $eng) -> Self {
                match e { $(<$eng>::$var => $dto::$var),+ }
            }
        }
    };
}

wire_enum! {
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    #[derive(Default)]
    ListSortDto <=> bookmole::ListSort { Name, #[default] RecentlyChanged }
}

wire_enum! {
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    #[derive(Default)]
    EntryShowDto <=> bookmole::EntryShow { #[default] All, InLibrary, NotInLibrary }
}

wire_enum! {
    /// A view over a list's entries; none rewrites `position`.
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    #[derive(Default)]
    EntrySortDto <=> bookmole::EntrySort { #[default] Yours, Published, Title }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListDto {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    /// `"user"`, or `"goodreads"` for a kept shelf.
    pub source: String,
    pub book_count: i64,
    pub not_in_library: i64,
    /// Entries whose book is in the library, counted by the same rule as `not_in_library`.
    pub in_library_count: i64,
    /// Enough books have a year for a Timeline to be worth drawing.
    pub timeline_ready: bool,
    pub updated_at: i64,
}

impl ListDto {
    pub(crate) fn new(
        l: bookmole::BookList,
        book_count: i64,
        not_in_library: i64,
        in_library_count: i64,
        timeline_ready: bool,
    ) -> Self {
        let bookmole::BookList {
            id,
            name,
            description,
            source,
            source_ref: _,
            created_at: _,
            updated_at,
        } = l;
        ListDto {
            id,
            name,
            description,
            source,
            book_count,
            not_in_library,
            in_library_count,
            timeline_ready,
            updated_at,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListSummaryDto {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub source: String,
    pub book_count: i64,
    pub not_in_library: i64,
    /// Entries whose book is in the library, counted in the query that counts `not_in_library`.
    pub in_library_count: i64,
    pub updated_at: i64,
    pub preview: Vec<ShelfBookDto>,
}

impl From<bookmole::ListSummary> for ListSummaryDto {
    fn from(s: bookmole::ListSummary) -> Self {
        let bookmole::ListSummary {
            list,
            book_count,
            not_in_library,
            in_library,
            preview,
        } = s;
        let bookmole::BookList {
            id,
            name,
            description,
            source,
            source_ref: _,
            created_at: _,
            updated_at,
        } = list;
        ListSummaryDto {
            id,
            name,
            description,
            source,
            book_count,
            not_in_library,
            in_library_count: in_library,
            updated_at,
            preview: preview.into_iter().map(Into::into).collect(),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListEntryDto {
    pub book: ShelfBookDto,
    /// 0-based within the list, whatever order the entry was read in.
    pub position: i64,
    #[serde(default)]
    pub note: Option<String>,
    /// The year the Timeline places the book at: first publication, else the edition's.
    #[serde(default)]
    pub year: Option<i64>,
    /// `year` is an edition's year because the first publication is unknown.
    pub year_is_edition: bool,
    /// The book's own `publish_year` (an edition's), for display.
    #[serde(default)]
    pub publish_year: Option<i64>,
    pub in_library: bool,
    /// `AddSearchResultToList` only: whether putting the book on the list brought it back from
    /// Recently deleted. Every other answer, and older builds, leave it `null`.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub restored_from_recently_deleted: Option<bool>,
}

impl From<bookmole::ListEntry> for ListEntryDto {
    fn from(e: bookmole::ListEntry) -> Self {
        let bookmole::ListEntry {
            book,
            position,
            note,
            added_at: _,
            year,
            year_is_edition,
            in_library,
        } = e;
        let publish_year = book.publish_year;
        ListEntryDto {
            book: book.into(),
            position,
            note,
            year,
            year_is_edition,
            publish_year,
            in_library,
            restored_from_recently_deleted: None,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListMembershipDto {
    pub list_id: i64,
    pub name: String,
    /// 1-based.
    pub position: i64,
    pub list_size: i64,
    #[serde(default)]
    pub note: Option<String>,
}

impl From<bookmole::ListMembership> for ListMembershipDto {
    fn from(m: bookmole::ListMembership) -> Self {
        let bookmole::ListMembership {
            list_id,
            name,
            position,
            list_size,
            note,
        } = m;
        ListMembershipDto {
            list_id,
            name,
            position,
            list_size,
            note,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListTimelineDto {
    pub dated: Vec<ListEntryDto>,
    /// Books without a year, in the list's own order; they go last.
    pub undated: Vec<ListEntryDto>,
    pub ready: bool,
}

impl From<bookmole::ListTimeline> for ListTimelineDto {
    fn from(t: bookmole::ListTimeline) -> Self {
        let bookmole::ListTimeline {
            dated,
            undated,
            ready,
        } = t;
        ListTimelineDto {
            dated: dated.into_iter().map(Into::into).collect(),
            undated: undated.into_iter().map(Into::into).collect(),
            ready,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShelfSuggestionDto {
    pub source: String,
    pub tag: String,
    /// The shelf as the reader wrote it, else the tag.
    pub name: String,
    pub book_count: i64,
    pub preview: Vec<ShelfBookDto>,
}

impl From<bookmole::ShelfSuggestion> for ShelfSuggestionDto {
    fn from(s: bookmole::ShelfSuggestion) -> Self {
        let bookmole::ShelfSuggestion {
            source,
            tag,
            name,
            book_count,
            preview,
        } = s;
        ShelfSuggestionDto {
            source,
            tag,
            name,
            book_count,
            preview: preview.into_iter().map(Into::into).collect(),
        }
    }
}

wire_enum! {
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    PlaceKindDto <=> bookmole::PlaceKind { Calibre, Reader, Path, Store, AppleBooks }
}

wire_enum! {
    /// How we know about a copy. The API only ever writes `user`.
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    LearnedFromDto <=> bookmole::LearnedFrom {
        Calibre, Koreader, FileImport, AppleBooks, Kindle, User, Migration
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyPlaceDto {
    pub copy_id: i64,
    pub kind: PlaceKindDto,
    pub reference: String,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub last_hash: Option<String>,
    #[serde(default)]
    pub last_seen_at: Option<i64>,
    #[serde(default)]
    pub last_mtime: Option<i64>,
    #[serde(default)]
    pub missing_since: Option<i64>,
    /// A `reader` place's paired device name; absent when the device is not known.
    #[serde(default)]
    pub device_name: Option<String>,
}

impl From<bookmole::CopyPlace> for CopyPlaceDto {
    fn from(p: bookmole::CopyPlace) -> Self {
        let bookmole::CopyPlace {
            copy_id,
            kind,
            reference,
            detail,
            last_hash,
            last_seen_at,
            last_mtime,
            missing_since,
        } = p;
        CopyPlaceDto {
            copy_id,
            kind: kind.into(),
            reference,
            detail,
            last_hash,
            last_seen_at,
            last_mtime,
            missing_since,
            device_name: None,
        }
    }
}

/// One copy of a book. Only the user changes `have_now`.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyDto {
    pub id: i64,
    pub book_id: i64,
    /// Absent is "not said".
    #[serde(default)]
    pub form: Option<CopyFormDto>,
    pub tenure: TenureDto,
    /// `true`, `false` (you no longer have it) or absent (not said).
    #[serde(default)]
    pub have_now: Option<bool>,
    #[serde(default)]
    pub from_whom: Option<String>,
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub location: Option<String>,
    #[serde(default)]
    pub started_at: Option<i64>,
    #[serde(default)]
    pub due_at: Option<i64>,
    #[serde(default)]
    pub ended_at: Option<i64>,
    #[serde(default)]
    pub lent_to: Option<String>,
    pub unreadable: bool,
    #[serde(default)]
    pub note: Option<String>,
    pub learned_from: LearnedFromDto,
    pub created_at: i64,
    pub updated_at: i64,
    pub places: Vec<CopyPlaceDto>,
    /// The file's lowercased format (`epub`, `pdf`, ...); absent for a reader-only or app copy.
    #[serde(default)]
    pub format: Option<String>,
    /// Whether *Keep a copy here* works on this copy; show the action only where true.
    pub can_keep_here: bool,
}

impl CopyDto {
    pub fn from_parts(c: bookmole::Copy, facts: bookmole::CopyFacts) -> Self {
        let bookmole::Copy {
            id,
            book_id,
            form,
            tenure,
            have_now,
            from_whom,
            app,
            location,
            started_at,
            due_at,
            ended_at,
            lent_to,
            unreadable,
            note,
            learned_from,
            created_at,
            updated_at,
            places: copy_places,
        } = c;
        let bookmole::CopyFacts {
            format,
            can_keep_here,
            reader_devices,
        } = facts;
        let mut places: Vec<CopyPlaceDto> = copy_places.iter().cloned().map(Into::into).collect();
        for (place, dto) in copy_places.iter().zip(places.iter_mut()) {
            dto.device_name = reader_devices
                .iter()
                .find(|(r, _)| place.kind == bookmole::PlaceKind::Reader && *r == place.reference)
                .map(|(_, n)| n.clone());
        }
        CopyDto {
            id,
            book_id,
            form: form.map(Into::into),
            tenure: tenure.into(),
            have_now,
            from_whom,
            app,
            location,
            started_at,
            due_at,
            ended_at,
            lent_to,
            unreadable,
            note,
            learned_from: learned_from.into(),
            created_at,
            updated_at,
            places,
            format,
            can_keep_here,
        }
    }
}

/// A [`wire_enum!`] over an engine enum that reads a newer build's word as `Unknown`: on the wire
/// the word is a plain string either way, and a word this build does not name is `Other`, kept as
/// sent.
macro_rules! open_wire_enum {
    ($(#[$m:meta])* $dto:ident <=> $eng:ident { $($var:ident),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $dto {
            $($var,)+
            /// A word this build does not know, as it was stored.
            #[serde(untagged)]
            Other(String),
        }

        impl From<$dto> for $eng {
            fn from(d: $dto) -> Self {
                match d {
                    $($dto::$var => $eng::$var,)+
                    $dto::Other(word) => $eng::from_stored(&word),
                }
            }
        }
        impl From<$eng> for $dto {
            fn from(e: $eng) -> Self {
                match e {
                    $($eng::$var => $dto::$var,)+
                    $eng::Unknown(word) => $dto::Other(word),
                }
            }
        }
    };
}

open_wire_enum! {
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    HighlightOriginDto <=> HighlightOrigin {
        Koreader, Preview, AppleBooks, Kindle, KindleApp, Zotero, User
    }
}

wire_enum! {
    /// What kind of mark a highlight is: marked words, a note pinned to a place, or words typed
    /// onto the page.
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    HighlightMarkDto <=> bookmole::HighlightMark {
        Highlight, Underline, Strikeout, Note, Text
    }
}

open_wire_enum! {
    /// The unit a highlight's stored position is in (never converted).
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    PosKindDto <=> PosKind {
        KoreaderXpointer, KindleLocation, EpubCfi, PdfRect, KoreaderPage
    }
}

open_wire_enum! {
    /// What a copy is. A word this build does not know is read as `other` and written back only
    /// as it was stored.
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    CopyFormDto <=> CopyForm { File, Print, App }
}

open_wire_enum! {
    /// How a copy is held. A word this build does not know is read as `other` and written back
    /// only as it was stored.
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    TenureDto <=> Tenure { Own, Borrowed, Rented, Subscription, Unrecorded }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighlightOriginFactDto {
    pub highlight_id: i64,
    pub origin: HighlightOriginDto,
    /// The copy it was made in; absent is history with no copy.
    #[serde(default)]
    pub copy_id: Option<i64>,
    #[serde(default)]
    pub device_name: Option<String>,
    /// The copy has a `path`, `store`, `calibre` or `apple_books` place.
    pub on_this_computer: bool,
    #[serde(default)]
    pub pos_kind: Option<PosKindDto>,
    /// The highlight is real but its words could not be extracted.
    pub text_unavailable: bool,
}

impl From<bookmole::HighlightOriginFact> for HighlightOriginFactDto {
    fn from(f: bookmole::HighlightOriginFact) -> Self {
        let bookmole::HighlightOriginFact {
            highlight_id,
            origin,
            copy_id,
            device_name,
            on_this_computer,
            pos_kind,
            text_unavailable,
        } = f;
        HighlightOriginFactDto {
            highlight_id,
            origin: origin.into(),
            copy_id,
            device_name,
            on_this_computer,
            pos_kind: pos_kind.map(Into::into),
            text_unavailable,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookStandingDto {
    pub in_library: bool,
    pub touched: bool,
    /// A finished reading and no copy at all: the book page asks how it was read.
    pub read_without_copy: bool,
}

impl From<bookmole::BookStanding> for BookStandingDto {
    fn from(s: bookmole::BookStanding) -> Self {
        let bookmole::BookStanding {
            in_library,
            touched,
            read_without_copy,
        } = s;
        BookStandingDto {
            in_library,
            touched,
            read_without_copy,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[expect(clippy::struct_excessive_bools)]
pub struct LibraryCopyRowDto {
    pub book_id: i64,
    /// A copy whose `have_now` is not false.
    pub have_now: bool,
    /// Has copies and every one is `have_now = false`.
    pub had: bool,
    /// A borrowed, rented or subscription copy still had.
    pub borrowed: bool,
    /// Any copy of unrecorded tenure.
    pub copy_not_recorded: bool,
    /// The tenure to mark the row with (first copy still had, else the oldest).
    pub tenure: TenureDto,
}

/// The Library filters' counts. They overlap, so they do not sum.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryCopyCountsDto {
    pub have_now: i64,
    pub had: i64,
    pub borrowed: i64,
    pub copy_not_recorded: i64,
}

/// A row per in-library book that has copies (no row means no copies), and the counts.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryCopiesDto {
    pub rows: Vec<LibraryCopyRowDto>,
    pub counts: LibraryCopyCountsDto,
}

impl From<bookmole::LibraryCopies> for LibraryCopiesDto {
    fn from(l: bookmole::LibraryCopies) -> Self {
        let bookmole::LibraryCopies { rows, counts } = l;
        let bookmole::LibraryCopyCounts {
            have_now,
            had,
            borrowed,
            copy_not_recorded,
        } = counts;
        LibraryCopiesDto {
            rows: rows
                .into_iter()
                .map(|r| {
                    let bookmole::CopyStanding {
                        book_id,
                        have_now,
                        had,
                        borrowed,
                        copy_not_recorded,
                        tenure,
                    } = r;
                    LibraryCopyRowDto {
                        book_id,
                        have_now,
                        had,
                        borrowed,
                        copy_not_recorded,
                        tenure: tenure.into(),
                    }
                })
                .collect(),
            counts: LibraryCopyCountsDto {
                have_now,
                had,
                borrowed,
                copy_not_recorded,
            },
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighlightImportDto {
    pub inserted: usize,
    pub updated: usize,
    pub unchanged: usize,
    /// Rows removed because the source dropped them; always 0 for the Kindle.
    pub removed: usize,
    pub unparsed: usize,
    pub diagnostics: Vec<DiagnosticDto>,
}

impl From<bookmole::HighlightImportSummary> for HighlightImportDto {
    fn from(s: bookmole::HighlightImportSummary) -> Self {
        let bookmole::HighlightImportSummary {
            inserted,
            updated,
            unchanged,
            removed,
            unparsed,
            diagnostics,
        } = s;
        HighlightImportDto {
            inserted,
            updated,
            unchanged,
            removed,
            unparsed,
            diagnostics: map_vec(diagnostics),
        }
    }
}

fn map_vec<T, U: From<T>>(items: Vec<T>) -> Vec<U> {
    items.into_iter().map(U::from).collect()
}

wire_enum! {
    /// What a Preview rescan of one PDF did: `unchanged` (mtime matches, not read), `reimported`, or
    /// `missing` (file gone; the place is marked, the copy untouched).
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    RescanOutcomeDto <=> bookmole::preview::RescanOutcome { Unchanged, Reimported, Missing }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewPlaceDto {
    pub copy_id: i64,
    pub path: String,
    pub outcome: RescanOutcomeDto,
    /// All zero unless `outcome` is `reimported`.
    pub summary: HighlightImportDto,
}

impl From<bookmole::PreviewPlaceRescan> for PreviewPlaceDto {
    fn from(p: bookmole::PreviewPlaceRescan) -> Self {
        let bookmole::PreviewPlaceRescan {
            copy_id,
            path,
            outcome,
            summary,
        } = p;
        PreviewPlaceDto {
            copy_id,
            path: path_str(&path),
            outcome: outcome.into(),
            summary: summary.into(),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewImportDto {
    pub places: Vec<PreviewPlaceDto>,
    /// The places' counts summed; its `diagnostics` is empty (each stays on
    /// its place).
    pub totals: HighlightImportDto,
}

impl From<bookmole::PreviewBookImport> for PreviewImportDto {
    fn from(i: bookmole::PreviewBookImport) -> Self {
        let bookmole::PreviewBookImport { places, totals } = i;
        PreviewImportDto {
            places: map_vec(places),
            totals: totals.into(),
        }
    }
}

/// Which rung matched an Apple Books asset to a book; tagged on `rung`, only `file` carries more.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "rung", rename_all = "snake_case")]
pub enum AppleBooksMatchDto {
    /// Imported before: its `apple_books` place.
    Place,
    File {
        file_match: FileMatchDto,
    },
    StoreId,
    /// Title and author, auto-match band.
    Title,
}

impl From<bookmole::AssetMatch> for AppleBooksMatchDto {
    fn from(m: bookmole::AssetMatch) -> Self {
        use bookmole::AssetMatch as M;
        match m {
            M::Place => AppleBooksMatchDto::Place,
            M::File(f) => AppleBooksMatchDto::File {
                file_match: f.into(),
            },
            M::StoreId => AppleBooksMatchDto::StoreId,
            M::Title => AppleBooksMatchDto::Title,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AppleBooksOutcomeDto {
    Matched {
        book_id: i64,
        by: AppleBooksMatchDto,
    },
    /// Nothing matched or came close, and it had highlights: a book was made.
    Created {
        book_id: i64,
    },
    WouldCreate,
    /// Nothing matched outright and nothing was written. The candidates are
    /// the decision (`LinkAppleBooksAsset`); empty when the asset has no
    /// title to make a book from.
    Unmatched {
        candidates: Vec<MatchCandidateDto>,
    },
}

impl From<bookmole::AssetOutcome> for AppleBooksOutcomeDto {
    fn from(o: bookmole::AssetOutcome) -> Self {
        use bookmole::AssetOutcome as O;
        match o {
            O::Matched { book_id, by } => AppleBooksOutcomeDto::Matched {
                book_id,
                by: by.into(),
            },
            O::Created { book_id } => AppleBooksOutcomeDto::Created { book_id },
            O::WouldCreate => AppleBooksOutcomeDto::WouldCreate,
            O::Unmatched { candidates } => AppleBooksOutcomeDto::Unmatched {
                candidates: map_vec(candidates),
            },
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppleBooksBookDto {
    /// `ZASSETID`; what `LinkAppleBooksAsset` takes.
    pub asset_id: String,
    #[serde(default)]
    pub title: Option<String>,
    pub authors: Vec<String>,
    pub store_bought: bool,
    pub outcome: AppleBooksOutcomeDto,
    #[serde(default)]
    pub copy_id: Option<i64>,
    pub highlights_in_source: usize,
    pub deleted_in_source: usize,
    /// All zero but `unparsed` on a dry run.
    pub summary: HighlightImportDto,
}

impl From<bookmole::AppleBooksBook> for AppleBooksBookDto {
    fn from(b: bookmole::AppleBooksBook) -> Self {
        let bookmole::AppleBooksBook {
            asset_id,
            title,
            authors,
            store_bought,
            outcome,
            copy_id,
            highlights_in_source,
            deleted_in_source,
            summary,
        } = b;
        AppleBooksBookDto {
            asset_id,
            title,
            authors,
            store_bought,
            outcome: outcome.into(),
            copy_id,
            highlights_in_source,
            deleted_in_source,
            summary: summary.into(),
        }
    }
}

/// One pass over Apple Books. The counts are facts about this pass, not a
/// standing number of anything waiting.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppleBooksReportDto {
    pub dry_run: bool,
    #[serde(default)]
    pub annotation_db: Option<String>,
    #[serde(default)]
    pub library_db: Option<String>,
    pub books: Vec<AppleBooksBookDto>,
    /// Every book's counts summed (plus annotations no asset could take); its
    /// `diagnostics` is empty.
    pub totals: HighlightImportDto,
    pub assets_in_library: usize,
    /// Assets with nothing to import that matched no book: counted, not listed.
    pub assets_skipped: usize,
    pub not_highlights: usize,
    pub orphaned: usize,
    /// About the databases themselves (`apple_books_absent`,
    /// `apple_books_permission_denied`, ...).
    pub diagnostics: Vec<DiagnosticDto>,
}

impl From<bookmole::AppleBooksReport> for AppleBooksReportDto {
    fn from(r: bookmole::AppleBooksReport) -> Self {
        let bookmole::AppleBooksReport {
            dry_run,
            annotation_db,
            library_db,
            books,
            totals,
            assets_in_library,
            assets_skipped,
            not_highlights,
            orphaned,
            diagnostics,
        } = r;
        AppleBooksReportDto {
            dry_run,
            annotation_db: opt_path(&annotation_db),
            library_db: opt_path(&library_db),
            books: map_vec(books),
            totals: totals.into(),
            assets_in_library,
            assets_skipped,
            not_highlights,
            orphaned,
            diagnostics: map_vec(diagnostics),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindleClippingsBookDto {
    pub title_line: String,
    pub book_id: i64,
    #[serde(default)]
    pub copy_id: Option<i64>,
    pub inserted: usize,
    pub updated: usize,
    pub unchanged: usize,
}

impl From<bookmole::kindle_clippings::KindleClippingsBook> for KindleClippingsBookDto {
    fn from(b: bookmole::kindle_clippings::KindleClippingsBook) -> Self {
        let bookmole::kindle_clippings::KindleClippingsBook {
            title_line,
            book_id,
            copy_id,
            inserted,
            updated,
            unchanged,
        } = b;
        KindleClippingsBookDto {
            title_line,
            book_id,
            copy_id,
            inserted,
            updated,
            unchanged,
        }
    }
}

/// A clippings title no book matched in this import; nothing was written.
/// `AttachKindleTitle` with this `title_line` resolves it.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnmatchedKindleTitleDto {
    pub title_line: String,
    pub title: String,
    pub authors: Vec<String>,
    /// Highlights and notes it holds (bookmarks excluded).
    pub entries: usize,
    /// The matcher's ambiguous band, best first; possibly empty.
    pub candidates: Vec<MatchCandidateDto>,
}

impl From<bookmole::kindle_clippings::UnmatchedKindleTitle> for UnmatchedKindleTitleDto {
    fn from(u: bookmole::kindle_clippings::UnmatchedKindleTitle) -> Self {
        let bookmole::kindle_clippings::UnmatchedKindleTitle {
            title_line,
            title,
            authors,
            entries,
            candidates,
        } = u;
        UnmatchedKindleTitleDto {
            title_line,
            title,
            authors,
            entries,
            candidates: map_vec(candidates),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KindleClippingsReportDto {
    /// The file read; `AttachKindleTitle` takes it back for an unmatched title.
    pub path: String,
    pub dry_run: bool,
    pub books: Vec<KindleClippingsBookDto>,
    pub unmatched: Vec<UnmatchedKindleTitleDto>,
    /// Bookmarks seen (skipped by design).
    pub bookmarks: usize,
    /// Totals over `books`, `unparsed`, and every diagnostic. `removed` is 0.
    pub summary: HighlightImportDto,
}

impl KindleClippingsReportDto {
    pub fn new(path: &Path, r: bookmole::kindle_clippings::KindleClippingsReport) -> Self {
        let bookmole::kindle_clippings::KindleClippingsReport {
            dry_run,
            books,
            unmatched,
            bookmarks,
            summary,
        } = r;
        KindleClippingsReportDto {
            path: path_str(path),
            dry_run,
            books: map_vec(books),
            unmatched: map_vec(unmatched),
            bookmarks,
            summary: summary.into(),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KindleNotebookReportDto {
    pub dry_run: bool,
    #[serde(default)]
    pub title: Option<String>,
    pub authors: Vec<String>,
    /// The book written to; absent when nothing matched (nothing imported).
    #[serde(default)]
    pub book_id: Option<i64>,
    #[serde(default)]
    pub copy_id: Option<i64>,
    /// Rows the file holds (bookmarks excluded), written or not.
    pub entries: usize,
    pub bookmarks: usize,
    /// The matcher's ambiguous band when no book matched; else empty.
    pub candidates: Vec<MatchCandidateDto>,
    /// `removed` is always 0: an export is not a sync.
    pub summary: HighlightImportDto,
}

impl From<bookmole::kindle_notebook::KindleNotebookReport> for KindleNotebookReportDto {
    fn from(r: bookmole::kindle_notebook::KindleNotebookReport) -> Self {
        let bookmole::kindle_notebook::KindleNotebookReport {
            dry_run,
            title,
            authors,
            book_id,
            copy_id,
            entries,
            bookmarks,
            candidates,
            summary,
        } = r;
        KindleNotebookReportDto {
            dry_run,
            title,
            authors,
            book_id,
            copy_id,
            entries,
            bookmarks,
            candidates: map_vec(candidates),
            summary: summary.into(),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyFileDto {
    pub copy_id: i64,
    pub kind: PlaceKindDto,
    pub reference: String,
    #[serde(default)]
    pub format: Option<String>,
    /// Absolute. Absent for a calibre place whose files were never recorded.
    #[serde(default)]
    pub path: Option<String>,
    /// For a calibre place: the library root; `""` is calibre's default library.
    #[serde(default)]
    pub calibre_library: Option<String>,
    /// A file is at `path` now. Absent when there is no path to look at.
    #[serde(default)]
    pub on_disk: Option<bool>,
    /// Bytes; absent when the file is not there.
    #[serde(default)]
    pub size: Option<i64>,
    #[serde(default)]
    pub missing_since: Option<i64>,
    #[serde(default)]
    pub last_seen_at: Option<i64>,
}

impl From<bookmole::CopyFile> for CopyFileDto {
    fn from(f: bookmole::CopyFile) -> Self {
        let bookmole::CopyFile {
            copy_id,
            kind,
            reference,
            format,
            path,
            calibre_library,
            on_disk,
            size,
            missing_since,
            last_seen_at,
        } = f;
        CopyFileDto {
            copy_id,
            kind: kind.into(),
            reference,
            format,
            path: path.map(|p| path_str(&p)),
            calibre_library,
            on_disk,
            size,
            missing_since,
            last_seen_at,
        }
    }
}

wire_enum! {
    /// Where a library's ebook files live: calibre holds them, or Bookmole's book store does.
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    FileHomeDto <=> bookmole::FileHome { Calibre, Bookmole }
}

wire_enum! {
    /// `missing` covers a folder moved away and a drive not mounted; neither means files are gone.
    /// `not_this_store` is a folder without this library's marker, such as the empty mount point of
    /// a drive that is not connected; nothing is written into it.
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    StoreStateDto <=> bookmole::StoreState {
        Ready, NotCreated, Missing, NotAFolder, ReadOnly, Unreadable, NotThisStore
    }
}

wire_enum! {
    /// Whether this device holds a file. `damaged` comes only from a verify the reader asked for;
    /// `differs` is a file at the path whose size is not the record's, which may be another
    /// program's and is never replaced; `unavailable` means the store's folder cannot be reached.
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    PresenceDto <=> bookmole::Presence {
        Present, Missing, Damaged, Differs, Unavailable, Moving, NotHere, Refused
    }
}

wire_enum! {
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    AddOutcomeDto <=> bookmole::AddOutcome { Added, AlreadyHeld, Restored }
}

/// This library's home of files on this device, and the one copy from calibre it may owe.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileHomeStateDto {
    pub home: FileHomeDto,
    /// When Bookmole became the home; the copy from calibre is owed until `calibre_copy_done_at`.
    #[serde(default)]
    pub calibre_copy_owed_since: Option<i64>,
    #[serde(default)]
    pub calibre_copy_done_at: Option<i64>,
}

impl From<bookmole::FileHomeRow> for FileHomeStateDto {
    fn from(r: bookmole::FileHomeRow) -> Self {
        let bookmole::FileHomeRow {
            home,
            root: _,
            calibre_copy_owed_since,
            calibre_copy_done_at,
            store_id: _,
        } = r;
        FileHomeStateDto {
            home: home.into(),
            calibre_copy_owed_since,
            calibre_copy_done_at,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreLocationDto {
    /// Absolute.
    pub root: String,
    /// The folder beside the vault rather than one the reader chose.
    pub is_default: bool,
    pub state: StoreStateDto,
    /// Another program syncs this folder too. Allowed: say so to the reader.
    #[serde(default)]
    pub cloud: Option<CloudFolderDto>,
    /// Only after `SetStoreLocation` with `adopt`: what the folder held against the records.
    #[serde(default)]
    pub adoption: Option<AdoptionDto>,
}

/// A folder adopted as the book store, against the records, as found before it was adopted.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdoptionDto {
    /// Recorded files at their paths with the recorded size.
    pub present: usize,
    /// Recorded files not there, or not that size.
    pub missing: usize,
    /// Files in the folder that no record names.
    pub unknown: usize,
    /// Another library had marked the folder: if it still uses it, it loses it. Files at this
    /// library's paths that differ from its records are left as they are, and this library's
    /// copies go beside them.
    pub other_library: bool,
}

impl From<bookmole::Adoption> for AdoptionDto {
    fn from(a: bookmole::Adoption) -> Self {
        let bookmole::Adoption {
            present,
            missing,
            unknown,
            other_library,
        } = a;
        AdoptionDto {
            present,
            missing,
            unknown,
            other_library,
        }
    }
}

impl From<bookmole::StoreLocation> for StoreLocationDto {
    fn from(l: bookmole::StoreLocation) -> Self {
        let bookmole::StoreLocation {
            root,
            is_default,
            state,
            cloud,
            adoption,
        } = l;
        StoreLocationDto {
            root: path_str(&root),
            is_default,
            state: state.into(),
            cloud: cloud.map(Into::into),
            adoption: adoption.map(Into::into),
        }
    }
}

wire_enum! {
    /// Why a folder is not this library's book store as it is, so taking it needs the reader's
    /// word. `marker_missing`: it is the store's folder as recorded, but its marker file is gone
    /// (deleted, or renamed by a sync program). `other_files`: it holds other files and no marker.
    /// `other_library`: its marker names another library, or this one from before its records
    /// were restored. `records_restored`: its marker names a store these records have never had;
    /// they may be restored from an older database. `marker_unreadable`: something is where the
    /// marker goes that Bookmole did not write.
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    AdoptRefusalDto <=> bookmole::AdoptRefusal {
        MarkerMissing, OtherFiles, OtherLibrary, RecordsRestored, MarkerUnreadable
    }
}

/// What `SetStoreLocation` would do with a folder, by the checks it makes, with nothing written.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreLocationCheckDto {
    /// Why the folder needs the reader's word (`adopt`) to become the store; `null` when it is
    /// taken as it is: this library's store already, or empty, when it gets the marker. For a
    /// chosen folder, `SetStoreLocation` without `adopt` is refused with `store_needs_adopting`
    /// for this reason. For the default folder it points there all the same, and the store stays
    /// `not_this_store` until it is taken.
    #[serde(default)]
    pub needs_taking: Option<AdoptRefusalDto>,
    /// What `SetStoreLocation` with `adopt` would answer as `adoption`; set exactly when
    /// `needs_taking` is.
    #[serde(default)]
    pub adoption: Option<AdoptionDto>,
}

impl From<bookmole::StoreCheck> for StoreLocationCheckDto {
    fn from(c: bookmole::StoreCheck) -> Self {
        let bookmole::StoreCheck {
            needs_taking,
            adoption,
        } = c;
        StoreLocationCheckDto {
            needs_taking: needs_taking.map(Into::into),
            adoption: adoption.map(Into::into),
        }
    }
}

/// One file in the book store.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredFileDto {
    pub id: i64,
    /// Absent once the book was removed: the file stays until the reader removes it.
    #[serde(default)]
    pub book_id: Option<i64>,
    /// The title of the book it belongs to; `null` for a book without one, a file of no book, or
    /// from a build that does not say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub book_title: Option<String>,
    pub format: String,
    pub sha256: String,
    pub size: i64,
    #[serde(default)]
    pub original_name: Option<String>,
    pub added_at: i64,
    #[serde(default)]
    pub unreferenced_since: Option<i64>,
    /// Relative to the store's folder, joined with `/`. Absent when this device does not hold it.
    #[serde(default)]
    pub rel_path: Option<String>,
    /// Absolute, under the store's folder as it is set now.
    #[serde(default)]
    pub path: Option<String>,
    pub presence: PresenceDto,
    #[serde(default)]
    pub verified_at: Option<i64>,
    #[serde(default)]
    pub damaged_at: Option<i64>,
    /// Where the book's title and authors would put the file, when that is not `rel_path`:
    /// `TidyStoredFiles` moves it there.
    #[serde(default)]
    pub planned_path: Option<String>,
}

impl From<bookmole::StoredFile> for StoredFileDto {
    fn from(f: bookmole::StoredFile) -> Self {
        let bookmole::StoredFile {
            id,
            book_id,
            book_title,
            format,
            sha256,
            size,
            original_name,
            added_at,
            unreferenced_since,
            rel_path,
            path,
            presence,
            verified_at,
            damaged_at,
            planned_path,
        } = f;
        StoredFileDto {
            id,
            book_id,
            book_title,
            format,
            sha256,
            size,
            original_name,
            added_at,
            unreferenced_since,
            rel_path,
            path: path.map(|p| path_str(&p)),
            presence: presence.into(),
            verified_at,
            damaged_at,
            planned_path,
        }
    }
}

wire_enum! {
    /// Why a book's file waits to move between devices, as the last attempt found.
    /// `over_allowance`: the library stores no more files on the server, and rows still sync.
    /// `not_entitled`: files are not sent, and fetching goes on. `not_on_server`: the device that
    /// holds the file has not sent it yet. `damaged`: what the server sent failed its check and
    /// was thrown away. `not_held`: this device lacks the bytes its record names. `try_later`: a
    /// refusal this build does not know, tried again later.
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    FileRefusalDto <=> bookmole::FileRefusal {
        NotOffered, NotEntitled, OverAllowance, LibraryFull, TooLarge, NotOnServer, Damaged,
        NotHeld, TryLater
    }
}

wire_enum! {
    /// Why no file moves between this device and the others.
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    FilesPausedDto <=> bookmole::FilesPaused { SyncOff, CalibreHome }
}

wire_enum! {
    /// `kept`: sync cannot yet promise the file can be had again (it is not on the server yet,
    /// or something written here is not sent), so the copy stays.
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    DropOutcomeDto <=> bookmole::DropOutcome { Dropped, Kept }
}

/// Where a book's file stands between this device and the others.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileTransferKindDto {
    /// Nothing waits: the file is here, or is elsewhere and was not asked for here.
    Idle,
    /// Waiting to be sent from here.
    ToSend,
    /// Asked for here and not arrived.
    ToFetch,
    /// Another run on this device is fetching it now.
    Fetching,
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileTransferDto {
    pub kind: FileTransferKindDto,
    /// What refused it last, for `to_send` and `to_fetch`.
    #[serde(default)]
    pub refused: Option<FileRefusalDto>,
    /// Chunks written so far of `chunks`, for `to_fetch` and `fetching`.
    #[serde(default)]
    pub chunks_done: Option<u64>,
    #[serde(default)]
    pub chunks: Option<u64>,
}

impl From<bookmole::FileTransfer> for FileTransferDto {
    fn from(t: bookmole::FileTransfer) -> Self {
        use bookmole::FileTransfer as T;
        let (kind, refused, progress) = match t {
            T::Idle => (FileTransferKindDto::Idle, None, None),
            T::ToSend { refused } => (FileTransferKindDto::ToSend, refused, None),
            T::ToFetch {
                chunks_done,
                chunks,
                refused,
            } => (
                FileTransferKindDto::ToFetch,
                refused,
                Some((chunks_done, chunks)),
            ),
            T::Fetching {
                chunks_done,
                chunks,
            } => (
                FileTransferKindDto::Fetching,
                None,
                Some((chunks_done, chunks)),
            ),
        };
        FileTransferDto {
            kind,
            refused: refused.map(Into::into),
            chunks_done: progress.map(|(done, _)| done),
            chunks: progress.map(|(_, all)| all),
        }
    }
}

wire_enum! {
    /// What this device knows, without asking the sync server, about letting go of its copy of a
    /// book's file. `not_carried`: sync does not carry the file, so this copy may be the only one.
    /// `no_book`: the file belongs to no book, so nothing could fetch it back. `bytes_differ`: the
    /// bytes on disk are not the record's (`damaged` or `differs`). `not_sent`: the server does
    /// not have it; this device has not sent it yet. `files_do_not_move`: no file moves between
    /// this device and the others, as `paused` says. `ask`: only the server can say;
    /// `DropStoredFileCopy` asks it and keeps the copy when the answer is no.
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    LetGoDto <=> bookmole::LetGo {
        NotCarried, NoBook, BytesDiffer, NotSent, FilesDoNotMove, Ask
    }
}

/// A book's file sync carries, with where it stands.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncedFileDto {
    /// `presence` says whether this device holds it: `not_here` is a file only other devices hold.
    pub file: StoredFileDto,
    pub transfer: FileTransferDto,
    /// Whether this device's copy may be let go, as far as is known here without the server.
    /// `null` when this device holds no copy, or from a build that does not say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub let_go: Option<LetGoDto>,
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSyncDto {
    /// Why no file moves on this device, if none does.
    #[serde(default)]
    pub paused: Option<FilesPausedDto>,
    pub files: Vec<SyncedFileDto>,
}

impl From<bookmole::FileSync> for FileSyncDto {
    fn from(s: bookmole::FileSync) -> Self {
        let bookmole::FileSync { paused, files } = s;
        FileSyncDto {
            paused: paused.map(Into::into),
            files: files
                .into_iter()
                .map(|f| SyncedFileDto {
                    file: f.file.into(),
                    transfer: f.transfer.into(),
                    let_go: f.let_go.map(Into::into),
                })
                .collect(),
        }
    }
}

/// Why the work on files stopped short: `rate_limited` when the server asked this device to wait
/// or refused in a way this build does not know (a later sync carries on), `store_unavailable`,
/// or a sync error.
fn files_failure(f: bookmole::FilesFailure) -> ApiError {
    use crate::error::ErrorCode;
    let message = f.to_string();
    match f {
        bookmole::FilesFailure::TryLater => ApiError::new(ErrorCode::RateLimited, message),
        bookmole::FilesFailure::StoreUnavailable(_) => {
            ApiError::new(ErrorCode::StoreUnavailable, message)
        }
        bookmole::FilesFailure::Sync(e) => ApiError::from(EngineError::from(e)),
        bookmole::FilesFailure::Other(_) => ApiError::new(ErrorCode::Internal, message),
    }
}

/// What one sync did with book files: whether things happened, never how many.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesOutcomeDto {
    /// Files of this device's are on the server now.
    pub sent: bool,
    /// Files asked for here arrived.
    pub fetched: bool,
    /// Sending stopped for the whole library.
    #[serde(default)]
    pub stopped: Option<FileRefusalDto>,
    /// Some file still waits to be sent or fetched; later syncs carry on.
    pub waiting: bool,
    #[serde(default)]
    pub failed: Option<ApiError>,
    /// A cover another device named was refused here and is never shown: larger than a cover
    /// may be, or not an image within the limits. Said once for each such cover. `null` from a
    /// build that does not say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub declined: Option<bool>,
}

impl From<bookmole::FilesOutcome> for FilesOutcomeDto {
    fn from(o: bookmole::FilesOutcome) -> Self {
        let bookmole::FilesOutcome {
            sent,
            fetched,
            stopped,
            waiting,
            failed,
            declined,
        } = o;
        FilesOutcomeDto {
            sent,
            fetched,
            stopped: stopped.map(Into::into),
            waiting,
            failed: failed.map(files_failure),
            declined: Some(declined),
        }
    }
}

/// What asking for a book's file did. `file` is set once the file is on this device; otherwise
/// the request is kept, later syncs carry it on, and `transfer` and `failed` say where it stands.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchedFileDto {
    #[serde(default)]
    pub file: Option<StoredFileDto>,
    pub transfer: FileTransferDto,
    #[serde(default)]
    pub failed: Option<ApiError>,
}

impl From<bookmole::FetchOutcome> for FetchedFileDto {
    fn from(o: bookmole::FetchOutcome) -> Self {
        match o {
            bookmole::FetchOutcome::Here(file) => FetchedFileDto {
                file: Some(file.into()),
                transfer: bookmole::FileTransfer::Idle.into(),
                failed: None,
            },
            bookmole::FetchOutcome::Waiting { transfer, failed } => FetchedFileDto {
                file: None,
                transfer: transfer.into(),
                failed: failed.map(files_failure),
            },
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddedStoredFileDto {
    pub outcome: AddOutcomeDto,
    pub file: StoredFileDto,
}

impl From<bookmole::AddedFile> for AddedStoredFileDto {
    fn from(a: bookmole::AddedFile) -> Self {
        let bookmole::AddedFile { outcome, file } = a;
        AddedStoredFileDto {
            outcome: outcome.into(),
            file: file.into(),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalibreCopyOutcomeDto {
    WouldCopy,
    Copied,
    AlreadyHeld,
    SourceMissing,
    /// No calibre scan recorded this book's files; a calibre import records them.
    NotRecorded,
    /// `error` says why.
    Failed,
}

/// One calibre file in the copy into the book store.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibreCopyEntryDto {
    pub book_id: i64,
    pub calibre_uuid: String,
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    /// Bytes on disk now; absent when the file is not there.
    #[serde(default)]
    pub size: Option<i64>,
    pub outcome: CalibreCopyOutcomeDto,
    #[serde(default)]
    pub error: Option<String>,
}

impl From<bookmole::CalibreCopyEntry> for CalibreCopyEntryDto {
    fn from(e: bookmole::CalibreCopyEntry) -> Self {
        let bookmole::CalibreCopyEntry {
            book_id,
            calibre_uuid,
            format,
            source,
            size,
            outcome,
        } = e;
        use bookmole::CalibreCopyOutcome as O;
        let (outcome, error) = match outcome {
            O::WouldCopy => (CalibreCopyOutcomeDto::WouldCopy, None),
            O::Copied => (CalibreCopyOutcomeDto::Copied, None),
            O::AlreadyHeld => (CalibreCopyOutcomeDto::AlreadyHeld, None),
            O::SourceMissing => (CalibreCopyOutcomeDto::SourceMissing, None),
            O::NotRecorded => (CalibreCopyOutcomeDto::NotRecorded, None),
            O::Failed(e) => (CalibreCopyOutcomeDto::Failed, Some(e)),
        };
        CalibreCopyEntryDto {
            book_id,
            calibre_uuid,
            format,
            source: source.map(|p| path_str(&p)),
            size,
            outcome,
            error,
        }
    }
}

/// The one copy of calibre's files into the book store: entries, and the total this run copies,
/// never a count of what is left after it.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibreCopyReportDto {
    pub dry_run: bool,
    #[serde(default)]
    pub owed_since: Option<i64>,
    /// Set once the copy is done; after that it copies nothing and `entries` is empty.
    #[serde(default)]
    pub done_at: Option<i64>,
    pub entries: Vec<CalibreCopyEntryDto>,
    /// How many files this run copied, or a `dry_run` would copy: the `copied` or `would_copy`
    /// entries. `0` once the copy is done. `null` from a build that does not say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub total_files: Option<usize>,
    /// Their bytes, as the files are on disk now. `null` when the size of any of them is
    /// unknown, or from a build that does not say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub total_bytes: Option<i64>,
}

impl From<bookmole::CalibreCopyReport> for CalibreCopyReportDto {
    fn from(r: bookmole::CalibreCopyReport) -> Self {
        let bookmole::CalibreCopyReport {
            dry_run,
            owed_since,
            done_at,
            entries,
            total_files,
            total_bytes,
        } = r;
        CalibreCopyReportDto {
            dry_run,
            owed_since,
            done_at,
            entries: entries.into_iter().map(Into::into).collect(),
            total_files: Some(total_files),
            total_bytes,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveOutcomeDto {
    WouldMove,
    Moved,
    /// `error` says why; the file stays at `from`.
    Failed,
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreMoveDto {
    pub file_id: i64,
    pub book_id: i64,
    pub from: String,
    pub to: String,
    pub outcome: MoveOutcomeDto,
    #[serde(default)]
    pub error: Option<String>,
}

impl From<bookmole::StoreMove> for StoreMoveDto {
    fn from(m: bookmole::StoreMove) -> Self {
        let bookmole::StoreMove {
            file_id,
            book_id,
            from,
            to,
            outcome,
        } = m;
        let (outcome, error) = match outcome {
            bookmole::MoveOutcome::WouldMove => (MoveOutcomeDto::WouldMove, None),
            bookmole::MoveOutcome::Moved => (MoveOutcomeDto::Moved, None),
            bookmole::MoveOutcome::Failed(e) => (MoveOutcomeDto::Failed, Some(e)),
        };
        StoreMoveDto {
            file_id,
            book_id,
            from,
            to,
            outcome,
            error,
        }
    }
}

/// Where one copy's highlights of one origin came from, and when that source was last read.
/// Deliberately no count.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyHighlightSourceDto {
    /// Absent is history with no copy.
    #[serde(default)]
    pub copy_id: Option<i64>,
    pub origin: HighlightOriginDto,
    #[serde(default)]
    pub device_name: Option<String>,
    /// KOReader: the reader place last seen; Preview: the PDF's place last
    /// looked at; Apple Books: its place last seen. Absent for Kindle, the
    /// Kindle app, highlights made here and highlights with no copy.
    #[serde(default)]
    pub last_read_at: Option<i64>,
}

impl From<bookmole::CopyHighlightSource> for CopyHighlightSourceDto {
    fn from(s: bookmole::CopyHighlightSource) -> Self {
        let bookmole::CopyHighlightSource {
            copy_id,
            origin,
            device_name,
            last_read_at,
        } = s;
        CopyHighlightSourceDto {
            copy_id,
            origin: origin.into(),
            device_name,
            last_read_at,
        }
    }
}

/// A synced library's recovery code. Whoever holds it holds the library, so it crosses the wire
/// only in the answers to `CreateSyncLibrary` and `SyncRecoveryCode` and in `JoinSyncLibrary`,
/// and `Debug` never shows it.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryCodeDto(String);

impl RecoveryCodeDto {
    pub fn new(code: impl Into<String>) -> Self {
        RecoveryCodeDto(code.into())
    }

    /// The code itself, to show the reader or hand to `JoinSyncLibrary`; never to log.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for RecoveryCodeDto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RecoveryCodeDto(..)")
    }
}

impl From<RecoveryCode> for RecoveryCodeDto {
    fn from(code: RecoveryCode) -> Self {
        RecoveryCodeDto(code.as_str().to_owned())
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SyncStatusDto {
    Off {
        /// A link to a hosted site under way on this device: a code waiting for the reader, a
        /// confirmed link to finish, or one to start again. `null` when there is none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional = nullable))]
        hosted: Option<HostedLinkStatusDto>,
        /// See `On`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional = nullable))]
        keychain_items_left: Option<u32>,
    },
    /// The library syncs, but this device's identity is missing from the data directory, as when
    /// a database is copied without it. Nothing syncs. `LeaveSyncLibrary`, then
    /// `JoinSyncLibrary`, puts it right.
    NeedsCredentials,
    On {
        /// Not a secret: the server knows it.
        library_id: String,
        /// The server's origin, `scheme://host[:port]`.
        server: String,
        device_label: String,
        /// How far into the server's log this library has read; 0 before the first sync.
        log_position: u64,
        /// What stopped the last sync in this process, until one succeeds; or what stops every
        /// sync of this library for good, `sync_server_log_changed`, which survives a restart.
        last_problem: Option<ApiError>,
        /// This device will have to join again when the library's secret is changed: the server
        /// did not keep what it registered, or it joined with an earlier version. Nothing is
        /// wrong now and nothing is to be done now: it syncs as any other device. Show it, if at
        /// all, as a quiet note beside the device's sync details ("keep the recovery code: this
        /// device will need it to stay in the library"), never as an error. `null` from a build
        /// that does not say.
        #[serde(default)]
        #[cfg_attr(feature = "ts", ts(optional = nullable))]
        rejoin_at_secret_change: Option<bool>,
        /// When the last sync on this device ended, unix seconds, and whether it succeeded; kept
        /// across restarts. What stopped it, in this process, is `last_problem`. `null` before
        /// the first sync, or from a build that does not say.
        #[serde(default)]
        #[cfg_attr(feature = "ts", ts(optional = nullable))]
        last_sync_at: Option<i64>,
        #[serde(default)]
        #[cfg_attr(feature = "ts", ts(optional = nullable))]
        last_sync_succeeded: Option<bool>,
        /// When the last sync that succeeded ended, unix seconds: "last synced at". `null` before
        /// one has, or from a build that does not say.
        #[serde(default)]
        #[cfg_attr(feature = "ts", ts(optional = nullable))]
        last_succeeded_at: Option<i64>,
        /// Where this device's sync secret is kept. Show the two `file_*` answers as a quiet
        /// note in the device's sync details, never as an error. `null` from a build that does
        /// not say.
        #[serde(default)]
        #[cfg_attr(feature = "ts", ts(optional = nullable))]
        secrets_kept: Option<SecretsKeptDto>,
        /// This device's link to the hosted site the library is paid through: offer
        /// `RenewHostedLibrary` only when its stage is `linked`. `null` when this device holds
        /// no link and none is under way, or from a build that does not say.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional = nullable))]
        hosted: Option<HostedLinkStatusDto>,
        /// What the last sync that succeeded found standing, until a later one finds otherwise;
        /// kept across restarts. `null` before one has, or from a build that does not say.
        #[serde(default)]
        #[cfg_attr(feature = "ts", ts(optional = nullable))]
        stops: Option<SyncStopsDto>,
        /// How many system keychain items holding sync secrets this device no longer uses are
        /// left over, because the keychain refused to remove them (locked, or access denied);
        /// each sync tries again. Show it as a quiet note in the device's sync details. `null`
        /// when none is left, or from a build that does not say.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional = nullable))]
        keychain_items_left: Option<u32>,
    },
}

/// This device's link to a hosted site.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedLinkStatusDto {
    /// The site's origin, `scheme://host[:port]`. `StartHostedLink` with no `site` goes to it.
    pub site: String,
    /// The origin of the sync server the link is for.
    pub server: String,
    /// The site's account page: the subscription, unlinking the library, revoking devices.
    /// Open it in the reader's browser; never build it.
    pub account_page: String,
    /// Where the link stands; `null` when the system keychain holding it could not be read just
    /// now: ask again later.
    pub stage: Option<HostedLinkStageDto>,
    /// A remake through the site (`StartHostedRemake`) was started here and nothing carries it
    /// on: its code expired, or a restart forgot it, confirmed or not. Starting it again asks
    /// the reader to confirm again and makes the same library; `AbandonHostedLink` drops it.
    /// `true`, or absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub remake_waiting: Option<bool>,
}

/// Where this device's link to a hosted site stands.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HostedLinkStageDto {
    /// A code is waiting for the reader on the site: show it again and keep polling
    /// (`PollHostedLink`). `expires_at` is in unix seconds.
    Waiting {
        user_code: String,
        verification_uri: String,
        expires_at: i64,
    },
    /// The reader confirmed it and sync is not on yet: `PollHostedLink` finishes it, also after
    /// a restart.
    Confirmed,
    /// Sync is on through this link: `RenewHostedLibrary` can work.
    Linked,
    /// Started here and not confirmed while the app waited (expired, refused, or forgotten by a
    /// restart, since the polling secret is never stored), or the site answered a renewal that
    /// it no longer accepts this device's grant, or the library moved to one made anew
    /// (`FollowSyncLibrary`), which a link made for the old library does not cover:
    /// `StartHostedLink` again, for the same library. A reader who confirmed the earlier code
    /// chooses the subscription already paying for this library.
    Unfinished,
}

impl From<bookmole::HostedLinkStatus> for HostedLinkStatusDto {
    fn from(s: bookmole::HostedLinkStatus) -> Self {
        let bookmole::HostedLinkStatus {
            site,
            server,
            account_page,
            stage,
            remake_waiting,
        } = s;
        HostedLinkStatusDto {
            site,
            server,
            account_page,
            remake_waiting: remake_waiting.then_some(true),
            stage: stage.map(|stage| match stage {
                bookmole::HostedLinkStage::Waiting {
                    user_code,
                    verification_uri,
                    expires_at,
                } => HostedLinkStageDto::Waiting {
                    user_code,
                    verification_uri,
                    expires_at,
                },
                bookmole::HostedLinkStage::Confirmed => HostedLinkStageDto::Confirmed,
                bookmole::HostedLinkStage::Linked => HostedLinkStageDto::Linked,
                _ => HostedLinkStageDto::Unfinished,
            }),
        }
    }
}

/// What abandoning a hosted link left behind.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedLinkAbandonedDto {
    /// The reader had confirmed it, as far as this device knows (it held the site's grant): the
    /// site keeps listing this device and the library stays paid for by the subscription chosen
    /// until they undo it on `account_page`. Say so. `false` does not say the site lists
    /// nothing: a link confirmed there whose grant never reached this device is still listed.
    pub was_confirmed: bool,
    /// The account page of the site a link under way here was at: one dropped, or one this
    /// device never finished (stage `unfinished`), which the reader may have confirmed on the
    /// site. `null` when no link was under way, also for a library linked here, which
    /// abandoning leaves as it was.
    pub account_page: Option<String>,
}

impl From<bookmole::HostedLinkAbandoned> for HostedLinkAbandonedDto {
    fn from(a: bookmole::HostedLinkAbandoned) -> Self {
        let bookmole::HostedLinkAbandoned {
            was_confirmed,
            account_page,
            revoked: _,
        } = a;
        HostedLinkAbandonedDto {
            was_confirmed,
            account_page,
        }
    }
}

/// Where this device's sync secret, and its link to a hosted site, are kept.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretsKeptDto {
    /// In the system keychain.
    Keychain,
    /// In the data directory's identity file, readable by this user only, as this app keeps it.
    File,
    /// In the identity file: no system keychain answered.
    FileNoKeychain,
    /// In the identity file: the system keychain refused it (locked, or access denied); it
    /// moves there at a later start once the keychain takes it.
    FileKeychainRefused,
    /// Anything a client's build is too old to name.
    #[serde(other)]
    Other,
}

impl From<bookmole::SecretsKept> for SecretsKeptDto {
    fn from(k: bookmole::SecretsKept) -> Self {
        match k {
            bookmole::SecretsKept::Keychain => SecretsKeptDto::Keychain,
            bookmole::SecretsKept::File => SecretsKeptDto::File,
            bookmole::SecretsKept::FileNoKeychain => SecretsKeptDto::FileNoKeychain,
            bookmole::SecretsKept::FileKeychainRefused => SecretsKeptDto::FileKeychainRefused,
            _ => SecretsKeptDto::Other,
        }
    }
}

/// An entitlement token the sync service's operator issued for one library. A bearer secret: it
/// crosses the wire only in `CreateSyncLibraryWithEntitlement` and `PresentSyncEntitlement`,
/// nothing stores it, and `Debug` never shows it.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntitlementDto(String);

impl EntitlementDto {
    pub fn new(token: impl Into<String>) -> Self {
        EntitlementDto(token.into())
    }

    /// The token itself, to hand to the engine; never to log.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for EntitlementDto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EntitlementDto(..)")
    }
}

/// What the reader needs to confirm a hosted link: show `user_code`, and open (or show)
/// `verification_uri`, a page of the site, in the reader's browser.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedLinkStartedDto {
    /// Like `BCDF-GHJK`; the reader types it on the site.
    pub user_code: String,
    pub verification_uri: String,
    /// Seconds until the code expires.
    pub expires_in: u64,
}

impl From<bookmole::HostedLinkStarted> for HostedLinkStartedDto {
    fn from(s: bookmole::HostedLinkStarted) -> Self {
        let bookmole::HostedLinkStarted {
            user_code,
            verification_uri,
            expires_in,
        } = s;
        HostedLinkStartedDto {
            user_code,
            verification_uri,
            expires_in,
        }
    }
}

/// Where a hosted link stands after one poll.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HostedLinkDto {
    /// The reader has not answered yet: `PollHostedLink` again.
    Pending,
    /// Confirmed, and the library created on the hosted server (or already syncing there). Show
    /// the recovery code as after any create.
    Linked { recovery_code: RecoveryCodeDto },
    /// The code expired first: `StartHostedLink` again.
    Expired,
    /// The reader said on the site that they did not start this: stop.
    Denied,
}

impl From<bookmole::HostedLink> for HostedLinkDto {
    fn from(l: bookmole::HostedLink) -> Self {
        match l {
            bookmole::HostedLink::Linked(code) => HostedLinkDto::Linked {
                recovery_code: code.into(),
            },
            bookmole::HostedLink::Expired => HostedLinkDto::Expired,
            bookmole::HostedLink::Denied => HostedLinkDto::Denied,
            _ => HostedLinkDto::Pending,
        }
    }
}

/// What the server says of the library's standing.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStandingDto {
    /// Whether the server takes new changes: false once the subscription lapsed. A lapsed
    /// library is read-only on the server; edits here wait and are sent once it is renewed.
    pub entitled: bool,
    /// Bytes of files the server stores for the library; synced rows are not counted.
    pub used_bytes: u64,
    /// What `used_bytes` counts against; `null` when the server sets no allowance.
    pub allowance_bytes: Option<u64>,
}

impl From<SyncStanding> for SyncStandingDto {
    fn from(s: SyncStanding) -> Self {
        let SyncStanding {
            entitled,
            used_bytes,
            allowance_bytes,
        } = s;
        SyncStandingDto {
            entitled,
            used_bytes,
            allowance_bytes,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SyncLibraryStatusDto {
    /// The server does not tell a library's status: show none.
    NotOffered,
    Known {
        standing: SyncStandingDto,
    },
}

impl From<SyncLibraryStatus> for SyncLibraryStatusDto {
    fn from(s: SyncLibraryStatus) -> Self {
        match s {
            SyncLibraryStatus::NotOffered => SyncLibraryStatusDto::NotOffered,
            SyncLibraryStatus::Known(standing) => SyncLibraryStatusDto::Known {
                standing: standing.into(),
            },
        }
    }
}

/// Whether a device showed, when it registered, that it held the library's secret.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceProofDto {
    Valid,
    /// No proof: an earlier version registered it, or the server keeps none. Not by itself a
    /// reason to warn.
    Absent,
    /// A proof that does not check: something other than a device of the library may have added
    /// this key. Warn the reader.
    Invalid,
}

impl From<DeviceProof> for DeviceProofDto {
    fn from(p: DeviceProof) -> Self {
        match p {
            DeviceProof::Valid => DeviceProofDto::Valid,
            DeviceProof::Absent => DeviceProofDto::Absent,
            DeviceProof::Invalid => DeviceProofDto::Invalid,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncDeviceDto {
    /// 32 hex digits, as `RenameSyncDevice` and `RemoveSyncDevice` take.
    pub id: String,
    /// `null` when no device of the library named it yet.
    pub name: Option<String>,
    pub this_device: bool,
    /// The server refuses all it asks; what it sent before stays.
    pub removed: bool,
    /// The start of the hour, unix seconds, of its last request the server served (for a removed
    /// device, its last request at all); `null` when the server does not say.
    pub last_seen: Option<u64>,
    pub proof: DeviceProofDto,
}

impl From<SyncDevice> for SyncDeviceDto {
    fn from(d: SyncDevice) -> Self {
        let SyncDevice {
            id,
            name,
            this_device,
            removed,
            last_seen,
            proof,
        } = d;
        SyncDeviceDto {
            id,
            name,
            this_device,
            removed,
            last_seen,
            proof: proof.into(),
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncDevicesDto {
    /// In the order they were added, removed ones included.
    pub devices: Vec<SyncDeviceDto>,
    /// How many devices not removed the server allows; `null` when it does not say.
    pub max_devices: Option<u32>,
}

impl From<SyncDevices> for SyncDevicesDto {
    fn from(d: SyncDevices) -> Self {
        let SyncDevices {
            devices,
            max_devices,
        } = d;
        SyncDevicesDto {
            devices: devices.into_iter().map(Into::into).collect(),
            max_devices,
        }
    }
}

/// What `RemoveSyncDevice` did.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "removed", rename_all = "snake_case")]
pub enum SyncRemovalDto {
    /// Another device is removed; the list as the server answered it.
    Other { devices: SyncDevicesDto },
    /// This device removed itself: its syncs are refused with `sync_device_removed` until it
    /// rejoins (`RejoinSyncLibrary`) or leaves.
    ThisDevice,
}

impl From<SyncRemoval> for SyncRemovalDto {
    fn from(r: SyncRemoval) -> Self {
        match r {
            SyncRemoval::Removed(devices) => SyncRemovalDto::Other {
                devices: devices.into(),
            },
            SyncRemoval::ThisDevice => SyncRemovalDto::ThisDevice,
        }
    }
}

impl From<SyncStatus> for SyncStatusDto {
    fn from(s: SyncStatus) -> Self {
        match s {
            SyncStatus::Off => SyncStatusDto::Off {
                hosted: None,
                keychain_items_left: None,
            },
            SyncStatus::NeedsCredentials => SyncStatusDto::NeedsCredentials,
            SyncStatus::On(SyncState {
                library_id,
                server,
                device_label,
                log_position,
                last_problem,
                rejoin_at_secret_change,
                last_sync,
                last_succeeded_at,
                secrets_kept,
            }) => SyncStatusDto::On {
                library_id,
                server,
                device_label,
                log_position,
                last_problem: last_problem.map(|e| EngineError::Sync(e).into()),
                rejoin_at_secret_change: Some(rejoin_at_secret_change),
                last_sync_at: last_sync.map(|l| l.ended_at),
                last_sync_succeeded: last_sync.map(|l| l.succeeded),
                last_succeeded_at,
                secrets_kept: Some(secrets_kept.into()),
                hosted: None,
                stops: None,
                keychain_items_left: None,
            },
        }
    }
}

/// A row named by its table and its key as the JSON array of its key columns, or no key when it
/// has no row here yet.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncRowDto {
    pub collection: String,
    pub key: Option<String>,
}

impl From<SyncRow> for SyncRowDto {
    fn from(r: SyncRow) -> Self {
        let SyncRow { collection, key } = r;
        SyncRowDto { collection, key }
    }
}

/// A field edited here and on another device at once; the newer edit was kept.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncConflictDto {
    pub row: SyncRowDto,
    pub field: String,
    /// Whether the field now holds the other device's edit rather than this one's.
    pub remote_won: bool,
    /// The book the row belongs to, as the sync left it. `null` for a row of no book, or from a
    /// build that does not say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub book: Option<SyncTitledDto>,
    /// The note the row belongs to (a note, its body, a citation or a review rating). `null`
    /// otherwise, or from a build that does not say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub note: Option<SyncTitledDto>,
}

impl From<SyncConflict> for SyncConflictDto {
    fn from(c: SyncConflict) -> Self {
        let SyncConflict {
            row,
            field,
            remote_won,
            place,
        } = c;
        SyncConflictDto {
            row: row.into(),
            field,
            remote_won,
            book: place.book.map(Into::into),
            note: place.note.map(Into::into),
        }
    }
}

/// A book or a note, by id, with its title: `null` for a book that has none.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncTitledDto {
    pub id: i64,
    pub title: Option<String>,
}

impl From<SyncTitled> for SyncTitledDto {
    fn from(t: SyncTitled) -> Self {
        let SyncTitled { id, title } = t;
        SyncTitledDto { id, title }
    }
}

/// A row written here that sync holds back whole, because a change to `field` is larger than
/// the sync server accepts: "this note in this book is too long to sync; shorten it".
/// Everything else syncs; the row is sent once the value is shortened.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncRowTooLargeDto {
    pub row: SyncRowDto,
    pub field: String,
    /// The book the row belongs to, as it stands now; `null` for a row of no book.
    pub book: Option<SyncTitledDto>,
    /// The note the row belongs to (a note or its body); `null` otherwise.
    pub note: Option<SyncTitledDto>,
}

impl From<SyncRowTooLarge> for SyncRowTooLargeDto {
    fn from(t: SyncRowTooLarge) -> Self {
        let SyncRowTooLarge { row, field, place } = t;
        SyncRowTooLargeDto {
            row: row.into(),
            field,
            book: place.book.map(Into::into),
            note: place.note.map(Into::into),
        }
    }
}

/// What one `SyncNow` did: whether things happened, never how many.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncOutcomeDto {
    /// Rows were written here from what other devices sent.
    pub received: bool,
    /// Something written here was sent.
    pub sent: bool,
    /// Rows from other devices that could not be written yet; every sync tries them again.
    pub held: Vec<SyncRowDto>,
    pub conflicts: Vec<SyncConflictDto>,
    /// Reading stopped at a change from a device the server does not list yet; a later sync
    /// tries again.
    pub blocked: bool,
    /// Notes from another device whose path is not a markdown file inside the vault: kept as
    /// rows, never written to or read from disk.
    pub refused_notes: Vec<i64>,
    /// Books whose cover URL changed on another device, and which have no cover sync carries. A
    /// sync downloads none of these; fetch them with `FetchCover`.
    pub covers_to_fetch: Vec<i64>,
    /// A book, copy or reading this sync brought in or changed now makes a possible duplicate
    /// that was not one before; `PossibleDuplicates` lists them. `null` when that could not be
    /// asked, or from a build that does not say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub duplicates_arrived: Option<bool>,
    /// Reading stopped at a change a newer version of Bookmole wrote: nothing after it arrives
    /// until this one is updated. What was written here was still sent. `null` from a build
    /// that does not say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub needs_update: Option<bool>,
    /// Another copy of this device's library, such as a copied data directory or a backup
    /// restored elsewhere, syncs as this device; one copy should leave and join again. Nothing
    /// is held back for it. `null` from a build that does not say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub copied_device: Option<bool>,
    /// Two copies of another device's library sync as that one device. `null` from a build that
    /// does not say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub copied_other_device: Option<bool>,
    /// What happened to book files once the rows were synced: sent from here, or fetched where
    /// asked for. A failure here never fails the sync. `null` where files do not move on this
    /// device (sync off, or the library's files live in calibre), or from a build that does not
    /// say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub files: Option<FilesOutcomeDto>,
    /// Rows written here that this sync held back because a change to them is larger than the
    /// server accepts; everything else was sent. `SyncRowsTooLarge` lists them until a sync
    /// sends them. `null` from a build that does not say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub too_large: Option<Vec<SyncRowTooLargeDto>>,
    /// What happened to covers sync carries, those no provider can give back, once the rows were
    /// synced: sent from here, or arrived from other devices (`fetched`), unasked and whatever
    /// the file home. A failure here never fails the sync. `null` where the library names no
    /// such cover, or from a build that does not say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub covers: Option<FilesOutcomeDto>,
    /// What happened to notes' files once the rows were synced: written from what other devices
    /// sent, or kept and left for the reader. A failure here never fails the sync. `null` when no
    /// file was written, kept or left, or from a build that does not say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub note_files: Option<NoteFilesOutcomeDto>,
    /// Books this device removed for good once the sync had read the whole log (their 30 days
    /// were over here, or the reader asked to remove them now); the sync sent it, and other
    /// devices follow at their next sync. `null` from a build that does not say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub removed_for_good: Option<Vec<GoneBookDto>>,
    /// Books another device removed for good while this device showed them in the library: a
    /// restore made here reached the server after the removal, or the removal had not reached
    /// this device. Their notes stay, with no book. `null` from a build that does not say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub removed_elsewhere: Option<Vec<GoneBookDto>>,
    /// New books in Recently deleted holding work written here on a book another device removed
    /// for good without having seen that work. `null` from a build that does not say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub late_work_moved: Option<Vec<i64>>,
    /// The books of `late_work_moved`, each with its title and the book removed for good that
    /// its work was written on. `null` from a build that does not say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub late_work_moved_books: Option<Vec<MovedWorkDto>>,
    /// The notices this sync kept of what it told, as `SyncNotices` lists them until marked
    /// seen: a frontend that shows this outcome passes them to `MarkSyncNoticesSeen`. `null`
    /// from a build that does not say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub notices: Option<Vec<SyncNoticeMarkDto>>,
}

/// A new book in Recently deleted holding work written here on a book another device removed for
/// good without having seen that work.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovedWorkDto {
    /// The new book.
    pub book_id: i64,
    /// The new book's title.
    pub title: String,
    /// The book removed for good, as this device knew it.
    pub original: GoneBookDto,
}

impl From<bookmole::MovedWork> for MovedWorkDto {
    fn from(m: bookmole::MovedWork) -> Self {
        let bookmole::MovedWork {
            book_id,
            title,
            original,
        } = m;
        MovedWorkDto {
            book_id,
            title,
            original: original.into(),
        }
    }
}

/// A book removed for good, as this device knew it.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoneBookDto {
    pub title: String,
    pub authors: Vec<String>,
}

impl From<bookmole::GoneBook> for GoneBookDto {
    fn from(b: bookmole::GoneBook) -> Self {
        let bookmole::GoneBook { title, authors } = b;
        GoneBookDto { title, authors }
    }
}

wire_enum! {
    /// What a removal for good did: `removed`, this device removed the book; `removed_elsewhere`,
    /// another device removed a book this device showed in the library (a restore made here
    /// reached the server after the removal, or the removal had not reached this device);
    /// `moved`, work written here that the device removing the book never saw was moved to a new
    /// book in Recently deleted.
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    RemovalNoticeKindDto <=> bookmole::RemovalNoticeKind { Removed, RemovedElsewhere, Moved }
}

/// A notice of what a removal for good did, kept until it is dismissed.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemovalNoticeDto {
    pub id: i64,
    pub kind: RemovalNoticeKindDto,
    pub book: GoneBookDto,
    /// `moved`: the new book, while it exists.
    #[serde(default)]
    pub book_id: Option<i64>,
    /// Unix seconds, by this device's clock.
    pub at: i64,
}

impl From<bookmole::RemovalNotice> for RemovalNoticeDto {
    fn from(n: bookmole::RemovalNotice) -> Self {
        let bookmole::RemovalNotice {
            id,
            kind,
            book,
            book_id,
            at,
        } = n;
        RemovalNoticeDto {
            id,
            kind: kind.into(),
            book: book.into(),
            book_id,
            at,
        }
    }
}

wire_enum! {
    /// What `DeleteBook` did: `removed`, the book is gone for good here and other devices follow
    /// at their next sync; `after_sync`, the library syncs and the sync that must come first
    /// could not be had, so the book waits in Recently deleted, asked to go, until the next sync,
    /// or, while the schedule is stopped by `sync_library_deleted`, until the first sync after
    /// this device moves to a library made anew (`RemakeSyncLibrary`, `FollowSyncLibrary`), or
    /// until it leaves the library;
    /// `restored_elsewhere`, that sync showed another device had brought the book back, and it
    /// is in the library.
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    RemovedNowDto <=> bookmole::RemovedNow { Removed, AfterSync, RestoredElsewhere }
}

/// A file of the content store whose book was removed for good. It stays on disk at `path`
/// until the reader removes it.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftBookFileDto {
    pub sha256: String,
    pub format: String,
    #[serde(default)]
    pub original_name: Option<String>,
    pub size: i64,
    /// The title of the book it belonged to.
    pub title: String,
    /// Unix seconds.
    pub left_at: i64,
    pub path: String,
}

/// What `RemoveFileOfNoBook` did.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemovedFileDto {
    /// Where the file was.
    pub path: String,
    /// A synced field still names the file, so the server keeps its copy while one does;
    /// otherwise the server's copy goes once every device has let go of it.
    pub still_named: bool,
}

impl From<bookmole::RemovedFile> for RemovedFileDto {
    fn from(r: bookmole::RemovedFile) -> Self {
        let bookmole::RemovedFile { path, still_named } = r;
        RemovedFileDto {
            path: path.to_string_lossy().into_owned(),
            still_named,
        }
    }
}

wire_enum! {
    /// What a file sync left for the reader is: `conflict`, the reader's edit kept with another
    /// device's text beside it; `left_after_move`, the old file of a note moved on another
    /// device, which held the reader's edit; `left_after_delete`, the file of a note deleted on
    /// another device.
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    NoteFileNoticeKindDto <=> bookmole::NoteFileNoticeKind { Conflict, LeftAfterMove, LeftAfterDelete }
}

/// A file in the vault that sync did not write over or remove, so the reader decides what
/// becomes of it. Paths are relative to the vault (`Paths`). It is listed until the file it is
/// about is gone (for a conflict, the copy beside the kept file) or it is dismissed.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteFileNoticeDto {
    pub id: i64,
    pub kind: NoteFileNoticeKindDto,
    /// `null` for a note that is gone.
    #[serde(default)]
    pub note_id: Option<i64>,
    /// The note's title when its file was kept or left.
    pub title: String,
    /// The file kept or left.
    pub file_path: String,
    /// `conflict`: the other device's text, beside `file_path`.
    #[serde(default)]
    pub copy_path: Option<String>,
    /// `left_after_move`: where the note's file is now.
    #[serde(default)]
    pub moved_to: Option<String>,
    /// Unix seconds.
    pub at: i64,
}

impl From<bookmole::NoteFileNotice> for NoteFileNoticeDto {
    fn from(n: bookmole::NoteFileNotice) -> Self {
        let bookmole::NoteFileNotice {
            id,
            kind,
            note_id,
            title,
            file,
            copy,
            moved_to,
            at,
        } = n;
        NoteFileNoticeDto {
            id,
            kind: kind.into(),
            note_id,
            title,
            file_path: file,
            copy_path: copy,
            moved_to,
            at,
        }
    }
}

wire_enum! {
    /// Why a note's file was not written: `too_large`, its text is longer than a note may be;
    /// `not_a_file`, a folder or link is where the file or one of its folders would be;
    /// `refused`, the disk refused.
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "bindings.ts"))]
    UnwrittenReasonDto <=> bookmole::UnwrittenReason { TooLarge, NotAFile, Refused }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteFileUnwrittenDto {
    pub note_id: i64,
    pub reason: UnwrittenReasonDto,
}

/// What one sync did with notes' files: whether things happened, never how many.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteFilesOutcomeDto {
    /// Notes whose file was written or brought up to date here.
    pub written: Vec<i64>,
    /// Files this sync kept or left for the reader; `NoteFileNotices` lists them until settled.
    pub attention: Vec<NoteFileNoticeDto>,
    /// Notes whose file could not be written; later syncs try again. One `too_large` is said
    /// once, and looked at again when the note changes.
    pub unwritten: Vec<NoteFileUnwrittenDto>,
    /// Work on notes' files stopped; the rows synced all the same, and the next sync carries on.
    #[serde(default)]
    pub failed: Option<ApiError>,
}

impl From<bookmole::NoteFilesOutcome> for NoteFilesOutcomeDto {
    fn from(o: bookmole::NoteFilesOutcome) -> Self {
        let bookmole::NoteFilesOutcome {
            written,
            attention,
            unwritten,
            failed,
        } = o;
        NoteFilesOutcomeDto {
            written,
            attention: map_vec(attention),
            unwritten: unwritten
                .into_iter()
                .map(|u| NoteFileUnwrittenDto {
                    note_id: u.note_id,
                    reason: u.reason.into(),
                })
                .collect(),
            failed: failed.map(files_failure),
        }
    }
}

impl From<SyncOutcome> for SyncOutcomeDto {
    fn from(o: SyncOutcome) -> Self {
        let SyncOutcome {
            received,
            sent,
            held,
            conflicts,
            blocked,
            refused_notes,
            covers_to_fetch,
            duplicates_arrived,
            needs_update,
            copied_here,
            copied_elsewhere,
            files,
            too_large,
            covers,
            note_files,
            removed_for_good,
            removed_elsewhere,
            late_work_moved,
            notices,
        } = o;
        SyncOutcomeDto {
            received,
            sent,
            held: map_vec(held),
            conflicts: map_vec(conflicts),
            blocked,
            refused_notes,
            covers_to_fetch,
            duplicates_arrived,
            needs_update: Some(needs_update),
            copied_device: Some(copied_here),
            copied_other_device: Some(copied_elsewhere),
            files: files.map(Into::into),
            too_large: Some(map_vec(too_large)),
            covers: covers.map(Into::into),
            note_files: note_files.map(Into::into),
            removed_for_good: Some(map_vec(removed_for_good)),
            removed_elsewhere: Some(map_vec(removed_elsewhere)),
            late_work_moved: Some(late_work_moved.iter().map(|m| m.book_id).collect()),
            late_work_moved_books: Some(map_vec(late_work_moved)),
            notices: Some(map_vec(notices)),
        }
    }
}

/// Rows that may be one thing recorded twice and that nothing merges on its own, read from the
/// library on each request; nothing is stored. Each group holds two or more ids, ascending.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PossibleDuplicatesDto {
    /// Copies of one book of the same form and tenure. `MergeCopies` folds one into another.
    pub copies: Vec<CopyDuplicatesDto>,
    /// Readings of one book that may be one read. `MergeReadings` folds one into another.
    pub readings: Vec<ReadingDuplicatesDto>,
    /// Books with neither ISBN that may be one book, and books of any kind sharing a DOI or arXiv
    /// id that were not made one. `MergeBooks` folds one into another.
    pub books: Vec<BookDuplicatesDto>,
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyDuplicatesDto {
    pub book_id: i64,
    pub copy_ids: Vec<i64>,
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadingDuplicatesDto {
    pub book_id: i64,
    pub reading_ids: Vec<i64>,
    pub alike: ReadingsAlikeDto,
}

/// Why readings of one book may be one. Days are UTC calendar days.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadingsAlikeDto {
    /// Finished on the same day.
    FinishedSameDay,
    /// Put down, begun on the same day or both on a day not recorded; with them the book's open
    /// reading if it began that day too.
    PutDownSameStart,
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookDuplicatesDto {
    pub book_ids: Vec<i64>,
    /// Every way these books are alike.
    pub alike: Vec<BooksAlikeDto>,
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BooksAlikeDto {
    /// The same filing title, case aside, and filing author.
    TitleAndAuthor,
    OpenLibraryId,
    GoogleBooksId,
    /// The same DOI or arXiv id, or one ISBN in either form, on books that were not made one:
    /// they carry ISBNs of different books, their titles differ, or sync refused.
    SameIdentifier,
    /// A way of being alike that a client's build is too old to name.
    #[serde(other)]
    Other,
}

/// A kind of row `MarkNotDuplicates` marks.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DuplicateKindDto {
    Copies,
    Readings,
    Books,
}

impl From<DuplicateKindDto> for DuplicateKind {
    fn from(k: DuplicateKindDto) -> Self {
        match k {
            DuplicateKindDto::Copies => DuplicateKind::Copies,
            DuplicateKindDto::Readings => DuplicateKind::Readings,
            DuplicateKindDto::Books => DuplicateKind::Books,
        }
    }
}

impl From<PossibleDuplicates> for PossibleDuplicatesDto {
    fn from(d: PossibleDuplicates) -> Self {
        let PossibleDuplicates {
            copies,
            readings,
            books,
        } = d;
        PossibleDuplicatesDto {
            copies: copies
                .into_iter()
                .map(|CopyDuplicates { book_id, copy_ids }| CopyDuplicatesDto { book_id, copy_ids })
                .collect(),
            readings: readings
                .into_iter()
                .map(
                    |ReadingDuplicates {
                         book_id,
                         reading_ids,
                         alike,
                     }| ReadingDuplicatesDto {
                        book_id,
                        reading_ids,
                        alike: match alike {
                            ReadingsAlike::FinishedSameDay => ReadingsAlikeDto::FinishedSameDay,
                            ReadingsAlike::PutDownSameStart => ReadingsAlikeDto::PutDownSameStart,
                        },
                    },
                )
                .collect(),
            books: books
                .into_iter()
                .map(|BookDuplicates { book_ids, alike }| BookDuplicatesDto {
                    book_ids,
                    alike: alike
                        .into_iter()
                        .map(|a| match a {
                            BooksAlike::TitleAndAuthor => BooksAlikeDto::TitleAndAuthor,
                            BooksAlike::OpenLibraryId => BooksAlikeDto::OpenLibraryId,
                            BooksAlike::GoogleBooksId => BooksAlikeDto::GoogleBooksId,
                            BooksAlike::SameIdentifier => BooksAlikeDto::SameIdentifier,
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_book_round_trips_through_json() {
        let dto = BookDto {
            id: Some(7),
            title: Some("Station Eleven".into()),
            authors: vec!["Emily St. John Mandel".into()],
            isbn_13: Some("9781447268963".into()),
            page_count: Some(333),
            ..BookDto::default()
        };
        let json = serde_json::to_string(&dto).unwrap();
        assert_eq!(serde_json::from_str::<BookDto>(&json).unwrap(), dto);
    }

    #[test]
    fn an_empty_object_is_a_valid_book() {
        let dto: BookDto = serde_json::from_str("{}").unwrap();
        assert_eq!(dto, BookDto::default());
    }

    /// A book is sent with the kind it shows: the reader's where the reader said one or cleared
    /// it, else the providers'.
    #[test]
    fn a_book_is_sent_with_the_kind_it_shows() {
        for (reader, shown) in [
            (None, Some("book")),
            (Some("essay"), Some("essay")),
            (Some(""), None),
        ] {
            let book = Book {
                kind: Some("book".into()),
                reader_kind: reader.map(Into::into),
                ..Default::default()
            };
            assert_eq!(BookDto::from(book).kind.as_deref(), shown, "{reader:?}");
        }
    }

    #[test]
    fn the_trip_through_the_dto_keeps_every_field_but_the_stamps() {
        let book = Book {
            id: Some(3),
            title: Some("t".into()),
            sort_title: Some("st".into()),
            authors: vec!["a".into()],
            translators: vec!["tr".into()],
            publisher: Some("p".into()),
            publish_year: Some(1999),
            first_published: None,
            language: Some("en".into()),
            isbn_10: Some("0316769487".into()),
            isbn_13: Some("9780316769488".into()),
            openlibrary_key: Some("OL1M".into()),
            googlebooks_id: Some("g1".into()),
            cover_url: Some("http://x/y.jpg".into()),
            cover_path: Some("images/y.jpg".into()),
            page_count: Some(200),
            description: Some("d".into()),
            first_sentence: Some("f".into()),
            current_page: Some(12),
            finished: true,
            reading_status: Some("finished".into()),
            ko_percent: Some(0.5),
            date_started: Some(1),
            date_finished: Some(2),
            subjects: vec!["Fiction / Literary".into()],
            series: Some("Dune".into()),
            series_index: Some(2.0),
            kind: Some("paper".into()),
            reader_kind: None,
            cover_width: Some(600),
            cover_height: Some(900),
            cover_accent: Some(0x00a0_2020),
            cover_thumb_path: Some("images/y.thumb.jpg".into()),
            created_at: Some(time::OffsetDateTime::from_unix_timestamp(1000).unwrap()),
            last_modified: Some(time::OffsetDateTime::from_unix_timestamp(2000).unwrap()),
        };
        let dto = BookDto::from(book.clone());
        assert_eq!(dto.created_at, Some(1000));
        assert_eq!(dto.last_modified, Some(2000));

        let back = Book::from(dto.clone());
        assert_eq!(back.id, book.id);
        assert_eq!(back.title, book.title);
        assert_eq!(back.sort_title, book.sort_title);
        assert_eq!(back.authors, book.authors);
        assert_eq!(back.translators, book.translators);
        assert_eq!(back.publisher, book.publisher);
        assert_eq!(back.publish_year, book.publish_year);
        assert_eq!(back.language, book.language);
        assert_eq!(back.isbn_10, book.isbn_10);
        assert_eq!(back.isbn_13, book.isbn_13);
        assert_eq!(back.openlibrary_key, book.openlibrary_key);
        assert_eq!(back.googlebooks_id, book.googlebooks_id);
        assert_eq!(back.cover_url, book.cover_url);
        assert_eq!(back.cover_path, book.cover_path);
        assert_eq!(back.page_count, book.page_count);
        assert_eq!(back.description, book.description);
        assert_eq!(back.first_sentence, book.first_sentence);
        assert_eq!(back.current_page, book.current_page);
        assert_eq!(back.finished, book.finished);
        assert_eq!(back.reading_status, book.reading_status);
        assert_eq!(back.date_started, book.date_started);
        assert_eq!(back.date_finished, book.date_finished);
        assert_eq!(back.subjects, book.subjects);
        assert_eq!(back.series, book.series);
        assert_eq!(back.series_index, book.series_index);
        assert_eq!(back.kind, book.kind);
        // Storage stamps these; a client must not be able to backdate a row.
        assert_eq!(back.created_at, book.created_at);
        assert_eq!(back.last_modified, None);
        // `ko_percent` is a read-only projection of a device-owned column; it deliberately does not
        // round-trip.
        assert_eq!(back.ko_percent, None);
        // The cover columns do not round-trip: only `Storage::set_cover` writes them, so a width
        // never arrives without the file it measures.
        assert_eq!(dto.cover_aspect, Some(600.0 / 900.0));
        assert_eq!(
            dto.cover_accent,
            Some(AccentDto {
                r: 0xa0,
                g: 0x20,
                b: 0x20
            })
        );
        assert_eq!(dto.cover_shelf_path.as_deref(), Some("images/y.thumb.jpg"));
        assert_eq!(back.cover_width, None);
        assert_eq!(back.cover_height, None);
        assert_eq!(back.cover_accent, None);
        assert_eq!(back.cover_thumb_path, None);
    }

    #[test]
    fn the_derived_fields_cross_outward_only() {
        let book = Book {
            authors: vec!["Borges, Jorge Luis".into()],
            series: Some("Dune".into()),
            // A REAL that must not print as `#2.0`.
            series_index: Some(2.0),
            current_page: Some(50),
            page_count: Some(200),
            ..Book::default()
        };
        let dto = BookDto::from(book);
        assert_eq!(dto.series_label.as_deref(), Some("Dune #2"));
        assert_eq!(dto.authors_display, vec!["Jorge Luis Borges".to_string()]);
        assert_eq!(dto.authors, vec!["Borges, Jorge Luis".to_string()]);
        assert_eq!(
            dto.progress,
            ProgressDto::Started {
                page: Some(50),
                of: Some(200),
                fraction: Some(0.25),
                percent: Some(25),
                source: Some(FractionSourceDto::Pages),
            }
        );

        let back = Book::from(dto);
        assert_eq!(back.series, Some("Dune".to_string()));
        assert_eq!(back.series_index, Some(2.0));
        assert_eq!(back.authors, vec!["Borges, Jorge Luis".to_string()]);
    }

    #[test]
    fn a_book_crosses_with_the_name_it_files_under() {
        let filed = |authors: &[&str]| {
            BookDto::from(Book {
                authors: authors.iter().map(|a| a.to_string()).collect(),
                ..Book::default()
            })
            .sort_author
        };
        assert_eq!(filed(&["Ursula K. Le Guin"]).as_deref(), Some("Le Guin"));
        assert_eq!(filed(&["Borges, Jorge Luis"]).as_deref(), Some("Borges"));
        assert_eq!(filed(&["Colette"]).as_deref(), Some("Colette"));
        assert_eq!(filed(&["  ", "Richard Powers"]).as_deref(), Some("Powers"));
        assert_eq!(filed(&[]), None);
        assert_eq!(filed(&[" "]), None);

        let authors = vec!["Emily St. John Mandel".to_string()];
        let (_, key_last, _) = bookmole::names::sort_key(&authors);
        let dto = BookDto::from(Book {
            authors,
            ..Book::default()
        });
        assert_eq!(
            dto.sort_author.as_deref().map(str::to_lowercase),
            Some(key_last)
        );

        let json = serde_json::to_value(&dto).unwrap();
        assert_eq!(json["sort_author"], "Mandel");
        let old: BookDto = serde_json::from_str(r#"{"title":"t"}"#).unwrap();
        assert_eq!(old.sort_author, None);
        assert!(!serde_json::to_string(&dto).unwrap().contains('\u{1}'));
    }

    #[test]
    fn a_candidate_crosses_the_seam_knowing_who_wrote_it() {
        let dto = MatchCandidateDto::from(MatchCandidate {
            book_id: 7,
            title: "Dune".into(),
            authors_display: vec!["Frank Herbert".into()],
            publish_year: Some(1965),
            score: 0.71,
            in_recently_deleted: false,
        });
        let json = serde_json::to_string(&dto).unwrap();
        let back: MatchCandidateDto = serde_json::from_str(&json).unwrap();
        assert_eq!(back, dto);
        assert_eq!(back.authors_display, ["Frank Herbert"]);
        assert_eq!(back.publish_year, Some(1965));

        let old: MatchCandidateDto =
            serde_json::from_str(r#"{"book_id":7,"title":"Dune","score":0.71}"#).unwrap();
        assert!(old.authors_display.is_empty());
        assert_eq!(old.publish_year, None);
    }

    #[test]
    fn a_zero_page_count_never_reaches_a_client_as_a_denominator() {
        let dto = BookDto::from(Book {
            current_page: Some(12),
            page_count: Some(0),
            ..Book::default()
        });
        assert_eq!(
            dto.progress,
            ProgressDto::Started {
                page: Some(12),
                of: None,
                fraction: None,
                percent: None,
                source: None,
            }
        );
    }

    #[test]
    fn an_unknown_reading_state_survives_the_wire() {
        let dto = BookDto::from(Book {
            reading_status: Some("tsundoku".into()),
            ..Book::default()
        });
        assert_eq!(
            dto.reading_state,
            Some(ReadingStateDto::Other {
                raw: "tsundoku".into()
            })
        );
        let json = serde_json::to_string(&dto).unwrap();
        let round: BookDto = serde_json::from_str(&json).unwrap();
        assert_eq!(round.reading_state, dto.reading_state);
        assert_eq!(
            Book::from(round).reading_status.as_deref(),
            Some("tsundoku")
        );
    }

    /// No reading is absence, not a state: there is no `NeverOpened` variant, since a named state
    /// gets filtered, counted and badged.
    #[test]
    fn no_reading_is_absence_rather_than_a_variant() {
        let dto = BookDto::from(Book::default());
        assert_eq!(dto.reading_state, None);
        assert_eq!(dto.progress, ProgressDto::Untouched);
    }

    #[test]
    fn a_diagnostic_keeps_its_structure_across_json() {
        let d = Diagnostic::sidecar_unparsable(
            PathBuf::from("/books/x.sdr/metadata.epub.lua"),
            &bookmole::EngineError::Sidecar("lua eval: nope".into()),
        );
        let display = d.to_string();
        let dto = DiagnosticDto::from(d);
        let json = serde_json::to_string(&dto).unwrap();
        let back: DiagnosticDto = serde_json::from_str(&json).unwrap();
        assert_eq!(back, dto);
        assert_eq!(
            back.kind,
            DiagnosticKindDto::SidecarUnparsable {
                path: "/books/x.sdr/metadata.epub.lua".into()
            }
        );
        assert_eq!(back.display, display);
    }

    #[test]
    fn a_timeout_carries_its_provider_and_its_seconds() {
        let d = Diagnostic::provider_timed_out(
            ProviderId::OpenLibrary,
            std::time::Duration::from_secs(5),
        );
        let dto = DiagnosticDto::from(d);
        assert_eq!(
            dto.kind,
            DiagnosticKindDto::ProviderTimedOut {
                provider: ProviderIdDto::OpenLibrary,
                after_secs: 5
            }
        );
        assert_eq!(dto.severity, SeverityDto::Warning);
    }

    #[test]
    fn a_closed_provider_carries_how_long_on_the_wire() {
        let d = Diagnostic::provider_rate_limited(
            ProviderId::OpenLibrary,
            std::time::Duration::from_millis(59_500),
        );
        let dto = DiagnosticDto::from(d);
        assert_eq!(
            dto.kind,
            DiagnosticKindDto::ProviderRateLimited {
                provider: ProviderIdDto::OpenLibrary,
                retry_after_secs: 60
            }
        );
        let json = serde_json::to_value(&dto).unwrap();
        assert_eq!(json["kind"], "provider_rate_limited");
    }

    #[test]
    fn a_device_state_names_itself_on_the_wire() {
        let dto = DeviceStateDto::from(DeviceState::Updated {
            new_highlights: 3,
            refreshed: 1,
        });
        let json = serde_json::to_value(&dto).unwrap();
        assert_eq!(json["state"], "updated");
        assert_eq!(json["new_highlights"], 3);
    }

    #[test]
    fn an_unknown_device_status_keeps_its_raw_string() {
        let dto = KoStatusDto::from(KoStatus::Other("tsundoku".into()));
        let json = serde_json::to_value(&dto).unwrap();
        assert_eq!(json["status"], "other");
        assert_eq!(json["raw"], "tsundoku");
    }

    #[test]
    fn a_card_carries_both_handles_across_the_seam() {
        let dto: FlashcardDto = FlashcardRow {
            id: 1,
            book_id: 4,
            highlight_id: Some(9),
            word: "middlemarch".into(),
            context: Some("Ch 1".into()),
            book_title: "Middlemarch".into(),
            exported: false,
        }
        .into();
        assert_eq!(dto.book_id, 4);
        assert_eq!(dto.highlight_id, Some(9));

        let json = serde_json::to_string(&dto).unwrap();
        assert_eq!(serde_json::from_str::<FlashcardDto>(&json).unwrap(), dto);
        assert!(json.contains(r#""book_id":4"#));
        assert!(json.contains(r#""highlight_id":9"#));
    }

    /// `highlight_id` may be absent; `book_id` may not, or an old reply would parse into a card
    /// for book 0.
    #[test]
    fn an_unanchored_card_parses_and_a_bookless_one_does_not() {
        let anchorless: FlashcardDto = serde_json::from_str(
            r#"{"id":1,"book_id":4,"word":"mot","book_title":"Middlemarch","exported":false}"#,
        )
        .unwrap();
        assert_eq!(anchorless.highlight_id, None);
        assert_eq!(anchorless.context, None);

        assert!(
            serde_json::from_str::<FlashcardDto>(
                r#"{"id":1,"word":"mot","book_title":"Middlemarch","exported":false}"#
            )
            .is_err(),
            "a card with no book is not a card, and 0 would be a lie"
        );
    }

    /// The serialized keys are asserted: a renamed field would type-check on both sides and
    /// arrive as `null`.
    #[test]
    fn a_wireless_contact_crosses_the_seam_with_its_address() {
        let reached = PairedDevice {
            device_id: "d1f0c2ae9b7645bc".into(),
            label: Some("Kindle".into()),
            token: "never-on-the-wire".into(),
            plugin_version: 2,
            installed_at: 1_745_000_000,
            last_mount_path: None,
            last_seen_at: Some(1_756_200_000),
            last_synced_at: None,
            last_wireless_at: Some(1_756_250_000),
            last_lan_addr: Some("192.0.2.63".into()),
        };
        let dto = PairedDeviceDto::from(reached);
        assert_eq!(dto.last_wireless_at, Some(1_756_250_000));
        assert_eq!(dto.last_lan_addr.as_deref(), Some("192.0.2.63"));

        let json: serde_json::Value = serde_json::to_value(&dto).unwrap();
        assert_eq!(json["last_wireless_at"], 1_756_250_000);
        assert_eq!(json["last_lan_addr"], "192.0.2.63");
        assert!(
            !serde_json::to_string(&dto)
                .unwrap()
                .contains("never-on-the-wire"),
            "the token must not ride along with the new fields"
        );

        // Absent is `null`, not a missing key, so a client can tell no row from not yet recorded.
        let quiet = PairedDeviceDto {
            last_wireless_at: None,
            last_lan_addr: None,
            ..dto
        };
        let json: serde_json::Value = serde_json::to_value(&quiet).unwrap();
        assert!(json.get("last_wireless_at").is_some_and(|v| v.is_null()));
        assert!(json.get("last_lan_addr").is_some_and(|v| v.is_null()));
    }
}

/// Why the next automatic sync is when it is.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncDueDto {
    /// No sync has ended since the library opened, or since automatic syncs started again.
    Open,
    /// Something written here has not been sent.
    LocalChanges,
    /// Nothing waits to be sent; the sync brings in what other devices sent.
    Idle,
    /// The last sync failed, and its back-off ends then.
    Retry,
    /// The server refused this device's standing (`stopped_by` says how). A `SyncNow` that
    /// succeeds, a renewal or a rejoin starts automatic syncs again. A lapse can be renewed from
    /// another device, so while one stops them a sync checks again every 15 minutes (`next_at`);
    /// any other stop has no `next_at`.
    Stopped,
}

impl From<SyncDue> for SyncDueDto {
    fn from(d: SyncDue) -> Self {
        match d {
            SyncDue::Open => SyncDueDto::Open,
            SyncDue::LocalChanges => SyncDueDto::LocalChanges,
            SyncDue::Idle => SyncDueDto::Idle,
            SyncDue::Retry => SyncDueDto::Retry,
            SyncDue::Stopped => SyncDueDto::Stopped,
        }
    }
}

/// How long automatic syncs wait after failures in a row.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncBackoffDto {
    pub failures: u32,
    pub delay_secs: u64,
}

impl From<SyncBackoff> for SyncBackoffDto {
    fn from(b: SyncBackoff) -> Self {
        SyncBackoffDto {
            failures: b.failures,
            delay_secs: b.delay.as_secs(),
        }
    }
}

/// When this device syncs next on its own, and why. Times are unix seconds.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncScheduleDto {
    /// This device's setting: false means it syncs only when asked.
    pub automatic: bool,
    /// A sync is running in this engine.
    pub running: bool,
    /// At or before now when a sync is due; `null` when automatic sync is off or stopped by
    /// anything but a lapse.
    pub next_at: Option<i64>,
    /// `null` when automatic sync is off.
    pub why: Option<SyncDueDto>,
    pub backoff: Option<SyncBackoffDto>,
    /// What stopped automatic syncs, as the error `SyncNow` answered.
    pub stopped_by: Option<ApiError>,
}

impl From<SyncSchedule> for SyncScheduleDto {
    fn from(s: SyncSchedule) -> Self {
        SyncScheduleDto {
            automatic: s.automatic,
            running: s.running,
            next_at: s.next_at,
            why: s.why.map(Into::into),
            backoff: s.backoff.map(Into::into),
            stopped_by: s.stopped_by.map(|e| EngineError::Sync(e).into()),
        }
    }
}

/// The last time a sync wrote here something a page shows.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncArrivalsDto {
    /// Differs from every mark before it; compare for equality only. `null` when no sync has
    /// written anything here, or the library does not sync.
    pub mark: Option<String>,
    /// Unix seconds.
    pub at: Option<i64>,
}

impl From<bookmole::SyncArrivals> for SyncArrivalsDto {
    fn from(a: bookmole::SyncArrivals) -> Self {
        let bookmole::SyncArrivals { mark, at } = a;
        SyncArrivalsDto { mark, at }
    }
}

/// What `SyncIfDue` did.
#[allow(clippy::large_enum_variant)]
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SyncIfDueDto {
    Ran {
        outcome: SyncOutcomeDto,
    },
    /// `next_at` is unix seconds, `null` when automatic syncs are stopped by anything but a lapse.
    NotDue {
        next_at: Option<i64>,
        why: SyncDueDto,
    },
    /// A sync is running; nothing was started.
    Running,
    /// The library does not sync, or this device syncs only when asked.
    Off,
}

impl From<SyncIfDue> for SyncIfDueDto {
    fn from(d: SyncIfDue) -> Self {
        match d {
            SyncIfDue::Ran(outcome) => SyncIfDueDto::Ran {
                outcome: (*outcome).into(),
            },
            SyncIfDue::NotDue { next_at, why } => SyncIfDueDto::NotDue {
                next_at,
                why: why.into(),
            },
            SyncIfDue::Running => SyncIfDueDto::Running,
            SyncIfDue::Off => SyncIfDueDto::Off,
        }
    }
}

/// A book in Recently deleted.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemovedBookDto {
    pub book: BookDto,
    /// When it was removed, unix seconds, by the clock of the device that removed it.
    pub removed_at: i64,
    /// When this device removes it for good, unix seconds by its own clock: 30 days after it
    /// learned of the removal or of newer work, at the first sync after that which reads the
    /// whole log (for a library that does not sync, at open or on the daemon's tick). Another
    /// device counts by its own clock and may remove it sooner; that removal then arrives here.
    pub goes_after: i64,
    /// Work on the book (a highlight, a note, a reading, a day read, a card, a copy) was written
    /// or arrived after it was removed; its 30 days started again then.
    pub newer_work: bool,
    /// A book holding work rescued from a book removed for good keeps that book's ISBN here
    /// rather than as its ISBN; restoring it makes it its ISBN again where no other book has it.
    /// `null` otherwise, and from older builds.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub held_isbn: Option<String>,
    /// The reader asked on this device for the book to go for good now, and it waits for the
    /// next sync that reads the whole log (`goes_after` is then now); false otherwise. Whether
    /// the library syncs at all is `SyncStatus`, which is `off` when it does not; there such an
    /// ask is answered at once and never waits. `null` from older builds.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub now_asked: Option<bool>,
    /// For a book holding work rescued from a book removed for good, that book's title: the work
    /// was written on a device that the device removing the book had not heard from. It is the
    /// same on every device, and kept if the book is restored. `null` for any other book, for one
    /// rescued by a build before this field, and from older builds.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub rescued_from: Option<String>,
}

impl From<bookmole::RemovedBook> for RemovedBookDto {
    fn from(r: bookmole::RemovedBook) -> Self {
        let bookmole::RemovedBook {
            book,
            removed_at,
            goes_after,
            newer_work,
            held_isbn,
            now_asked,
            rescued_from,
        } = r;
        RemovedBookDto {
            book: book.into(),
            removed_at,
            goes_after,
            newer_work,
            held_isbn,
            now_asked: Some(now_asked),
            rescued_from,
        }
    }
}

/// What the last sync that succeeded found standing: it holds until a later sync finds
/// otherwise, so it is told as the current state, never piled up per sync.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStopsDto {
    /// Unix seconds of that sync.
    pub at: i64,
    /// Reading stopped at a change a newer version of Bookmole wrote: nothing after it arrives
    /// until this one is updated.
    pub needs_update: bool,
    /// Reading stopped at a change from a device the server does not list yet; later syncs try
    /// again.
    pub blocked: bool,
    /// Why sending book files stopped for the whole library (`over_allowance`, `library_full`,
    /// ...); `null` when it did not, or that sync moved no book files.
    #[serde(default)]
    pub files_stopped: Option<FileRefusalDto>,
    /// The same for covers.
    #[serde(default)]
    pub covers_stopped: Option<FileRefusalDto>,
}

impl From<bookmole::SyncStops> for SyncStopsDto {
    fn from(s: bookmole::SyncStops) -> Self {
        let bookmole::SyncStops {
            at,
            needs_update,
            blocked,
            files_stopped,
            covers_stopped,
        } = s;
        SyncStopsDto {
            at,
            needs_update,
            blocked,
            files_stopped: files_stopped.map(Into::into),
            covers_stopped: covers_stopped.map(Into::into),
        }
    }
}

/// What a kept sync notice tells; each means what the same-named part of `SyncOutcomeDto`
/// means.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SyncToldDto {
    /// A field edited here and elsewhere at once; the newer edit was kept.
    Conflict {
        row: SyncRowDto,
        field: String,
        remote_won: bool,
    },
    /// A row from another device that could not be written yet; later syncs try again.
    Held { row: SyncRowDto },
    /// A note from another device whose path is not a markdown file inside the vault.
    RefusedNote { note_id: i64 },
    /// Another copy of this device's library syncs as this device; one copy should leave and
    /// join again.
    CopiedDevice,
    /// Two copies of another device's library sync as that one device.
    CopiedOtherDevice,
    /// A cover another device named was refused here and is never shown.
    CoverDeclined,
    /// Work on book files (`covers`: on covers) stopped short; the rows synced all the same.
    FilesFailed { covers: bool, message: String },
    /// A note's file could not be written; later syncs try again.
    NoteFileUnwritten {
        note_id: i64,
        reason: UnwrittenReasonDto,
    },
    /// Work on notes' files stopped short; the next sync carries on.
    NoteFilesFailed { message: String },
    /// A notice this build does not know.
    #[serde(other)]
    Unknown,
}

/// One thing a sync told, kept until marked seen.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncNoticeDto {
    /// Stable while kept: a sync telling the same thing again keeps the id, and gives it a
    /// greater `rev` and a new `at`.
    pub id: i64,
    /// Which telling this is; give it back with the id to mark the notice seen.
    pub rev: i64,
    /// Unix seconds of the sync that last told it.
    pub at: i64,
    pub told: SyncToldDto,
    /// The book it belongs to: as it stands now, or as it was when told if removed since.
    #[serde(default)]
    pub book: Option<SyncTitledDto>,
    /// The note it belongs to, the same way.
    #[serde(default)]
    pub note: Option<SyncTitledDto>,
    /// The book or note it belonged to when told was removed since: `book` and `note` hold
    /// their titles then.
    pub place_removed: bool,
}

impl From<bookmole::SyncNotice> for SyncNoticeDto {
    fn from(n: bookmole::SyncNotice) -> Self {
        let bookmole::SyncNotice {
            id,
            rev,
            at,
            told,
            place,
            place_removed,
        } = n;
        use bookmole::SyncTold as T;
        let told = match told {
            T::Conflict {
                row,
                field,
                remote_won,
            } => SyncToldDto::Conflict {
                row: row.into(),
                field,
                remote_won,
            },
            T::Held { row } => SyncToldDto::Held { row: row.into() },
            T::RefusedNote { note_id } => SyncToldDto::RefusedNote { note_id },
            T::CopiedHere => SyncToldDto::CopiedDevice,
            T::CopiedElsewhere => SyncToldDto::CopiedOtherDevice,
            T::CoverDeclined => SyncToldDto::CoverDeclined,
            T::FilesFailed { covers, message } => SyncToldDto::FilesFailed { covers, message },
            T::NoteFileUnwritten { note_id, reason } => SyncToldDto::NoteFileUnwritten {
                note_id,
                reason: reason.into(),
            },
            T::NoteFilesFailed { message } => SyncToldDto::NoteFilesFailed { message },
        };
        SyncNoticeDto {
            id,
            rev,
            at,
            told,
            book: place.book.map(Into::into),
            note: place.note.map(Into::into),
            place_removed,
        }
    }
}

/// A notice as it was shown, to mark it seen: `id` and `rev` as `SyncNotices` or a sync's
/// outcome gave them. One told again since has a greater `rev` and stays.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncNoticeMarkDto {
    pub id: i64,
    pub rev: i64,
}

impl From<bookmole::SyncNoticeMark> for SyncNoticeMarkDto {
    fn from(m: bookmole::SyncNoticeMark) -> Self {
        let bookmole::SyncNoticeMark { id, rev } = m;
        SyncNoticeMarkDto { id, rev }
    }
}

impl From<SyncNoticeMarkDto> for bookmole::SyncNoticeMark {
    fn from(m: SyncNoticeMarkDto) -> Self {
        let SyncNoticeMarkDto { id, rev } = m;
        bookmole::SyncNoticeMark { id, rev }
    }
}

/// A note's body with its base: what a save from it names as the text the editor was given.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BasedBodyDto {
    pub body: String,
    /// Opaque: give it back unchanged.
    pub base: String,
}

impl From<bookmole::BasedBody> for BasedBodyDto {
    fn from(b: bookmole::BasedBody) -> Self {
        let bookmole::BasedBody { body, base } = b;
        BasedBodyDto { body, base }
    }
}

/// A note's parts after a based save, and the base to save from next.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BasedNotePartsDto {
    pub parts: Vec<NotePartDto>,
    pub base: String,
}

/// An identifier as `(scheme, value)`: `doi`, `arxiv` or another scheme the engine names, the
/// value as the scheme normalises it.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentifierDto {
    pub scheme: String,
    pub value: String,
}

/// One detail of an item beyond its book's fields, by CSL variable name (`container-title`,
/// `volume`, `page`, ...). The value is plain text, or CSL-JSON text for a list of names.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemDetailDto {
    pub field: String,
    pub value: String,
}

/// A provider's record of an item, as `LookupIdentifier` found it. Sent back unchanged with
/// `SaveIdentified`.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemRecordDto {
    pub provider: ProviderIdDto,
    /// The record's identity at its provider: `doi:…`, `arxiv:…` or `isbn:…`.
    pub key: String,
    pub book: BookDto,
    /// Which provider supplied each field of `book`.
    pub claims: Vec<FieldClaimDto>,
    pub fields: Vec<ItemDetailDto>,
    /// The record's own identifiers.
    pub identifiers: Vec<IdentifierDto>,
    /// Identifiers the record names for another form of the same work (a preprint's published
    /// DOI).
    pub related: Vec<IdentifierDto>,
}

fn pairs(ids: Vec<(String, String)>) -> Vec<IdentifierDto> {
    ids.into_iter()
        .map(|(scheme, value)| IdentifierDto { scheme, value })
        .collect()
}

fn unpairs(ids: Vec<IdentifierDto>) -> Vec<(String, String)> {
    ids.into_iter().map(|i| (i.scheme, i.value)).collect()
}

impl From<bookmole::ItemRecord> for ItemRecordDto {
    fn from(r: bookmole::ItemRecord) -> Self {
        let bookmole::ItemRecord {
            provider,
            key,
            book,
            claims,
            fields,
            identifiers,
            related,
        } = r;
        ItemRecordDto {
            provider: provider.into(),
            key,
            book: book.into(),
            claims: claims.into_iter().map(Into::into).collect(),
            fields: fields
                .into_iter()
                .map(|(field, value)| ItemDetailDto { field, value })
                .collect(),
            identifiers: pairs(identifiers),
            related: pairs(related),
        }
    }
}

impl TryFrom<ItemRecordDto> for bookmole::ItemRecord {
    type Error = bookmole::EngineError;

    fn try_from(r: ItemRecordDto) -> Result<Self, Self::Error> {
        let ItemRecordDto {
            provider,
            key,
            book,
            claims,
            fields,
            identifiers,
            related,
        } = r;
        Ok(bookmole::ItemRecord {
            provider: provider.try_into()?,
            key,
            book: book.into(),
            claims: claims
                .into_iter()
                .map(FieldClaim::try_from)
                .collect::<Result<Vec<_>, _>>()?,
            fields: fields.into_iter().map(|d| (d.field, d.value)).collect(),
            identifiers: unpairs(identifiers),
            related: unpairs(related),
        })
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemResultDto {
    pub record: ItemRecordDto,
    /// The library's book for this item, where it holds one: choosing it opens rather than adds.
    #[serde(default)]
    pub shelf_id: Option<i64>,
}

/// What looking an identifier up found: at most one result. An identifier no provider knows is
/// an empty `results`, not an error; a provider that failed is in `warnings`; and where no
/// provider that could answer is enabled, `none_asked` is set.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ItemLookupDto {
    pub results: Vec<ItemResultDto>,
    pub warnings: Vec<DiagnosticDto>,
    /// Absent from an older engine's answer, and read as `false` there.
    #[serde(default)]
    pub none_asked: bool,
}

impl From<bookmole::ItemLookup> for ItemLookupDto {
    fn from(l: bookmole::ItemLookup) -> Self {
        let bookmole::ItemLookup {
            results,
            warnings,
            none_asked,
        } = l;
        ItemLookupDto {
            none_asked,
            results: results
                .into_iter()
                .map(|r| {
                    let bookmole::ItemResult { record, shelf_id } = r;
                    ItemResultDto {
                        record: record.into(),
                        shelf_id,
                    }
                })
                .collect(),
            warnings: warnings.into_iter().map(Into::into).collect(),
        }
    }
}

/// An identifier an item holds, and who said it has it.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemIdentifierDto {
    pub scheme: String,
    pub value: String,
    /// `user`, a provider (`crossref`, `arxiv`, ...), a provider's relation (`crossref-relation`)
    /// or a file (`pdf`, `epub`); text, so a source a newer engine writes still parses.
    pub source: String,
    /// Unix seconds.
    pub created_at: i64,
}

impl From<bookmole::ItemIdentifier> for ItemIdentifierDto {
    fn from(i: bookmole::ItemIdentifier) -> Self {
        let bookmole::ItemIdentifier {
            scheme,
            value,
            source,
            created_at,
        } = i;
        ItemIdentifierDto {
            scheme,
            value,
            source,
            created_at,
        }
    }
}

/// One detail of an item as stored, and who supplied it.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemFieldDto {
    /// A CSL variable name.
    pub field: String,
    pub value: String,
    /// `user` or a provider; text, so a source a newer engine writes still parses.
    pub source: String,
    /// Unix seconds.
    pub fetched_at: i64,
}

impl From<bookmole::ItemField> for ItemFieldDto {
    fn from(f: bookmole::ItemField) -> Self {
        let bookmole::ItemField {
            field,
            value,
            source,
            fetched_at,
        } = f;
        ItemFieldDto {
            field,
            value,
            source,
            fetched_at,
        }
    }
}

/// One end of the tie between a part and the book it is a part of: the book at the other end, and
/// what was said of the part's place.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemPartDto {
    /// The part where a book's parts were asked for; the whole where a part's wholes were.
    pub book: BookDto,
    /// The part's place among the whole's parts, where one was given. Two parts may hold the
    /// same place; the list's order is the order to show.
    pub position: Option<i64>,
    /// Where in the whole the part sits, as printed: `98-118`, `xi-xiv`.
    pub locator: Option<String>,
    /// `user` or a provider; text, so a source a newer engine writes still parses.
    pub source: String,
}

impl From<bookmole::RelatedItem> for ItemPartDto {
    fn from(r: bookmole::RelatedItem) -> Self {
        let bookmole::RelatedItem { book, tie } = r;
        let bookmole::ItemPart {
            book_id: _,
            position,
            locator,
            source,
            created_at: _,
        } = tie;
        ItemPartDto {
            book: book.into(),
            position,
            locator,
            source,
        }
    }
}

/// The format a bibliography is written in.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BibliographyFormatDto {
    /// A `.bib` file as BibLaTeX and Pandoc read it.
    Biblatex,
    /// A CSL-JSON array.
    CslJson,
}

impl From<BibliographyFormatDto> for bookmole::cite::BibliographyFormat {
    fn from(f: BibliographyFormatDto) -> Self {
        match f {
            BibliographyFormatDto::Biblatex => bookmole::cite::BibliographyFormat::BibLatex,
            BibliographyFormatDto::CslJson => bookmole::cite::BibliographyFormat::CslJson,
        }
    }
}

/// The key a book is cited by in an export.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiteKeyDto {
    pub book_id: i64,
    pub key: String,
    /// The book holds no key: this one was made from its author, year and title.
    pub generated: bool,
    /// Another book holds or was given the same key, so one of them carries a number.
    pub clashed: bool,
}

impl From<bookmole::cite::CiteKey> for CiteKeyDto {
    fn from(k: bookmole::cite::CiteKey) -> Self {
        let bookmole::cite::CiteKey {
            book_id,
            key,
            generated,
            clashed,
        } = k;
        CiteKeyDto {
            book_id,
            key,
            generated,
            clashed,
        }
    }
}

/// A bibliography as text, and the key of each book in it, in the order written.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BibliographyDto {
    pub text: String,
    pub keys: Vec<CiteKeyDto>,
}

impl From<bookmole::cite::Bibliography> for BibliographyDto {
    fn from(b: bookmole::cite::Bibliography) -> Self {
        let bookmole::cite::Bibliography { text, keys } = b;
        BibliographyDto {
            text,
            keys: keys.into_iter().map(Into::into).collect(),
        }
    }
}

/// A book's marked passages as Markdown with Pandoc citations.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotesDto {
    pub markdown: String,
    /// The books the Markdown cites, first cited first: the book itself, and any part of it a
    /// passage's page falls in. A bibliography of these ids resolves every citation.
    pub cited: Vec<CiteKeyDto>,
    /// The highlights left out because no words were read under them.
    pub without_words: Vec<i64>,
}

impl From<bookmole::cite::Quotes> for QuotesDto {
    fn from(q: bookmole::cite::Quotes) -> Self {
        let bookmole::cite::Quotes {
            markdown,
            cited,
            without_words,
        } = q;
        QuotesDto {
            markdown,
            cited: cited.into_iter().map(Into::into).collect(),
            without_words,
        }
    }
}

/// A record a provider offered for an item whose file did not bear it out, not dismissed.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemSuggestionDto {
    pub id: i64,
    pub book_id: i64,
    /// Text, so a provider a newer engine names still parses.
    pub provider: String,
    pub key: String,
    /// Unix seconds.
    pub found_at: i64,
    /// The record offered; `null` where a newer build kept it in a form this one cannot read.
    #[serde(default)]
    pub record: Option<ItemRecordDto>,
}

impl From<bookmole::ItemSuggestion> for ItemSuggestionDto {
    fn from(s: bookmole::ItemSuggestion) -> Self {
        let record = s.record().ok().map(Into::into);
        let bookmole::ItemSuggestion {
            id,
            book_id,
            provider,
            key,
            record: _,
            found_at,
        } = s;
        ItemSuggestionDto {
            id,
            book_id,
            provider,
            key,
            found_at,
            record,
        }
    }
}

/// What one pass of `IdentifyPending` did.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IdentifyReportDto {
    /// Items that took a provider's record as theirs.
    pub identified: i64,
    /// Items offered a record whose title is not one their file states.
    pub suggested: i64,
    /// Items given the kind `book` for their EPUB.
    pub kinds: i64,
    /// Providers that failed; what they were asked about is asked again by a later pass.
    pub warnings: Vec<DiagnosticDto>,
}

impl From<bookmole::IdentifyReport> for IdentifyReportDto {
    fn from(r: bookmole::IdentifyReport) -> Self {
        let bookmole::IdentifyReport {
            identified,
            suggested,
            kinds,
            warnings,
        } = r;
        let count = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
        IdentifyReportDto {
            identified: count(identified.len()),
            suggested: count(suggested.len()),
            kinds: count(kinds),
            warnings: warnings.into_iter().map(Into::into).collect(),
        }
    }
}

/// Where a highlight sits in its file, in the unit its source stores, never converted.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighlightPositionDto {
    pub highlight_id: i64,
    #[serde(default)]
    pub page: Option<i64>,
    /// A unit this build does not know reads as `other`; in a build before `other`, as `null`.
    #[serde(default, deserialize_with = "known_or_none")]
    pub pos_kind: Option<PosKindDto>,
    /// The start: an xpointer, a CFI, a location, or for `pdf_rect` `p{page}:{tag}:{numbers}`,
    /// the marked quads or rectangle in PDF points.
    #[serde(default)]
    pub pos0: Option<String>,
}

/// A value a client's build can read, or `None` where it names something newer.
fn known_or_none<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let raw = Option::<serde_json::Value>::deserialize(d)?;
    Ok(raw.and_then(|v| serde_json::from_value(v).ok()))
}

impl From<bookmole::HighlightPosition> for HighlightPositionDto {
    fn from(p: bookmole::HighlightPosition) -> Self {
        let bookmole::HighlightPosition {
            highlight_id,
            page,
            pos_kind,
            pos0,
        } = p;
        HighlightPositionDto {
            highlight_id,
            page,
            pos_kind: pos_kind.map(Into::into),
            pos0,
        }
    }
}

/// What a permanent reference names.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefKindDto {
    Item,
    Passage,
    Note,
    List,
}

impl From<RefKindDto> for bookmole::refs::RefKind {
    fn from(k: RefKindDto) -> Self {
        match k {
            RefKindDto::Item => bookmole::refs::RefKind::Item,
            RefKindDto::Passage => bookmole::refs::RefKind::Passage,
            RefKindDto::Note => bookmole::refs::RefKind::Note,
            RefKindDto::List => bookmole::refs::RefKind::List,
        }
    }
}

/// A place inside a note, from a URI's `#...`.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum FragmentDto {
    /// `#Heading`: the heading's text, decoded.
    Heading(String),
    /// `#^block-id`: the block id, without the caret.
    Block(String),
}

impl From<bookmole::refs::Fragment> for FragmentDto {
    fn from(f: bookmole::refs::Fragment) -> Self {
        match f {
            bookmole::refs::Fragment::Heading(h) => FragmentDto::Heading(h),
            bookmole::refs::Fragment::Block(b) => FragmentDto::Block(b),
        }
    }
}

/// What a reference or `bookmole://` URI names in this library.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedRefDto {
    /// `item`, `passage`, `note`, `list`, or a kind a newer build names. `null` for a bare
    /// reference this library holds nothing for.
    #[serde(default)]
    pub kind: Option<String>,
    /// The row it names here; `null` when there is none (yet: it may not have synced).
    #[serde(default)]
    pub id: Option<i64>,
    #[serde(default)]
    pub fragment: Option<FragmentDto>,
    pub exists: bool,
}

impl From<bookmole::refs::ResolvedRef> for ResolvedRefDto {
    fn from(r: bookmole::refs::ResolvedRef) -> Self {
        let exists = r.exists();
        let bookmole::refs::ResolvedRef { kind, id, fragment } = r;
        ResolvedRefDto {
            kind: kind.map(|k| k.as_str().to_owned()),
            id,
            fragment: fragment.map(Into::into),
            exists,
        }
    }
}

/// Where a passage sits in its file, by the unit of its position; see `docs/anchors.md`.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "form", rename_all = "snake_case")]
pub enum AnchorDto {
    /// KOReader's xpointers of the first and last character.
    KoreaderXpointer {
        start: String,
        #[serde(default)]
        end: Option<String>,
    },
    /// KOReader's first and last point in a document it pages (PDF, DjVu): the page from 1, and
    /// the point in the page's own units from the top left of the page as drawn. `turn` is as
    /// KOReader wrote it, where it wrote one other than 0; see `docs/anchors.md`.
    KoreaderPage {
        start: PagePointDto,
        #[serde(default)]
        end: Option<PagePointDto>,
    },
    EpubCfi {
        cfi: String,
    },
    KindleLocation {
        start: i64,
        #[serde(default)]
        end: Option<i64>,
    },
    /// Rectangles on a PDF page, each `[x0, y0, x1, y1]`. In `frame` `pdf` they are points in
    /// the file's own space, `y` upward; in `page`, fractions of the page as shown (after its
    /// crop and rotation) from its top-left corner.
    Pdf {
        page: i64,
        frame: String,
        rects: Vec<[f64; 4]>,
    },
    /// A position this build cannot read: its unit, if any, and the columns as stored.
    Unknown {
        #[serde(default)]
        kind: Option<String>,
        #[serde(default)]
        pos0: Option<String>,
        #[serde(default)]
        pos1: Option<String>,
    },
}

/// A point on a page KOReader pages.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PagePointDto {
    pub page: i64,
    pub x: f64,
    pub y: f64,
    #[serde(default)]
    pub turn: Option<i64>,
}

impl From<bookmole::anchor::PagePoint> for PagePointDto {
    fn from(p: bookmole::anchor::PagePoint) -> Self {
        PagePointDto {
            page: i64::from(p.page),
            x: p.x,
            y: p.y,
            turn: p.turn,
        }
    }
}

impl From<bookmole::anchor::Anchor> for AnchorDto {
    fn from(a: bookmole::anchor::Anchor) -> Self {
        use bookmole::anchor::Anchor as A;
        match a {
            A::KoreaderXpointer { start, end } => AnchorDto::KoreaderXpointer { start, end },
            A::EpubCfi { cfi } => AnchorDto::EpubCfi { cfi },
            A::KindleLocation { start, end } => AnchorDto::KindleLocation {
                start: i64::try_from(start).unwrap_or(i64::MAX),
                end: end.map(|e| i64::try_from(e).unwrap_or(i64::MAX)),
            },
            A::KoreaderPage { start, end } => AnchorDto::KoreaderPage {
                start: start.into(),
                end: end.map(Into::into),
            },
            A::Pdf { page, frame, rects } => AnchorDto::Pdf {
                page: i64::from(page),
                frame: frame.as_str().to_owned(),
                rects: rects.iter().map(|r| [r.x0, r.y0, r.x1, r.y1]).collect(),
            },
            A::Unknown { kind, pos0, pos1 } => AnchorDto::Unknown { kind, pos0, pos1 },
        }
    }
}

/// One passage whole. `text`, `annotation` and `origin_note` are the reader's own: never log
/// them.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PassageDto {
    pub id: i64,
    /// Its `bookmole://passage/...` URI, when something has asked for one (`EnsureRef`); reading
    /// a passage never makes one.
    #[serde(default, rename = "ref")]
    pub reference: Option<String>,
    /// `null` only for a passage whose item was removed while it was read.
    #[serde(default)]
    pub book: Option<BookFaceDto>,
    pub text: String,
    #[serde(default)]
    pub page: Option<i64>,
    /// The page as the document numbers it (`xiv`, `1234`), which a citation gives; `page` is
    /// the page's position in the file. Absent where the source gave no label.
    #[serde(default)]
    pub page_label: Option<String>,
    #[serde(default)]
    pub chapter: Option<String>,
    /// `null` for a passage with no position, and in a client's build for a form it does not
    /// know.
    #[serde(default, deserialize_with = "known_or_none")]
    pub anchor: Option<AnchorDto>,
    /// What kind of mark it is; absent where the source did not say, or names a kind a client's
    /// build is too old to read.
    #[serde(default, deserialize_with = "known_or_none")]
    pub mark: Option<HighlightMarkDto>,
    /// The app that made it, as stored: `koreader`, `apple_books`, `preview`, `kindle`,
    /// `kindle_app`, `zotero`, `user`, or a word a newer build wrote.
    pub origin: String,
    /// As the source named it; `null` where it named none.
    #[serde(default)]
    pub colour: Option<String>,
    #[serde(default)]
    pub annotation: Option<String>,
    /// The note the source carried with it.
    #[serde(default)]
    pub origin_note: Option<String>,
    /// Unix seconds: the source's own stamp, else when Bookmole stored the passage. A KOReader or
    /// Kindle stamp has no zone and is the reader's clock read as if in UTC.
    pub marked_at: i64,
}

impl From<bookmole::passage::Passage> for PassageDto {
    fn from(p: bookmole::passage::Passage) -> Self {
        let bookmole::passage::Passage {
            id,
            reference,
            book,
            text,
            page,
            page_label,
            chapter,
            anchor,
            mark,
            origin,
            colour,
            annotation,
            origin_note,
            marked_at,
        } = p;
        PassageDto {
            id,
            reference: reference.map(|r| {
                bookmole::refs::EntityUri::new(bookmole::refs::RefKind::Passage, r).to_string()
            }),
            book: book.map(Into::into),
            text,
            page,
            page_label,
            chapter,
            anchor: anchor.map(Into::into),
            mark: mark.map(Into::into),
            origin,
            colour,
            annotation,
            origin_note,
            marked_at,
        }
    }
}

/// How a link is written in a note: `[[...]]`, `![[...]]` or `![...](bookmole://...)`,
/// `[...](bookmole://...)`, or a word a newer build stored.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkFormDto {
    Wikilink,
    Embed,
    Uri,
    /// A word this build does not know, as it was stored.
    #[serde(untagged)]
    Other(String),
}

impl From<bookmole::links::LinkForm> for LinkFormDto {
    fn from(f: bookmole::links::LinkForm) -> Self {
        use bookmole::links::LinkForm as F;
        match f {
            F::Wikilink => LinkFormDto::Wikilink,
            F::Embed => LinkFormDto::Embed,
            F::Uri => LinkFormDto::Uri,
            F::Other(word) => LinkFormDto::Other(word),
        }
    }
}

/// Bytes of a note's body, from `start` up to `end`.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteSpanDto {
    pub start: i64,
    pub end: i64,
}

impl From<std::ops::Range<usize>> for ByteSpanDto {
    fn from(r: std::ops::Range<usize>) -> Self {
        ByteSpanDto {
            start: i64::try_from(r.start).unwrap_or(i64::MAX),
            end: i64::try_from(r.end).unwrap_or(i64::MAX),
        }
    }
}

/// What a link reaches in this library.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkTargetDto {
    pub kind: RefKindDto,
    pub id: i64,
}

impl From<bookmole::refs::RefKind> for RefKindDto {
    fn from(k: bookmole::refs::RefKind) -> Self {
        match k {
            bookmole::refs::RefKind::Item => RefKindDto::Item,
            bookmole::refs::RefKind::Passage => RefKindDto::Passage,
            bookmole::refs::RefKind::Note => RefKindDto::Note,
            bookmole::refs::RefKind::List => RefKindDto::List,
        }
    }
}

/// One link in a note's body. `docs/links.md` describes the forms.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodyLinkDto {
    /// The note it is written in.
    pub from_note_id: i64,
    /// Its place among that note's links, from 0, in body order.
    pub ordinal: i64,
    pub form: LinkFormDto,
    /// The note title a wikilink names, as written. `null` for a `bookmole://` link, and for
    /// `[[#Heading]]`, which names a place in its own note.
    #[serde(default)]
    pub target_title: Option<String>,
    /// What a `bookmole://` link names: `item`, `passage`, `note`, `list` or a kind a newer
    /// build names; for `[[Title#^p-<ref>]]` and `bookmole://note/<note>#^p-<ref>`, `passage`.
    #[serde(default)]
    pub target_kind: Option<String>,
    /// The reference it names, canonical where it reads as one, else as written.
    #[serde(default)]
    pub target_ref: Option<String>,
    /// For `bookmole://note/<note>#^p-<ref>`, the note's reference as written; the passage is
    /// `target_ref`.
    #[serde(default)]
    pub note_ref: Option<String>,
    #[serde(default)]
    pub fragment: Option<FragmentDto>,
    /// Where it sits in its note's body; `null` only while a library upgraded from an earlier
    /// version has not read the note's links again.
    #[serde(default)]
    pub span: Option<ByteSpanDto>,
    /// The note it reaches: by title, by a note reference, or its own note for `[[#Heading]]`.
    #[serde(default)]
    pub to_note_id: Option<i64>,
    /// What it names, resolved here: for a wikilink the note, for a `bookmole://` link (or a
    /// passage block) what the reference names. `null` while that is not here (yet).
    #[serde(default)]
    pub resolved: Option<LinkTargetDto>,
    /// For a `#^block` fragment, where that block sits in the body of the note reached.
    #[serde(default)]
    pub block_span: Option<ByteSpanDto>,
}

impl From<bookmole::storage::BodyLink> for BodyLinkDto {
    fn from(l: bookmole::storage::BodyLink) -> Self {
        let bookmole::storage::BodyLink {
            from_note,
            ordinal,
            form,
            title,
            target,
            note_ref,
            fragment,
            span,
            note_id,
            resolved,
            block_span,
        } = l;
        let (target_kind, target_ref) = match target {
            Some(t) => (Some(t.kind), Some(t.reference)),
            None => (None, None),
        };
        BodyLinkDto {
            from_note_id: from_note,
            ordinal,
            form: form.into(),
            target_title: title,
            target_kind,
            target_ref,
            note_ref,
            fragment: fragment.map(Into::into),
            span: span.map(Into::into),
            to_note_id: note_id,
            resolved: resolved.map(|(kind, id)| LinkTargetDto {
                kind: kind.into(),
                id,
            }),
            block_span: block_span.map(Into::into),
        }
    }
}

/// A link that reaches something, and the note it is written in.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BacklinkDto {
    pub note: NoteDto,
    pub link: BodyLinkDto,
}

impl From<bookmole::storage::Backlink> for BacklinkDto {
    fn from(b: bookmole::storage::Backlink) -> Self {
        BacklinkDto {
            note: b.note.into(),
            link: b.link.into(),
        }
    }
}
