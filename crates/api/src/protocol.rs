//! Request, response and envelope types for the newline-delimited JSON wire.
//! Transports only move bytes; no code outside this crate branches on the method.

use serde::{Deserialize, Serialize};

use crate::dto::*;
use crate::error::ApiError;
use crate::event_dto::*;
use crate::query_dto::*;

/// Bumped when an existing request's fields or meaning change, or a request is removed. A new
/// request does not bump it.
pub const API_VERSION: u32 = 3;

/// The build, for a human reading a log. Never branch on it.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// One call. Every variant maps to exactly one [`crate::Api`] method.
#[allow(clippy::large_enum_variant)]
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Request {
    ApiVersion,
    Paths,
    LibraryLocation,
    GoogleApiKey,
    SetGoogleApiKey {
        #[serde(default)]
        key: Option<String>,
    },
    VerifyGoogleKey {
        key: String,
    },

    Search {
        request: SearchRequestDto,
    },
    LookupIsbn {
        isbn: String,
    },
    /// `LookupIsbn` answered as a search outcome: at most one result, the same book, with the
    /// per-field `claims` to send back with `SaveSearchResult` or `AddSearchResultToList`, the
    /// library's copy in `shelf_id`, and any provider that failed in `warnings`. An ISBN no provider
    /// knows is an empty `results`, not an error. Answered with `SearchOutcome`.
    LookupIsbnResult {
        isbn: String,
    },

    /// Saves `book` and answers the stored book with `Book`. A book is found by one of its ISBNs,
    /// else by its `id`, and is new only when neither finds one. To edit a stored book, send back
    /// the `BookDto` the API answered with its `id` and `created_at` as they came: once a book
    /// goes, a new book may take its id, and then only a record with the new book's `created_at`
    /// is saved into it. A record of a book that sync has since joined to another is saved into
    /// the book it became; any other record of an id that went is saved as a new book, and so is
    /// a record whose `created_at` two books that held its id had (books made in one second, or,
    /// since a Goodreads import dates books by the day they were added, on one day there). Send
    /// no `id` for a new book. A `kind` other than the one the book shows is the reader's act, as
    /// `SetItemKind` is, so a copy read before the kind changed (here or on another device) says
    /// its old kind again as the reader's. The kind the book shows, or none, changes nothing.
    SaveBook {
        book: BookDto,
    },
    /// Save a search result as `save_book` does, recording each field in `claims` as supplied by its
    /// provider. Send the result's `book` and `claims` as search returned them; a field the user
    /// owns keeps its value. Refused with `invalid_input` when a claim names a field no provider
    /// supplies, or one field twice. A client that edits a field before saving drops its claim.
    SaveSearchResult {
        book: BookDto,
        claims: Vec<FieldClaimDto>,
    },
    ListBooks {
        /// Negative is no limit.
        limit: i64,
        #[serde(default)]
        sort: BookSortDto,
        /// Rows to skip. An offset, not a cursor: two sorts have no cursor key in the database.
        #[serde(default)]
        offset: i64,
        #[serde(default)]
        filter: Option<BookFilterDto>,
    },
    CountBooks {
        #[serde(default)]
        filter: Option<BookFilterDto>,
    },
    /// Highlight, note and owned-file counts for a page of books; one row per id, in the order asked.
    BookSummaries {
        book_ids: Vec<i64>,
    },
    GetBook {
        id: i64,
    },
    ResolveBooks {
        selector: String,
    },
    BookTags {
        book_id: i64,
    },
    /// Ask the providers about a book already in the library. No bulk form.
    EnrichBook {
        book_id: i64,
    },
    /// Record user-entered fields. Sets and cannot clear; written fields are stamped `user` and
    /// held against provider merges.
    SetBookFields {
        book_id: i64,
        fields: BookDto,
    },
    /// Where each field of a book came from, and when. An absent field is unclaimed.
    FieldProvenance {
        book_id: i64,
    },
    CurrentlyReading {
        limit: i64,
    },
    /// Removes a book for good now, ending its 30 days in Recently deleted; a book in the
    /// library goes to Recently deleted first. It goes by the same removal as a book whose 30
    /// days are over: where the library syncs, only right after a sync that read the whole log,
    /// so this syncs first and again after. Its highlights, readings, copies, cards and list
    /// places go on every device; its notes stay, with no book, their files untouched; no file is
    /// deleted from disk (stored files stay as files of no book, `UnreferencedStoredFiles`; the
    /// content store's, `LeftBookFiles`). Answered with `RemovedNow`, or `not_found`. A reader
    /// removing a book asks `RemoveBook`, which keeps it in Recently deleted. A frontend offering
    /// "remove now" on a book in Recently deleted asks `RemoveForGood`, which never removes a
    /// book that is back in the library. (Before API version 3 this deleted at once, removing the
    /// content store's files, and answered `Unit`.)
    DeleteBook {
        id: i64,
    },
    FetchCover {
        book_id: i64,
    },
    /// Fold book `src` into book `dst`: `dst`'s details win and `src`'s fill its gaps; highlights,
    /// notes, readings, copies and everything else of the two move to one. The report's `remains`
    /// is the book that remains, which may be either: every device folding the same two removes
    /// the same row. A field the fold changes beats an edit to it that another device made before
    /// hearing of the fold, which must be made again; an edit made after it stands. The book that
    /// remains is in the library, even when both were in Recently deleted.
    MergeBooks {
        src: i64,
        dst: i64,
    },

    ListReadings {
        book_id: i64,
    },
    ListReadingRows {
        /// Negative is no limit.
        limit: i64,
        #[serde(default)]
        sort: ReadingSortDto,
        #[serde(default)]
        offset: i64,
        #[serde(default)]
        filter: Option<ReadingFilterDto>,
    },
    CountReadings {
        #[serde(default)]
        filter: Option<ReadingFilterDto>,
    },
    /// Years in which the matching readings ended, newest first, and whether any is still open.
    ReadingYears {
        #[serde(default)]
        filter: Option<ReadingFilterDto>,
    },
    GetReading {
        id: i64,
    },
    ActiveReading {
        book_id: i64,
    },
    UpdateProgress {
        book_id: i64,
        #[serde(default)]
        page: Option<i64>,
        #[serde(default)]
        finished: Option<bool>,
    },
    Reread {
        book_id: i64,
    },
    /// Finish the book's open read on `finished_on` (`YYYY-MM-DD`, UTC; absent is now). Refused with
    /// `invalid_input` when no read is open or the day is before the start or in the future.
    FinishReading {
        book_id: i64,
        #[serde(default)]
        finished_on: Option<String>,
    },
    /// Put the book's open read down: it stays open and in the book's reads, marked `abandoned` with
    /// `put_down_at`, and leaves currently-reading, reading-now and the timeline. Refused with
    /// `invalid_input` unless the open read is in state `reading`.
    PutDownReading {
        book_id: i64,
    },
    /// Pick a put-down read back up: `reading` again, `put_down_at` cleared. Refused with
    /// `invalid_input` when the open read is not put down.
    PickUpReading {
        book_id: i64,
    },
    /// Set the edition's page count, stamped `user`; refused below 1.
    SetPageCount {
        book_id: i64,
        page_count: i64,
    },

    ListHighlights {
        book_id: i64,
    },
    HighlightsForReading {
        reading_id: i64,
    },
    CardPassage {
        reading_id: i64,
    },
    /// Choose a reading's card passage, or clear it with a `null` `highlight_id`.
    /// Must be one of `CardPassageCandidates`, else `InvalidInput`.
    SetCardPassage {
        reading_id: i64,
        #[serde(default)]
        highlight_id: Option<i64>,
    },
    /// Highlights of the book attributed to this reading or to none: exactly what `SetCardPassage`
    /// accepts.
    CardPassageCandidates {
        reading_id: i64,
    },
    /// Writes whatever the annotation holds now. Unsafe across a sync for an editor that was
    /// open meanwhile: it saves with `SetAnnotationFrom`.
    SetAnnotation {
        highlight_id: i64,
        #[serde(default)]
        annotation: Option<String>,
    },
    /// The reader's other annotations of one highlight, oldest first. `not_found` for no highlight.
    AnnotationAlternatives {
        highlight_id: i64,
    },
    /// Every alternative annotation of a book's highlights in one answer, ordered by highlight; a
    /// highlight with none is absent. For a screen of a book's passages.
    BookAnnotationAlternatives {
        book_id: i64,
    },
    /// Show this alternative as the annotation. The annotation it replaces, if any, becomes an
    /// alternative, so nothing is lost. `not_found` when the highlight holds no such alternative.
    PromoteAnnotationAlternative {
        highlight_id: i64,
        text: String,
    },
    /// Remove one alternative annotation; removing one already gone is not an error. Clearing the
    /// shown annotation is `SetAnnotation` with a `null` annotation.
    RemoveAnnotationAlternative {
        highlight_id: i64,
        text: String,
    },

    /// A book in Recently deleted that the file is (by its ISBN, by the file itself, or by title
    /// and author) is brought back with all it had, rather than a second book being made.
    ImportEpub {
        path: String,
    },
    /// A book in Recently deleted that the file matches is brought back with all it had. Taken:
    /// PDF, EPUB (and `kepub`), MOBI, PRC, AZW, AZW3, KFX, DjVu (`djvu`, `djv`), FB2, LIT, CBZ
    /// and CBR, by extension in any case; a `kepub` is read as an EPUB. Any other file, or an
    /// empty one, is `invalid_input`, its message naming the file, and nothing is written.
    ImportFile {
        path: String,
        /// Create a book even over a near-miss candidate; otherwise an ambiguous file is `Unmatched` and
        /// nothing is written.
        #[serde(default)]
        new: bool,
    },
    AddFileToBook {
        book_id: i64,
        path: String,
    },
    IdentifyFile {
        path: String,
    },
    /// Paths as the book files they hold: files pass through, folders are walked (bounded),
    /// calibre libraries are named, not walked. Writes nothing.
    ExpandBookPaths {
        paths: Vec<String>,
    },
    BookFiles {
        book_id: i64,
    },
    /// The chapter list, read from the owned epub on every call and stored nowhere.
    TableOfContents {
        book_id: i64,
    },
    FilePath {
        sha256: String,
    },
    RemoveFile {
        sha256: String,
    },

    ImportKoreader {
        path: String,
        #[serde(default)]
        dry_run: bool,
    },
    PullBookFromSidecar {
        path: String,
    },
    SidecarCandidates {
        path: String,
    },
    LinkSidecar {
        path: String,
        book_id: i64,
    },

    CandidateMounts,
    IsKoreaderMount {
        path: String,
    },
    ScanDevice {
        root: String,
    },
    SyncDevice {
        paths: Vec<String>,
    },
    PluginStatus {
        mount: String,
    },
    /// Install or upgrade the plugin and pair with the reader. Explicit act only: never call it on a
    /// mount event.
    InstallPlugin {
        mount: String,
    },
    UninstallPlugin {
        mount: String,
    },
    PairedDevices,
    /// Forget a pairing without the reader: drops our row only. `false` means no such pairing.
    ForgetDevice {
        device_id: String,
    },
    /// Name a reader. An empty or whitespace-only `label` clears the name; `false` means no such
    /// pairing.
    RenameDevice {
        device_id: String,
        label: String,
    },
    /// Bring across everything one mounted reader has to offer, rescanning the mount.
    /// Does not import measured reading time; see `ImportDeviceStatistics`.
    SyncMount {
        mount: String,
    },

    ListenerStatus,
    /// Open the wireless listener for `minutes`: absent is five, `Some(0)` is until stopped.
    /// Closes after the first completed push. Explicit act only: never call it on startup.
    StartListening {
        #[serde(default)]
        minutes: Option<u32>,
    },
    StopListening,
    /// Fetch from a paired reader whose own window is open; needs no `StartListening`.
    /// Refused with `wireless_refused` when nothing answers. Replies with one report per sidecar.
    PullFromReader {
        device_id: String,
    },
    /// Pair with a reader over wifi using the code it shows (case, spaces and hyphens ignored).
    /// `code` is a secret: never log or keep it. `host` is an optional extra address to try.
    /// Refused with `wireless_refused`; a wrong code and no reader in reach look the same.
    PairWithReader {
        code: String,
        #[serde(default)]
        host: Option<String>,
    },

    /// Measured reading time from the device's `statistics.sqlite3`; never part of a device sync.
    ImportDeviceStatistics {
        mount: String,
    },

    /// Rebuild the activity log from stored highlights, notes and readings. Idempotent; no importer
    /// calls it.
    RefillReadingEvents,
    ReadingEvents {
        book_id: i64,
    },
    /// Both ends inclusive, `YYYY-MM-DD`. An inverted range is `InvalidInput`.
    ActivitySummary {
        from: String,
        to: String,
    },
    ActivityByDay {
        from: String,
        to: String,
    },
    /// The period by month; only months with an event, edge months clipped to the range.
    /// Not derivable from `ActivityByDay`: null minutes and distinct books do not sum.
    ActivityByMonth {
        from: String,
        to: String,
    },

    /// Unshown moments, newest first. Poll it; there is no push. `limit` takes from the newest end.
    PendingMoments {
        #[serde(default)]
        limit: Option<i64>,
    },
    /// Record that a moment was surfaced. Idempotent; an unknown kind in `id` is `InvalidInput`.
    AcknowledgeMoment {
        id: String,
    },

    CreateNote {
        note: NewNoteDto,
    },
    /// Notes, newest first, for one book, one reading or the whole vault. Absent `limit` is every note.
    /// `book_id` and `reading_id` are alternatives: sending both is `InvalidInput`.
    ListNotes {
        #[serde(default)]
        book_id: Option<i64>,
        #[serde(default)]
        reading_id: Option<i64>,
        #[serde(default)]
        limit: Option<i64>,
    },
    /// Notes and highlights matching one query as a single ranked list. `source` narrows the indexes
    /// (absent is both), `book_id` narrows to one book (absent is the library); an empty query is no
    /// hits.
    SearchMarks {
        query: String,
        #[serde(default)]
        source: Option<SearchSourceDto>,
        #[serde(default)]
        book_id: Option<i64>,
        limit: i64,
    },
    /// One note; its `body_base` is filled, for an editor that saves from it.
    GetNote {
        id: i64,
    },
    /// One older note to offer back today, or `null`. `today` is the caller's local `YYYY-MM-DD`.
    ResurfaceNote {
        today: String,
    },
    /// One older passage to offer back today, or `null`; same rule and `today` as `ResurfaceNote`.
    ResurfacePassage {
        today: String,
    },
    NoteForReading {
        reading_id: i64,
        kind: NoteKindDto,
    },
    NotePath {
        note_id: i64,
    },
    NoteBody {
        note_id: i64,
    },
    /// Replaces a note's body whatever its file holds now. Unsafe across a sync: an editor open
    /// while another device's text arrives in the file writes over it, and no conflict is
    /// recorded. Refused with `changed_since_read` only while that text is not in the file yet, or
    /// when the file changes during the write.
    /// An editor saves with `UpdateNoteBodyFrom`.
    UpdateNoteBody {
        note_id: i64,
        body: String,
    },
    DeleteNote {
        note_id: i64,
    },
    RefreshNoteFromDisk {
        note_id: i64,
    },
    OutgoingLinks {
        note_id: i64,
    },
    Backlinks {
        note_id: i64,
    },
    /// Both directions of a note's links with the other note's book face and, for incoming links,
    /// the holding paragraph. Incoming first, then outgoing in body order; self-links excluded.
    LinkContexts {
        note_id: i64,
    },

    /// A page of note rows by `latest_part_at` DESC then id DESC. `kinds` absent is every kind;
    /// `until` (unix seconds, exclusive) bounds the latest part. `book_id` and `reading_id` are
    /// alternatives (both is `invalid_input`). A negative `limit` is no limit.
    ListNoteRows {
        #[serde(default)]
        kinds: Option<Vec<NoteKindDto>>,
        #[serde(default)]
        book_id: Option<i64>,
        #[serde(default)]
        reading_id: Option<i64>,
        #[serde(default)]
        ids: Option<Vec<i64>>,
        #[serde(default)]
        until: Option<i64>,
        limit: i64,
    },
    NotePeriods,
    /// The threads holding at least one of `note_ids`, newest member first. `since` (unix seconds)
    /// is what `joined` counts from.
    ThreadsFor {
        note_ids: Vec<i64>,
        #[serde(default)]
        since: Option<i64>,
    },
    /// Every wikilink written in these notes, newest source first, body order
    /// within one.
    LinksFromNotes {
        note_ids: Vec<i64>,
    },
    NoteGraph {
        scope: GraphScopeDto,
    },
    NoteParts {
        note_id: i64,
    },
    /// Append a dated part; answers every part after the append. Refuses an
    /// empty body and a body holding a part marker line (`invalid_input`), and
    /// answers `changed_since_read` as `UpdateNoteBody` does.
    ContinueNote {
        note_id: i64,
        body: String,
        #[serde(default)]
        page: Option<i64>,
    },
    /// Rewrite part `n` (1-based) and nothing else — markers untouched.
    /// `UpdateNoteBody` still means the whole raw body, markers included. Unsafe across a sync
    /// as `UpdateNoteBody` is, and refused as it is: an editor saves with `UpdateNotePartFrom`.
    UpdateNotePart {
        note_id: i64,
        n: i64,
        body: String,
    },
    /// Notes that mention this note's title without linking it, at most
    /// `limit`, in the index's rank. A title under three characters, or
    /// one derived from the body's first words, mentions nothing.
    UnlinkedMentions {
        note_id: i64,
        limit: i64,
    },
    /// Link the first unlinked mention of `to`'s title in `from`'s body, and
    /// re-index it. `not_found` when the phrase is no longer there, and
    /// `changed_since_read` as `UpdateNoteBody` answers it.
    LinkMention {
        from_note_id: i64,
        to_note_id: i64,
    },
    /// A passage typed in by hand: `source = "user"`, never touched by a
    /// KOReader import. Refuses empty text. Answers `Highlight` — always a
    /// value, the row as stored.
    CreateHighlight {
        book_id: i64,
        text: String,
        #[serde(default)]
        page: Option<i64>,
        #[serde(default)]
        chapter: Option<String>,
    },
    /// What an unsaved note would link to, and the dangling links in other
    /// notes that it would resolve. `title` absent means the body's
    /// `# heading`.
    PreviewLinks {
        #[serde(default)]
        title: Option<String>,
        body: String,
    },

    /// `ListNoteRows` with a keyset cursor: only rows strictly after `after`
    /// in the list's order (`latest_part_at DESC, id DESC`), so two notes
    /// sharing a second at a page edge are never skipped. `after: null` is the
    /// first page. Every other field means what it means on `ListNoteRows`.
    ListNoteRowsAfter {
        #[serde(default)]
        kinds: Option<Vec<NoteKindDto>>,
        #[serde(default)]
        book_id: Option<i64>,
        #[serde(default)]
        reading_id: Option<i64>,
        #[serde(default)]
        ids: Option<Vec<i64>>,
        #[serde(default)]
        until: Option<i64>,
        #[serde(default)]
        after: Option<NoteCursorDto>,
        limit: i64,
    },
    /// One passage by id. Answers `Highlight` — `null` when there is none.
    GetHighlight {
        id: i64,
    },
    /// The face of each asked book, in the order asked; an id naming no book
    /// is left out. (`BookSummaries` carries counts and no name.)
    BookFaces {
        book_ids: Vec<i64>,
    },
    NoteBooks,
    /// A read's notes and passages in one order, newest first. Notes are the
    /// read's by `reading_id` or, for an ordinary note, by the read whose
    /// window holds its writing. A negative `limit` is no limit; an unknown
    /// reading is `not_found`.
    ReadMarks {
        reading_id: i64,
        limit: i64,
    },
    GetSetting {
        key: String,
    },
    /// Store a frontend's choice. `key` is `[a-z0-9._-]{1,64}` and `value` must
    /// be JSON (`invalid_input` otherwise). The engine never interprets it.
    SetSetting {
        key: String,
        value: String,
    },
    /// Every setting whose key starts with `prefix` (literal; `""` is all).
    ListSettings {
        prefix: String,
    },
    /// The reads the timeline can place that meet the span, newest end first: a read with both a
    /// start and a finish, or an open read in state `reading`. A put-down read, or one missing a
    /// date, is left out here and stays in the book's reads and the figures.
    /// `since` inclusive, `until` exclusive, unix seconds; either may be
    /// absent. An inverted span is `invalid_input`.
    HistoryTimeline {
        #[serde(default)]
        since: Option<i64>,
        #[serde(default)]
        until: Option<i64>,
    },
    /// The headline figures for the span. Only ended runs are reported; there is no current run.
    HistoryFigures {
        #[serde(default)]
        since: Option<i64>,
        #[serde(default)]
        until: Option<i64>,
    },
    HistoryRecords {
        #[serde(default)]
        since: Option<i64>,
        #[serde(default)]
        until: Option<i64>,
    },
    HistorySeries {
        metric: HistoryMetricDto,
        group: HistoryGroupDto,
        split: HistorySplitDto,
        compare: HistoryCompareDto,
        #[serde(default)]
        since: Option<i64>,
        #[serde(default)]
        until: Option<i64>,
    },
    /// What was kept, by book: passages and notes dated in the span, most
    /// first. A negative `limit` is no limit.
    HistoryKept {
        #[serde(default)]
        since: Option<i64>,
        #[serde(default)]
        until: Option<i64>,
        limit: i64,
    },
    ExportHistorySeries {
        metric: HistoryMetricDto,
        group: HistoryGroupDto,
        split: HistorySplitDto,
        compare: HistoryCompareDto,
        #[serde(default)]
        since: Option<i64>,
        #[serde(default)]
        until: Option<i64>,
    },
    LibraryTable,

    /// Which 1-based parts of a continued note `query` matches, ascending, by the same rules as
    /// `SearchMarks`; empty when only the title matched. `not_found` for an unknown note.
    MatchedParts {
        note_id: i64,
        query: String,
    },
    /// `NotePeriods` in the reader's zone: months read at a fixed offset
    /// `utc_offset_minutes` east of UTC (a browser sends
    /// `-new Date().getTimezoneOffset()`). Beyond ±1080 is `invalid_input`.
    NotePeriodsIn {
        utc_offset_minutes: i32,
    },
    /// The reads in progress now: the open reads, each with this read's passages, notes
    /// and progress, most recently begun first. No span — now is not a period.
    /// Answers `HistoryTimeline`, the same row.
    HistoryReadingNow,

    OpenReflection {
        book_id: i64,
        #[serde(default)]
        reading_id: Option<i64>,
    },
    OpenReview {
        book_id: i64,
        #[serde(default)]
        reading_id: Option<i64>,
    },

    SetRating {
        note_id: i64,
        value: f64,
    },
    ReviewRating {
        note_id: i64,
    },
    ClearReviewRating {
        note_id: i64,
    },
    GoodreadsRating {
        note_id: i64,
    },
    PutRatingScale {
        name: String,
        min: f64,
        max: f64,
        step: f64,
    },
    RatingScales,
    ActiveRatingScale,
    RatingScaleByName {
        name: String,
    },
    RatingMap {
        scale_id: i64,
    },
    MapRating {
        scale_id: i64,
        value: f64,
        goodreads: f64,
    },

    Cite {
        note_id: i64,
        highlight_id: i64,
    },
    Uncite {
        note_id: i64,
        highlight_id: i64,
    },
    CitationsFor {
        note_id: i64,
    },
    /// Which highlight ids each of these notes cites: one entry per requested id, in the order
    /// asked, empty for a note that cites nothing or does not exist.
    CitationsForNotes {
        note_ids: Vec<i64>,
    },

    ImportGoodreads {
        path: String,
        #[serde(default)]
        dry_run: bool,
        #[serde(default)]
        create_ambiguous: bool,
    },
    ExportGoodreads,
    LinkGoodreadsRow {
        external_id: String,
        book_id: i64,
    },

    CalibreStatus,
    ConvertEbook {
        input: String,
        output: String,
        #[serde(default)]
        overwrite: bool,
    },
    CalibreLibrary {
        #[serde(default)]
        library: Option<String>,
    },
    ImportCalibreLibrary {
        #[serde(default)]
        library: Option<String>,
        #[serde(default)]
        dry_run: bool,
        #[serde(default)]
        create_ambiguous: bool,
        /// Import only these calibre rows; empty is the whole library.
        #[serde(default)]
        only: Vec<i64>,
    },
    LinkCalibreBook {
        uuid: String,
        book_id: i64,
    },

    /// Capture a card from a book, optionally anchored to a highlight. Replies `true` if created,
    /// `false` if the book already had that word; a highlight of another book is `InvalidInput`.
    CreateFlashcard {
        book_id: i64,
        #[serde(default)]
        highlight_id: Option<i64>,
        word: String,
        #[serde(default)]
        context: Option<String>,
    },
    ListFlashcards {
        #[serde(default)]
        include_exported: bool,
    },
    ListFlashcardsForBook {
        book_id: i64,
    },
    ExportFlashcards {
        #[serde(default)]
        include_exported: bool,
    },
    /// Anki text-import format with a stable GUID per card. `book_id: None` is the whole library;
    /// exported cards are marked, so `include_exported: false` means cards made since the last file.
    ExportAnki {
        #[serde(default)]
        book_id: Option<i64>,
        #[serde(default)]
        include_exported: bool,
    },
    /// `ExportAnki` written into `exports/` beside the vault; nothing is written when no card went out.
    SaveAnkiExport {
        #[serde(default)]
        book_id: Option<i64>,
        #[serde(default)]
        include_exported: bool,
    },

    ListLists {
        #[serde(default)]
        sort: ListSortDto,
        #[serde(default)]
        preview: u8,
    },
    GetList {
        id: i64,
    },
    /// A blank name is `invalid_input`. Two lists may share a name.
    CreateList {
        name: String,
        #[serde(default)]
        description: Option<String>,
    },
    UpdateList {
        id: i64,
        name: String,
        #[serde(default)]
        description: Option<String>,
    },
    DeleteList {
        id: i64,
    },
    /// The entries as a **view**: `sort` never rewrites `position`.
    ListEntries {
        list_id: i64,
        #[serde(default)]
        show: EntryShowDto,
        #[serde(default)]
        sort: EntrySortDto,
    },
    AddToList {
        list_id: i64,
        book_id: i64,
        #[serde(default)]
        note: Option<String>,
    },
    RemoveFromList {
        list_id: i64,
        book_id: i64,
    },
    MoveInList {
        list_id: i64,
        book_id: i64,
        to: u32,
    },
    SetListNote {
        list_id: i64,
        book_id: i64,
        #[serde(default)]
        note: Option<String>,
    },
    ListsForBook {
        book_id: i64,
    },
    /// Put a search result on a list without owning it. An already-known book is reused (ISBN, then
    /// title); otherwise it is created with no copy. Idempotent.
    AddCandidateToList {
        list_id: i64,
        book: BookDto,
        #[serde(default)]
        note: Option<String>,
    },
    /// `AddCandidateToList` for a search result: a book it creates records `claims` as
    /// `SaveSearchResult` does. A book already known is reused unchanged.
    AddSearchResultToList {
        list_id: i64,
        book: BookDto,
        claims: Vec<FieldClaimDto>,
        #[serde(default)]
        note: Option<String>,
    },
    ListTimeline {
        list_id: i64,
    },
    /// Shelves from another system offered as lists; a dismissed or kept one is not offered again.
    ShelfSuggestions {
        #[serde(default)]
        preview: u8,
    },
    KeepShelf {
        source: String,
        tag: String,
    },
    DismissShelf {
        source: String,
        tag: String,
    },

    CopiesForBook {
        book_id: i64,
    },
    /// Keep the file of this copy's `path` place on this computer. When Bookmole is the home of
    /// files it goes into the book store under its book's folder and no place is attached;
    /// otherwise into the library's own folder, with a `store` place attached. `invalid_input` for
    /// a copy with no file on this computer.
    KeepCopyHere {
        copy_id: i64,
    },
    HighlightOrigins {
        book_id: i64,
    },
    /// Groups of a book's highlight ids that are the same passage seen by more
    /// than one row (usually two apps). Rows are never merged.
    SamePassages {
        book_id: i64,
    },
    AddCopy {
        book_id: i64,
        #[serde(default)]
        form: Option<CopyFormDto>,
        tenure: TenureDto,
        #[serde(default)]
        have_now: Option<bool>,
        #[serde(default)]
        from_whom: Option<String>,
        #[serde(default)]
        app: Option<String>,
        #[serde(default)]
        location: Option<String>,
        #[serde(default)]
        started_at: Option<i64>,
        #[serde(default)]
        due_at: Option<i64>,
        #[serde(default)]
        note: Option<String>,
    },
    /// Write a copy's user-entered fields as given: an absent field clears it.
    /// `have_now` is written only by `EndCopy` and `ResumeCopy`.
    UpdateCopy {
        copy_id: i64,
        #[serde(default)]
        form: Option<CopyFormDto>,
        tenure: TenureDto,
        #[serde(default)]
        from_whom: Option<String>,
        #[serde(default)]
        app: Option<String>,
        #[serde(default)]
        location: Option<String>,
        #[serde(default)]
        started_at: Option<i64>,
        #[serde(default)]
        due_at: Option<i64>,
        #[serde(default)]
        ended_at: Option<i64>,
        #[serde(default)]
        lent_to: Option<String>,
        #[serde(default)]
        unreadable: bool,
        #[serde(default)]
        note: Option<String>,
    },
    /// Set `have_now = false`. `ended_at`, when given, is stored; otherwise it is left as it was.
    EndCopy {
        copy_id: i64,
        #[serde(default)]
        ended_at: Option<i64>,
    },
    ResumeCopy {
        copy_id: i64,
    },
    /// Delete a copy recorded by mistake; use `EndCopy` to end one.
    DeleteCopy {
        copy_id: i64,
    },
    BookStanding {
        book_id: i64,
    },
    LibraryCopies,

    ImportPreviewAnnotations {
        book_id: i64,
    },
    /// Preview: `import_preview_annotations` for every book, over the PDFs of copies not ended.
    /// Cheap when nothing changed; a second call made during one waits and finds it done.
    RescanPreviewFiles,
    /// Preview: make this PDF a file of the book and import its annotations now.
    /// Not a `.pdf`, or already another book's copy, is `invalid_input`.
    ImportPreviewFile {
        book_id: i64,
        path: String,
    },
    /// Apple Books on this Mac. No Apple Books data is a report carrying `apple_books_absent`, not an
    /// error.
    ImportAppleBooks {
        #[serde(default)]
        dry_run: bool,
    },
    /// Resolve an `unmatched` asset to this book; records an app copy so the next import matches it.
    LinkAppleBooksAsset {
        asset_id: String,
        book_id: i64,
    },
    FindKindleClippings,
    ImportKindleClippings {
        path: String,
        #[serde(default)]
        dry_run: bool,
    },
    ImportMountedKindleClippings {
        #[serde(default)]
        dry_run: bool,
    },
    AttachKindleTitle {
        path: String,
        title_line: String,
        book_id: i64,
    },
    /// The Kindle app's Export Notebook (`.html`), into `book_id` or the book its title matches.
    /// No match creates no book.
    ImportKindleNotebook {
        path: String,
        #[serde(default)]
        book_id: Option<i64>,
        #[serde(default)]
        dry_run: bool,
    },
    /// `ResolveBooks` over in-library books only; a copy-less book on a list never answers.
    ResolveLibraryBooks {
        selector: String,
    },

    CopyFiles {
        book_id: i64,
    },
    CopyHighlightSources {
        book_id: i64,
    },
    /// This copy's file is at `path` now. Absent is `not_found`; not a file or another book's file
    /// is `invalid_input`. Missing `path` places are replaced; a calibre place stays.
    RelocateCopyFile {
        copy_id: i64,
        path: String,
    },

    /// Whether this library syncs, and with what. Never waits for a sync in progress.
    SyncStatus,
    /// Make a new synced library on the server at `server` (`https://host[:port]`, or `http://`,
    /// with nothing after the host) from this one, with this device, named `device_label` here,
    /// as its first member. Answers the recovery code, the only way to join another device: show
    /// it to the reader. `sync_already_on` when this library syncs.
    CreateSyncLibrary {
        server: String,
        device_label: String,
    },
    /// Join this library to the synced library `recovery_code` names, on the server at `server`.
    /// Rows here are kept, and the first `SyncNow` sends them and brings in the library's.
    JoinSyncLibrary {
        server: String,
        recovery_code: RecoveryCodeDto,
        device_label: String,
    },
    /// Send what was written here and apply what other devices sent. One runs at a time.
    SyncNow,
    /// The recovery code of the library this one syncs with. `sync_off` when it does not.
    SyncRecoveryCode,
    /// Stop syncing on this device. Every row here stays; this device's identity and change
    /// capture go, so a later create or join makes it a new device. Joining the same library
    /// again then duplicates, on every device, books without an ISBN with their highlights,
    /// every copy and reading, and lists with their entries; books with an ISBN, their
    /// highlights, notes and rating scales match up. Needs no server and tells it nothing.
    /// `sync_busy` when another process is syncing this data directory. Leaving a library that
    /// does not sync is not an error.
    LeaveSyncLibrary,
    /// `CreateSyncLibrary` on a server that requires an entitlement to create a library:
    /// `entitlement` is the token its operator issued, sent with this request alone and never
    /// stored or logged. Repeat it, with the same token or a fresh one, after a lost answer or a
    /// refused token: it registers nothing twice. `sync_entitlement_refused` when the server could
    /// not confirm the token; answered with `RecoveryCode`.
    CreateSyncLibraryWithEntitlement {
        server: String,
        device_label: String,
        entitlement: EntitlementDto,
    },
    /// The library's standing on its server: whether it takes new changes, and its file storage.
    /// `not_offered` where the server does not tell it; a lapse then shows only as a sync refused
    /// with `sync_lapsed` or `sync_library_lapsed`. Changes nothing. Answered with
    /// `SyncLibraryStatus`.
    SyncLibraryStatus,
    /// Presents a renewed entitlement token for this library, as after the reader pays again.
    /// Never stored or logged. `sync_entitlement_refused` when the server could not confirm it,
    /// `sync_not_offered` when the server takes renewals only from its operator. After a lost
    /// answer, ask `SyncLibraryStatus` rather than present it again. Answered with `SyncStanding`.
    PresentSyncEntitlement {
        entitlement: EntitlementDto,
    },
    /// The library's devices as its server lists them, removed ones included, each with the name
    /// the library gave it. Answered with `SyncDevices`.
    SyncDevices,
    /// Names a device, by its id from `SyncDevices`, on every device of the library from their
    /// next sync. Needs no server. `invalid_input` for a malformed id or a name that is empty,
    /// over 64 characters or holds a line break.
    RenameSyncDevice {
        device: String,
        name: String,
    },
    /// Removes a device, by its id from `SyncDevices`, from the library on its server, which then
    /// refuses all it asks; this device may name itself. What the removed device had not sent
    /// arrives only if it rejoins with the recovery code. Removing the last device not removed
    /// is allowed: warn that only the recovery code adds one again. Safe to repeat. `not_found`
    /// for an id the library does not list; `sync_server_fault` when the server answers without
    /// removing a device it lists (that device may still have access); `sync_not_offered` when
    /// the server cannot remove devices. Answered with `SyncRemoval`.
    RemoveSyncDevice {
        device: String,
    },
    /// Brings this device back after it was removed, keeping everything written here, which the
    /// next `SyncNow` sends. Asks for the recovery code so a removal cannot be undone by a tap.
    /// `invalid_input` for another library's code, `sync_device_limit` when the library has no
    /// free place. Changes nothing on a device that was not removed.
    RejoinSyncLibrary {
        recovery_code: RecoveryCodeDto,
    },
    /// A name for this device to offer when creating or joining: the computer's name, or "This
    /// computer". Answered with `Text`.
    DefaultSyncDeviceName,
    /// Rows that may be one thing recorded twice and that nothing merges on its own: copies of
    /// one book of the same form and tenure; readings of one book finished on one day, or put
    /// down having begun on one day; books with neither ISBN under one filing title and author,
    /// or one Open Library or Google Books id. Read from the library each time; nothing is stored.
    PossibleDuplicates,
    /// Fold two copies of one book into one: `keep`'s fields win and `other`'s fill its gaps,
    /// notes join, places and highlights move. Answers the id of the copy that remains, which
    /// may be either: every device folding the same two removes the same row. A field the fold
    /// changes beats an edit to it that another device made before hearing of the fold; an edit
    /// made after it stands.
    MergeCopies {
        keep: i64,
        other: i64,
    },
    /// Fold two readings of one book into one, which says what `keep` says (status, finish,
    /// put-down, its reflection or review where both have one; `other`'s page and device fields
    /// fill its gaps) and begins at the earlier start; highlights, notes and logged days move.
    /// Answers the id of the reading that remains, which may be either: every device folding the
    /// same two removes the same row. A field the fold changes beats an edit to it that another
    /// device made before hearing of the fold, a finish among them, which must be made again; an
    /// edit made after it stands.
    MergeReadings {
        keep: i64,
        other: i64,
    },
    /// Mark rows of one kind as two or more things, not one recorded twice: every two of `ids`
    /// (copies or readings of one book, or books). The mark syncs. `PossibleDuplicates` leaves out
    /// a group every two of whose rows are marked, on every device, until a row joins it; the
    /// group is then listed again whole. Marking a pair already marked changes nothing.
    MarkNotDuplicates {
        kind: DuplicateKindDto,
        ids: Vec<i64>,
    },
    /// Take back the marks between every two of `ids`. Answers whether there were any.
    UnmarkNotDuplicates {
        kind: DuplicateKindDto,
        ids: Vec<i64>,
    },
    /// The groups `PossibleDuplicates` leaves out because every two of their rows are marked.
    MarkedNotDuplicates,

    /// Where this library's ebook files live on this device: calibre (the default) or Bookmole's
    /// book store. Answered with `FileHome`.
    FileHome,
    /// Sets the home of files. `bookmole` copies nothing by itself; `CopyFromCalibre` makes the
    /// one copy. `calibre` again leaves the store's files where they are, still listed. Safe to
    /// repeat. Answered with `FileHome`.
    SetFileHome {
        home: FileHomeDto,
    },
    /// The book store's folder and its state. Answered with `StoreLocation`.
    StoreLocation,
    /// Points the book store at an absolute folder, or back at the default with `null`. Moves no
    /// file: point it at where the reader moved the folder. A folder that is not empty and not
    /// this library's store (its marker lost, another's, or records restored from an older
    /// database) is refused with `store_needs_adopting` and nothing is written; with `adopt`, the
    /// reader's word, it is taken, and the answer's `adoption` says what it held. Answered with
    /// `StoreLocation`.
    SetStoreLocation {
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        adopt: bool,
    },
    /// Copies the file at `path` into the book store for `book_id`. The same bytes again write
    /// nothing. `store_unavailable` when the folder cannot be written. Answered with `StoredFile`.
    AddStoredFile {
        book_id: i64,
        path: String,
    },
    /// A book's files in the book store with whether this device holds each, problems first:
    /// `missing`, then `damaged`, then `differs`, then the rest, each group in the order the files
    /// were added. `not_found` for an unknown book. Answered with `StoredFiles`.
    StoredFiles {
        book_id: i64,
    },
    /// Hashes the store's files (one book's, or all with `null`), records any that changed, and
    /// lists them, problems first as `StoredFiles` orders them (all: each group by record). Reads
    /// every byte. Answered with `StoredFiles`.
    VerifyStoredFiles {
        #[serde(default)]
        book_id: Option<i64>,
    },
    /// Files whose book was removed; they stay on disk. Problems first as `StoredFiles` orders
    /// them, each group oldest first. Answered with `StoredFiles`.
    UnreferencedStoredFiles,
    /// The one copy of calibre's files into the book store, once Bookmole is the home; resumes
    /// after an interruption and copies nothing once done. `dry_run` lists what it would copy,
    /// also while calibre is the home; otherwise `invalid_input` while calibre is the home.
    /// Answered with `CalibreCopy`.
    CopyFromCalibre {
        dry_run: bool,
    },
    /// Moves files whose book's title or authors changed by other than the reader's hand to where
    /// those now put them. `dry_run` lists the moves. Answered with `StoreMoves`.
    TidyStoredFiles {
        dry_run: bool,
    },
    /// The book files sync carries (one book's, or all with `null`): whether this device holds
    /// each, what waits to be sent or fetched and why, and (`let_go`) what is known here, without
    /// asking the server, about letting this device's copy go. Problems first as `StoredFiles` orders
    /// them, each group by book, then in the order the files were added. `not_found` for an
    /// unknown book. Answered with `FileSync`.
    StoredFileSync {
        #[serde(default)]
        book_id: Option<i64>,
    },
    /// Fetches a book's file that only other devices hold, now; a file this device holds under
    /// another book is copied from there. The request is kept when it cannot finish, and later
    /// syncs carry it on. `invalid_input` while the library's files live in calibre on this
    /// device. Answered with `FetchedFile`.
    FetchStoredFile {
        file_id: i64,
    },
    /// Deletes this device's copy of a book's file, only where sync can promise it back: the
    /// server holds it whole and nothing written here naming it is unsent. Otherwise the copy is
    /// kept and the answer says so. The record stays; `FetchStoredFile` brings the file back.
    /// `invalid_input` for a file whose book was removed, which nothing could fetch back, and
    /// while the library's files live in calibre on this device, when nothing is fetched.
    /// Answered with `DroppedCopy`.
    DropStoredFileCopy {
        file_id: i64,
    },
    /// Starts linking this library to a subscription on the hosted site: answers the code to show
    /// and the page to open. `site` defaults to `https://bookmole.app` and `server`, the hosted
    /// sync server, to `https://sync.bookmole.app`; give them to use another. With no `site`,
    /// the link goes to the site the library was linked at before (the sync status's
    /// `hosted.site`), else to the default site when `server` is its server; for another server
    /// it is `hosted_site_needed`. A library that already syncs with `server` is linked as it is
    /// (after `hosted_link_revoked`), one syncing elsewhere is `sync_already_on`. Safe to repeat
    /// after an error: the library id stays. `hosted_link_under_way` while a code is waiting or a
    /// confirmed link is to be finished. Then `PollHostedLink` until it answers other than
    /// `pending`. Answered with `HostedLinkStarted`.
    StartHostedLink {
        device_label: String,
        site: Option<String>,
        server: Option<String>,
    },
    /// Asks the site once whether the reader confirmed the link, after waiting out the interval
    /// the site asked for (a few seconds), so call it in a loop. Confirmed, the library is
    /// created on the hosted server and its recovery code answered. After an error, call it
    /// again: it carries on, also after a restart once the link was confirmed. Above all after an
    /// error once the reader confirmed: the site gives its grant once, and one that could not be
    /// stored yet (a locked keychain) is held in this process until a later call stores it.
    /// `hosted_not_linked` when no link was started. Answered with `HostedLink`.
    PollHostedLink,
    /// Renews the library through this device's link to the hosted site (no token passes
    /// through the frontend) and answers its standing. `hosted_not_linked` when this device holds
    /// no link, `hosted_link_revoked` when the site no longer accepts it. Answered with
    /// `SyncStanding`.
    RenewHostedLibrary,
    /// Drops a hosted link under way: the code waiting, a grant held, and, while sync is off,
    /// the credentials the link stored (the next link is for a new library id). Tells the site
    /// nothing: a link the reader confirmed is undone on the account page the answer names.
    /// While sync is on, the library and its earlier link are kept, and a `StartHostedRemake`
    /// under way comes to nothing: its new library is forgotten unless a create went out for it,
    /// which keeps its id for the next remake and forgets its grant. Answered with
    /// `HostedLinkAbandoned`.
    AbandonHostedLink,
    /// The name this device gave when its hosted link was started, to show beside the link while
    /// sync is off (once it is on, the sync status has the device's label). `null` when this
    /// device has no hosted link. Answered with `HostedLinkDeviceLabel`.
    HostedLinkDeviceLabel,
    /// The rows written here that the last sync held back because a change to them is larger
    /// than the sync server accepts, each with the book and note it belongs to: tell the reader
    /// "this note is too long to sync; shorten it". Everything else syncs, and the next sync
    /// after the value is shortened sends the row. Empty when sync is off or before the first
    /// sync. Answered with `SyncRowsTooLarge`.
    SyncRowsTooLarge,
    /// Makes the image at `path` the book's cover, as the reader's own: a copy is kept, no
    /// provider's cover replaces it, and sync carries it to the reader's other devices, which
    /// show it unasked. `invalid_input`, with nothing written, for a file that is not an image
    /// Bookmole reads or is larger than a cover may be. Answered with `Book`.
    SetBookCover {
        book_id: i64,
        path: String,
    },
    /// Lets go of the cover the reader chose for a book, on every device: it shows the cover
    /// taken from its file, if any, else the one its URL gives. Answered with `Book`.
    ClearBookCover {
        book_id: i64,
    },
    /// Files in the vault that sync kept or left rather than write over or remove, for the
    /// reader to settle: a note's file kept with another device's text beside it, the old file
    /// of a note moved on another device, the file of a note deleted on another device. Each is
    /// listed until the file it is about is gone or it is dismissed. Answered with
    /// `NoteFileNotices`.
    NoteFileNotices,
    /// Stops listing one notice; its files stay as they are. Answered with `Unit`, or
    /// `not_found` for no such notice.
    DismissNoteFileNotice {
        id: i64,
    },
    /// Every file the book store records, held on this device or not, each with its book's id and
    /// title and the presence found by sizes alone: `present`, `missing`, `differs`, and `damaged`
    /// only where a verify already found it. No file's contents are read. Paged by record:
    /// `limit` files from `offset`, a negative `limit` being every file. Each page lists its
    /// problems first as `StoredFiles` orders them, then by record, so the whole store is in that
    /// order only when one page asks for every file. Answered with `StoredFiles`.
    AllStoredFiles {
        limit: i64,
        #[serde(default)]
        offset: i64,
    },
    /// `AllStoredFiles` with the whole store in one order: every file with a problem (`missing`,
    /// then `damaged`, then `differs`), then the rest, each group by record, and `limit` files
    /// from `offset` of that order, a negative `limit` being every file. So a problem is on the
    /// first pages wherever its record is. Each page is cut from the order as it stands when it
    /// is asked for: pages never repeat or skip a file while the records and the files on disk
    /// stay as they are, but a file found missing or put back, recorded or forgotten, or whose
    /// book goes to Recently deleted between two pages moves the files after it, and one can
    /// then be listed twice or not at all. Each page looks at every recorded file's size on disk
    /// and reads no file's contents. Answered with `StoredFiles`.
    StoredFilesProblemsFirst {
        limit: i64,
        #[serde(default)]
        offset: i64,
    },
    /// What `SetStoreLocation` would do with `path` (`null`: the default folder), by the same
    /// checks, writing nothing: no marker, no folder, no record. Ask it before asking the reader
    /// to confirm taking a folder: `needs_taking` says why, and `adoption` what taking would
    /// find. A path `SetStoreLocation` refuses outright (relative, inside the library's own
    /// folders, not a folder) fails here with the same code. Answered with `StoreLocationCheck`.
    CheckStoreLocation {
        #[serde(default)]
        path: Option<String>,
    },
    /// Runs `SyncNow` if the engine's schedule says a sync is due, and answers what it did: ran,
    /// with the outcome; not due, with when and why; running, when a sync is under way; or off.
    /// A frontend asks this on a short tick and decides nothing itself. A sync that ran and
    /// failed answers its error, as `SyncNow` does, and the schedule backs off. Answered with
    /// `SyncIfDue`.
    SyncIfDue,
    /// When this device syncs next on its own, and why. Never waits for a sync in progress.
    /// `sync_off` when the library does not sync. Answered with `SyncSchedule`.
    SyncSchedule,
    /// A mark that changes whenever a sync wrote here something a page shows: rows from other
    /// devices, books removed for good, covers, notes' files or book files that arrived, a book
    /// file fetched because the reader asked among them. It is kept in the data directory, so it
    /// also changes when another process syncs this library, and survives a restart. A frontend
    /// remembers the mark its pages were loaded at and loads them again when this answers
    /// another. A sync that brings rows in changes it twice, when it first writes them and when
    /// it ends, so that a sync stopped part-way has changed it too. It reads two small files,
    /// so asking on a short tick is fine. Never waits for a sync in progress. Answered with
    /// `SyncArrivals`.
    SyncArrivals,
    /// Turns automatic sync on or off for this device alone; off, it syncs only when asked. The
    /// setting is not synced, and leaving the library forgets it. `sync_off` when the library
    /// does not sync.
    SetAutomaticSync {
        on: bool,
    },
    /// Puts a book in Recently deleted, on every device: it leaves every listing, search, count
    /// and export, and everything of it is kept (readings, highlights, copies, files on every
    /// device that holds them and on the server, covers, list places; its notes stay notes) until
    /// it is restored or its 30 days are over. Removing it again changes nothing. Answered with
    /// `RemovedBook`, or `not_found`.
    RemoveBook {
        id: i64,
    },
    /// Brings a book back from Recently deleted with everything it had, from any device. Answered
    /// with `Bool`: false when it was not there; `not_found` for no such book.
    RestoreBook {
        id: i64,
    },
    /// Every book in Recently deleted, latest removal first, each with the earliest it may go
    /// for good. Answered with `RemovedBooks`.
    RemovedBooks,
    /// One book as it stands in Recently deleted, `null` when it is in the library. Answered with
    /// `BookRemoval`, or `not_found`.
    BookRemoval {
        id: i64,
    },
    /// What removals for good did that the reader should hear of, oldest first: books removed
    /// here, books another device removed while this one showed them, and work moved to a new
    /// book. Kept until dismissed. Answered with `RemovalNotices`.
    RemovalNotices,
    /// Forgets one notice of `RemovalNotices`. Answered with `Bool`: false when there was none.
    DismissRemovalNotice {
        id: i64,
    },
    /// Files of the content store whose book was removed for good; each stays on disk at its
    /// path until the reader removes it. Answered with `LeftBookFiles`.
    LeftBookFiles,
    /// Removes this device's copy of a file of no book in the book store
    /// (`UnreferencedStoredFiles` lists them, which is the preview): only a file the store
    /// records, belonging to no book, held here, whose bytes are the recorded ones; anything else
    /// is refused and left as it is, with a code that says why: `file_of_a_book`,
    /// `file_not_here`, `file_gone` or `file_not_the_recorded_bytes`. Its record stays. The server's copy goes
    /// once every device has let go of the file, unless `still_named`. Answered with
    /// `RemovedFile`, or `not_found`.
    RemoveFileOfNoBook {
        file_id: i64,
    },
    /// Removes a file of `LeftBookFiles` from disk when its bytes are the recorded ones, and its
    /// record with it; otherwise it is refused and left as it is, with a code that says why:
    /// `file_not_the_recorded_bytes`, `file_of_a_book` or `file_gone` (the last two also forget
    /// the record). Answered with
    /// `MaybePath`, the path it was at, or `not_found`.
    RemoveLeftBookFile {
        sha256: String,
    },
    /// Removes for good now a book in Recently deleted, and only such a book: the engine checks
    /// it in the transaction that records the ask and again in the one that removes it, after the
    /// sync that has to come first, which may bring a restore. A book in the library, never
    /// removed or brought back here or on another device, is refused with `in_library` and
    /// nothing is changed. Otherwise as `DeleteBook`: answered with `RemovedNow`
    /// (`restored_elsewhere` when that sync brought a restore), or `not_found`.
    RemoveForGood {
        book_id: i64,
    },
    /// What syncs on this device told and the reader has not yet been shown, newest first: each
    /// with a stable id, what it tells, when, and the book or note it belongs to. A sync that
    /// runs unasked keeps what it tells here, as `SyncNow` and `SyncIfDue` do. Kept across
    /// restarts until marked seen, at most 200 of each kind, the newest kept;
    /// leaving the library forgets them. What stands rather than happened (an update needed, a
    /// device not listed yet, files stopped) is `stops` in `SyncStatus` instead. Answered with
    /// `SyncNotices`.
    SyncNotices,
    /// Stops telling these notices as they were shown: each by `id` and `rev` from
    /// `SyncNotices` or a sync's outcome. One told again since (a greater `rev`) stays, and one
    /// no longer kept is not an error. Answered with `Unit`.
    MarkSyncNoticesSeen {
        notices: Vec<SyncNoticeMarkDto>,
    },
    /// Stops telling every notice whose `rev` is at most `up_to`: the greatest `rev` a listing
    /// showed. What syncs told since stays. Answered with `Unit`.
    MarkAllSyncNoticesSeen {
        up_to: i64,
    },
    /// A note's body as `NoteBody` answers it (its file), with the base for `UpdateNoteBodyFrom`
    /// and `UpdateNotePartFrom`. While another device's text has arrived and is not yet in the
    /// file, a save from this base is refused with that text, so the reader sees both before
    /// anything is written. Answered with `BasedBody`.
    NoteBodyBased {
        note_id: i64,
    },
    /// `UpdateNoteBody` only while the note's body is still the one `base` names, as
    /// `NoteBodyBased`, `GetNote` or an earlier save answered it. Otherwise nothing is written
    /// and the error is `changed_since_read`, with the body stored now and its base in `detail`;
    /// saving from that base succeeds. Answered with `BasedBody`: the body saved and its base,
    /// to save from next.
    UpdateNoteBodyFrom {
        note_id: i64,
        base: String,
        body: String,
    },
    /// `UpdateNotePart` only while the note's whole body is still the one `base` names; refused
    /// as `UpdateNoteBodyFrom` is. Answered with `BasedNoteParts`: every part and the new base.
    UpdateNotePartFrom {
        note_id: i64,
        n: i64,
        base: String,
        body: String,
    },
    /// `SetAnnotation` only while the highlight's annotation is still `was` (`null` or blank for
    /// none), as the editor was given it. Otherwise nothing is written and the error is
    /// `changed_since_read`, with the annotation stored now in `detail`. Answered with `Unit`.
    SetAnnotationFrom {
        highlight_id: i64,
        #[serde(default)]
        was: Option<String>,
        #[serde(default)]
        annotation: Option<String>,
    },
    /// Reads `text` as an ISBN, a DOI (bare, `doi:` or a `doi.org` link) or an arXiv id and asks
    /// its owner: the book providers an ISBN, Crossref a DOI, arXiv an arXiv id (and a DOI arXiv
    /// registered). Text that is none of these is `invalid_input`. An identifier no provider
    /// knows is an empty `results`; nothing is searched for by title. A result the library holds
    /// already names its book in `shelf_id`. Answered with `ItemLookup`.
    LookupIdentifier {
        text: String,
    },
    /// Saves a record `LookupIdentifier` found, sent back unchanged: onto the library's book for
    /// it, else as a new book with a first copy. Its identifiers are linked and join the books
    /// holding them where a join may be made; its details are written, each stamped with its
    /// provider; a value the reader gave stays. Saving it twice makes one book. Where a book
    /// holds one of its ISBNs under a title the reader gave it that is not the record's, nothing
    /// is written: the record is offered to that book (`ItemSuggestions`), and that book is the
    /// answer. Answered with `Book`.
    SaveIdentified {
        record: ItemRecordDto,
    },
    /// The identifiers a book holds beyond its ISBNs, each with who said it has it. Answered
    /// with `ItemIdentifiers`.
    ItemIdentifiers {
        book_id: i64,
    },
    /// The reader gives a book an identifier, in any form its scheme reads. A `doi` or `arxiv`
    /// joins the books holding it whose titles agree; a `zotero` item id names one item in one
    /// Zotero library and joins nothing. Answered with `Id`: the book that holds it now, which
    /// may not be `book_id`.
    LinkItemIdentifier {
        book_id: i64,
        scheme: String,
        value: String,
    },
    /// A book's details beyond its own fields, by CSL variable name. Answered with `ItemFields`.
    ItemFields {
        book_id: i64,
    },
    /// The reader sets one detail of a book, by CSL variable name; the book shows it whatever a
    /// provider gives. An empty value is `invalid_input`, and so is `kind`, which is not a
    /// detail; `ClearItemField` clears a detail and `ResetItemField` gives it back. Answered
    /// with `Unit`.
    SetItemField {
        book_id: i64,
        field: String,
        value: String,
    },
    /// The reader says what kind of item a book is (`book`, `paper`, `chapter`, or any word up
    /// to 64 bytes, kept trimmed and lowercased); the book shows it whatever a provider says.
    /// `ClearItemKind` clears it and `ResetItemKind` gives it back. Answered with `Book`.
    SetItemKind {
        book_id: i64,
        kind: String,
    },
    /// A page of the library's books of one kind, as `ListBooks` pages them; `kind` `null` is
    /// the books whose kind nobody has said. Answered with `Books`.
    ListBooksOfKind {
        #[serde(default)]
        kind: Option<String>,
        /// Negative is no limit.
        limit: i64,
        #[serde(default)]
        sort: BookSortDto,
        #[serde(default)]
        offset: i64,
    },
    /// The records providers offered for a book whose file did not bear them out, not
    /// dismissed. Answered with `ItemSuggestions`.
    ItemSuggestions {
        book_id: i64,
    },
    /// Takes an offered record as the book's, written as a provider's record is, so a value the
    /// reader gave stays. Answered with `Id`: the book that holds the item now.
    AcceptItemSuggestion {
        id: i64,
    },
    /// Sets an offered record aside for good; offered again, it stays dismissed. Answered with
    /// `Bool`: whether it stood until now. No such offer is `NotFound`.
    DismissItemSuggestion {
        id: i64,
    },
    /// Asks again, once, about identifiers files named that no provider could answer when they
    /// were added, a bounded number of items per call, and gives items with an EPUB here and no
    /// kind the kind `book`. Answered with `IdentifyReport`.
    IdentifyPending,
    /// Where each of a book's highlights sits in its file: page, the unit of its position, and
    /// the position as stored. In `ListHighlights` order. Answered with `HighlightPositions`.
    HighlightPositions {
        book_id: i64,
    },
    /// How many of the library's books `ListBooksOfKind` pages for `kind`, by the same filter;
    /// `null` is the books whose kind nobody has said. Answered with `Count`.
    CountBooksOfKind {
        #[serde(default)]
        kind: Option<String>,
    },
    /// A book's citation key, the detail named `citation-key`. Answered with `CitationKey`.
    CitationKey {
        book_id: i64,
    },
    /// The books in the library a citation key names, compared without case and with or without
    /// a leading `@`, in id order: none where no book holds it or it could not be a key, more
    /// than one where two devices each gave the key before they synced. Answered with `Books`.
    BooksCitedAs {
        key: String,
    },
    /// The parts of a book that are items of their own (the chapters of an edited volume, the
    /// papers of an issue, the poems of a collection), in order: by the position given, then by
    /// where each sits, then by title. Parts in Recently deleted are left out. Answered with
    /// `ItemParts`.
    ItemParts {
        book_id: i64,
    },
    /// The books a book is a part of, by title; those in Recently deleted are left out. Answered
    /// with `ItemParts`.
    ItemWholes {
        book_id: i64,
    },
    /// The reader says one book is a part of another, at `position` among its parts and at
    /// `locator` in it (its pages, as printed) where known; said again, it replaces what was
    /// said. A book as a part of itself, or of one of its own parts however far down, is
    /// `invalid_input`. Answered with `Unit`.
    SetItemPartOf {
        part_id: i64,
        whole_id: i64,
        #[serde(default)]
        position: Option<i64>,
        #[serde(default)]
        locator: Option<String>,
    },
    /// One book is no longer a part of another, and a provider saying it is, then or later,
    /// does not make it one again; both stay. Answered with `Bool`: whether it was one until now.
    RemoveItemPartOf {
        part_id: i64,
        whole_id: i64,
    },
    /// The reader clears one detail of a book, by CSL variable name, whoever gave it, on every
    /// device: the book shows none whatever a provider gives, until `SetItemField` gives one
    /// again or `ResetItemField` gives it back. Answered with `Bool`: whether the book had it.
    ClearItemField {
        book_id: i64,
        field: String,
    },
    /// The reader returns a book to no known kind, whoever said the one it had, on every device:
    /// it is listed with the books of no known kind (`ListBooksOfKind` with `kind` `null`)
    /// whatever a provider says, until `SetItemKind` says one again or `ResetItemKind` gives it
    /// back. Answered with `Book`.
    ClearItemKind {
        book_id: i64,
    },
    /// The reader gives one detail of a book back to the providers, by CSL variable name, on
    /// every device: where the reader had given a value or cleared it, the book shows what the
    /// providers give, if anything. Answered with `Bool`: whether the reader had a value or a
    /// clearing for it on this device.
    ResetItemField {
        book_id: i64,
        field: String,
    },
    /// The reader gives a book's kind back to the providers, on every device: where the reader
    /// had said a kind or cleared it, the book shows what the providers or its file say, if
    /// anything. Answered with `Book`.
    ResetItemKind {
        book_id: i64,
    },
    /// A bibliography, as text in `format`, of the books named, or of the whole library where
    /// `book_ids` is `null`. Books in Recently deleted and ids of no book are left out. A book
    /// is cited by the key it holds, or by one made from its author, year and title that is the
    /// same at every export while those stay the same; nothing is stored. Answered with
    /// `Bibliography`.
    ExportBibliography {
        format: BibliographyFormatDto,
        #[serde(default)]
        book_ids: Option<Vec<i64>>,
    },
    /// A book's marked passages as Markdown with Pandoc citations (`[@key, p. 194]`): each
    /// passage's words exactly, the page as the document prints it, and what the reader wrote
    /// beside it. The keys are the ones `ExportBibliography` writes. Answered with `Quotes`.
    ExportQuotes {
        book_id: i64,
    },
    /// Make a new synced library on the server at `server` from this one, which syncs with a
    /// library its server deleted (`sync_library_deleted`) or that its devices leave for another,
    /// and move this library to it. Answers the new library's recovery code: each other device
    /// follows it with `FollowSyncLibrary`. Every row keeps its identity, so no device doubles
    /// what it holds, as joining would; the next `SyncNow` sends everything here, with what the
    /// old library never took. After a failure, repeat it: it makes the same library and
    /// registers nothing twice. `library_id` is the library the frontend saw this one sync with
    /// (`SyncStatus`): `sync_library_changed`, doing nothing, when it syncs with another by
    /// then. `entitlement` is the token for a server that requires one to create a library, as
    /// `CreateSyncLibraryWithEntitlement` takes; without it such a server answers
    /// `sync_entitlement_needed`, as does a hosted server at once: a hosted library is made anew
    /// through its site (`StartHostedRemake`). `sync_off` when this library does not sync.
    RemakeSyncLibrary {
        server: String,
        device_label: String,
        library_id: String,
        #[serde(default)]
        entitlement: Option<EntitlementDto>,
    },
    /// Move this library to the synced library `recovery_code` names, on the server at `server`,
    /// which another device made with `RemakeSyncLibrary` from the library both synced with. As
    /// that request, every row keeps its identity, and `library_id` is as there. A link to a
    /// hosted site is for the library it was made for: after the move `HostedLinkStatus` says
    /// `unfinished`, and `StartHostedLink` links this device to the new library.
    /// `sync_already_on` when this library already syncs with that one. Answered with `Unit`.
    FollowSyncLibrary {
        server: String,
        recovery_code: RecoveryCodeDto,
        device_label: String,
        library_id: String,
    },
    /// Starts making this hosted library anew through its site, for a library the hosted server
    /// deleted (`sync_library_deleted`): a new library is linked to the subscription the reader
    /// confirms, as `StartHostedLink` links one, and once confirmed, `PollHostedLink` creates it
    /// and moves this library to it, as `RemakeSyncLibrary` does, answering `linked` with its
    /// recovery code for the other devices to follow (`FollowSyncLibrary`). `library_id` is as
    /// `RemakeSyncLibrary` takes it; `site` defaults to the site this library is linked at.
    /// Safe to repeat after an error or an expired code: the new library id stays.
    /// `hosted_not_linked` when this library has no link to a site for its server. Answered
    /// with `HostedLinkStarted`.
    StartHostedRemake {
        device_label: String,
        site: Option<String>,
        library_id: String,
    },
    /// Gives a note another kind. A reflection or review needs the note's reading and a literature
    /// note its item, and each is one per reading or item: otherwise `note_kind_refused`, naming
    /// the note that has it, and nothing changes. The file's header gets the new `kind:`.
    /// Answered with `Note`.
    SetNoteKind {
        note_id: i64,
        kind: NoteKindDto,
    },
    /// The item's literature note, made the first time (titled as the item, empty). Answered with
    /// `Note`.
    OpenLiteratureNote {
        book_id: i64,
    },
    /// The item's literature note, or `null`. Where several arrived by sync, the oldest by
    /// creation and then path, as every device answers. Answered with `Note`.
    LiteratureNoteFor {
        book_id: i64,
    },
    /// One page of what a query finds in one scope, in the language `docs/query.md` describes.
    /// `today` (the reader's `YYYY-MM-DD`) and `utc_offset_minutes` (east of UTC; a browser sends
    /// `-new Date().getTimezoneOffset()`) say where relative and calendar dates fall. `sort`
    /// absent is relevance when the query has free text, else the scope's default. `limit` is
    /// 1 to 500. `cursor` is the previous page's `next`, absent for the first page. A query that
    /// cannot be read or run is `invalid_query`, whose `detail` says why and where (no place for
    /// a tree). Answered with `QueryPage`.
    Query {
        scope: QueryScopeDto,
        query: QueryInputDto,
        #[serde(default)]
        sort: Option<QuerySortDto>,
        limit: i64,
        #[serde(default)]
        cursor: Option<String>,
        today: String,
        utc_offset_minutes: i32,
    },
    /// Reads `text` as a query of `scope` without running it: its canonical text and tree, or what
    /// is wrong and where. Answered with `ParsedQuery`, never an error for the text itself.
    ParseQuery {
        scope: QueryScopeDto,
        text: String,
    },
    /// The `bookmole://<kind>/<ref>` URI shown for an item, passage, note or list, or `null`
    /// when nothing has asked for one; never makes one. No such row is `NotFound`. Answered with
    /// `MaybeText`.
    RefOf {
        kind: RefKindDto,
        id: i64,
    },
    /// The URI shown for a row, made now if it has none; the only request that makes one. It
    /// names the row on every device and for good. No such row is `NotFound`. Answered with
    /// `Text`.
    EnsureRef {
        kind: RefKindDto,
        id: i64,
    },
    /// What a bare reference or a `bookmole://` URI names here. Text that is neither is
    /// `InvalidInput`; one naming nothing here (yet) resolves with `exists` false. Answered with
    /// `ResolvedRef`.
    ResolveRef {
        text: String,
    },
    /// One passage whole: its item, where it sits, and its reference if it has one. No such
    /// passage is `NotFound`. Answered with `Passage`.
    Passage {
        id: i64,
    },
    /// The passage a bare reference or `bookmole://passage/` URI names. Text that is neither, or
    /// names another kind, is `InvalidInput`; one naming no passage here is `NotFound`. Answered
    /// with `Passage`.
    PassageByRef {
        text: String,
    },
    /// Up to `limit` (1 to 1,000) events after `cursor`, oldest first, or from the oldest kept
    /// when `cursor` is absent. A cursor whose events are no longer all kept, or that another
    /// library gave, is `cursor_expired`, whose detail names the oldest cursor kept. Answered
    /// with `Events`; `docs/events.md` describes the feed.
    EventsAfter {
        #[serde(default)]
        cursor: Option<String>,
        limit: i64,
    },
    /// The cursor after the newest event, to read only what is written from now on. Answered
    /// with `Text`.
    EventCursorNow,
    /// `EventsAfter` with a page of up to 1,000, waiting up to `timeout_ms` (at most 60,000) for
    /// the first event when there is none yet; an empty page means none came. Answered with
    /// `Events`.
    WaitForEvents {
        #[serde(default)]
        cursor: Option<String>,
        timeout_ms: i64,
    },
    /// Every link note `note_id`'s body holds, in body order: wikilinks, embeds and `bookmole://`
    /// links, each with its fragment, where it sits in the body, and what it reaches here, or
    /// nothing while what it names is not here (yet). No such note is `NotFound`. Answered with
    /// `BodyLinks`.
    NoteLinksOut {
        note_id: i64,
    },
    /// Every link that reaches an item, passage, note or list, with the note it is written in:
    /// newest note first, then in body order. A note is reached by its title, by any of its
    /// references, or by `[[#Heading]]` in itself; anything else by any of its references. No
    /// such row is `NotFound`. Answered with `Backlinks`.
    BacklinksTo {
        kind: RefKindDto,
        id: i64,
    },
}

#[allow(clippy::large_enum_variant)]
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "shape", content = "value", rename_all = "snake_case")]
pub enum Response {
    Unit,
    Bool(bool),
    Id(i64),
    Text(String),
    MaybePath(Option<String>),
    Paths(Vec<String>),
    Version {
        api: u32,
        crate_version: String,
    },
    Where(PathsDto),
    LibraryLocation(LibraryLocationDto),

    /// A number of rows. Not `Id`: a count measures and an id identifies.
    Count(i64),

    Book(Option<BookDto>),
    Books(Vec<BookDto>),
    BookSummaries(Vec<BookSummaryDto>),
    BookTags(Vec<BookTagDto>),
    OpenReadings(Vec<OpenReadingDto>),
    MergeReport(MergeReportDto),

    Reading(Option<ReadingDto>),
    Readings(Vec<ReadingDto>),
    ReadingRows(Vec<ReadingRowDto>),
    ReadingYears(ReadingYearsDto),

    Highlights(Vec<HighlightDto>),
    Highlight(Option<HighlightDto>),
    AnnotationAlternatives(Vec<AnnotationAlternativeDto>),

    SearchOutcome(SearchOutcomeDto),

    Note(Option<NoteDto>),
    Resurfaced(Option<ResurfacedDto>),
    ResurfacedPassage(Option<ResurfacedPassageDto>),
    Notes(Vec<NoteDto>),
    /// Highlight ids each requested note cites, one entry per id asked, in order, empties included.
    NoteCitations(Vec<NoteCitationsDto>),
    SearchHits(Vec<SearchHitDto>),
    Links(Vec<OutgoingLinkDto>),
    LinkContexts(Vec<LinkContextDto>),
    CreatedNote(CreatedNoteDto),
    NoteRows(Vec<NoteRowDto>),
    NotePeriods(Vec<NotePeriodDto>),
    Threads(Vec<ThreadDto>),
    NoteLinks(Vec<NoteLinkDto>),
    NoteGraph(NoteGraphDto),
    /// Every part of one note, in file order.
    NoteParts(Vec<NotePartDto>),
    LinkPreview(LinkPreviewDto),
    BookFaces(Vec<BookFaceDto>),
    NoteBooks(Vec<NoteBookDto>),
    ReadMarks(Vec<ReadMarkDto>),
    /// `GetSetting`'s answer: the JSON text, or `null`.
    Setting(Option<String>),
    Settings(Vec<SettingDto>),
    HistoryTimeline(Vec<HistoryReadDto>),
    HistoryFigures(HistoryFiguresDto),
    HistoryRecords(HistoryRecordsDto),
    HistorySeries(HistorySeriesDto),
    HistoryKept(Vec<KeptRowDto>),
    SavedCsv(SavedCsvDto),
    LibraryTable(LibraryTableDto),
    /// `MatchedParts`' answer: part numbers, ascending.
    Parts(Vec<i64>),

    Rating(Option<RatingDto>),
    GoodreadsRating(Option<f64>),
    RatingScale(Option<RatingScaleDto>),
    RatingScales(Vec<RatingScaleDto>),
    RatingMap(Vec<RatingMapEntryDto>),

    BookFiles(Vec<BookFileDto>),
    FileIdentity(FileIdentityDto),
    ExpandedPaths(ExpandedPathsDto),
    FileImport(FileImportReportDto),
    /// `null` means no file to read a chapter list from; a present value may have no entries.
    TableOfContents(Option<TableOfContentsDto>),

    EnrichReport(EnrichReportDto),
    FieldProvenance(Vec<FieldSourceDto>),

    ReadingEvents(Vec<ReadingEventDto>),
    /// Newest first. The protocol states no count.
    Moments(Vec<MomentDto>),
    RefillReport(RefillReportDto),
    ActivitySummary(ActivitySummaryDto),
    ActivityByDay(Vec<DayActivityDto>),
    ActivityByMonth(Vec<MonthActivityDto>),
    StatsImport(StatsImportReportDto),

    ImportReport(ImportReportDto),
    PullReport(PullReportDto),
    PullReports(Vec<PullReportDto>),
    Candidates(Vec<MatchCandidateDto>),
    DeviceScan(DeviceScanDto),

    PluginStatus(PluginStatusDto),
    ListenerStatus(ListenerStatusDto),
    PluginInstalled(InstallReportDto),
    PluginUninstalled(UninstallReportDto),
    PairedDevices(Vec<PairedDeviceDto>),
    PairedDevice(PairedDeviceDto),
    MountSync(MountSyncDto),

    GoodreadsReport(GoodreadsReportDto),
    /// The CSV plus any failures along the way; the caller owns the file.
    GoodreadsExport {
        csv: String,
        warnings: Vec<DiagnosticDto>,
    },

    CalibreStatus(CalibreStatusDto),
    CalibreLibrary(Vec<CalibreBookDto>),
    CalibreReport(CalibreReportDto),

    Flashcards(Vec<FlashcardDto>),
    FlashcardExport {
        tsv: String,
        count: usize,
    },
    AnkiExport(AnkiExportDto),
    AnkiSaved(SavedAnkiExportDto),

    ListSummaries(Vec<ListSummaryDto>),
    List(ListDto),
    ListEntries(Vec<ListEntryDto>),
    ListEntry(ListEntryDto),
    ListMemberships(Vec<ListMembershipDto>),
    ListTimeline(ListTimelineDto),
    ShelfSuggestions(Vec<ShelfSuggestionDto>),

    Copies(Vec<CopyDto>),
    Copy(CopyDto),
    HighlightOrigins(Vec<HighlightOriginFactDto>),
    SamePassages(Vec<Vec<i64>>),
    BookStanding(BookStandingDto),
    LibraryCopies(LibraryCopiesDto),

    HighlightImport(HighlightImportDto),
    PreviewImport(PreviewImportDto),
    AppleBooksReport(AppleBooksReportDto),
    KindleClippingsReport(KindleClippingsReportDto),
    KindleClippingsReports(Vec<KindleClippingsReportDto>),
    KindleNotebookReport(KindleNotebookReportDto),

    CopyFiles(Vec<CopyFileDto>),
    CopyHighlightSources(Vec<CopyHighlightSourceDto>),

    SyncStatus(SyncStatusDto),
    /// A secret: show it to the reader, never log it.
    RecoveryCode(RecoveryCodeDto),
    SyncOutcome(SyncOutcomeDto),
    PossibleDuplicates(PossibleDuplicatesDto),
    SyncLibraryStatus(SyncLibraryStatusDto),
    SyncStanding(SyncStandingDto),
    HostedLinkStarted(HostedLinkStartedDto),
    HostedLink(HostedLinkDto),
    HostedLinkAbandoned(HostedLinkAbandonedDto),
    HostedLinkDeviceLabel(Option<String>),
    SyncDevices(SyncDevicesDto),
    SyncRemoval(SyncRemovalDto),

    FileHome(FileHomeStateDto),
    StoreLocation(StoreLocationDto),
    StoredFile(AddedStoredFileDto),
    StoredFiles(Vec<StoredFileDto>),
    CalibreCopy(CalibreCopyReportDto),
    StoreMoves(Vec<StoreMoveDto>),
    FileSync(FileSyncDto),
    FetchedFile(FetchedFileDto),
    DroppedCopy(DropOutcomeDto),
    SyncRowsTooLarge(Vec<SyncRowTooLargeDto>),
    NoteFileNotices(Vec<NoteFileNoticeDto>),
    StoreLocationCheck(StoreLocationCheckDto),
    SyncIfDue(SyncIfDueDto),
    SyncSchedule(SyncScheduleDto),
    SyncArrivals(SyncArrivalsDto),
    RemovedBook(RemovedBookDto),
    RemovedBooks(Vec<RemovedBookDto>),
    BookRemoval(Option<RemovedBookDto>),
    RemovedNow(RemovedNowDto),
    RemovalNotices(Vec<RemovalNoticeDto>),
    LeftBookFiles(Vec<LeftBookFileDto>),
    RemovedFile(RemovedFileDto),
    SyncNotices(Vec<SyncNoticeDto>),
    BasedBody(BasedBodyDto),
    BasedNoteParts(BasedNotePartsDto),
    ItemLookup(ItemLookupDto),
    ItemIdentifiers(Vec<ItemIdentifierDto>),
    ItemFields(Vec<ItemFieldDto>),
    ItemSuggestions(Vec<ItemSuggestionDto>),
    IdentifyReport(IdentifyReportDto),
    HighlightPositions(Vec<HighlightPositionDto>),
    /// `null` where the book has no citation key.
    CitationKey(Option<String>),
    ItemParts(Vec<ItemPartDto>),
    Bibliography(BibliographyDto),
    Quotes(QuotesDto),
    QueryPage(QueryPageDto),
    ParsedQuery(ParsedQueryDto),
    MaybeText(Option<String>),
    ResolvedRef(ResolvedRefDto),
    Passage(PassageDto),
    Events(EventPageDto),
    BodyLinks(Vec<BodyLinkDto>),
    Backlinks(Vec<BacklinkDto>),
}

/// A request with a client-chosen id, echoed back untouched so pipelined replies can be told apart.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Call {
    #[serde(default)]
    pub id: u64,
    pub request: Request,
}

/// A reply, always well-formed. `outcome` is a tagged enum, not `Result`, whose serde shape is
/// `{"Ok":…}`.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub id: u64,
    pub api_version: u32,
    pub outcome: Outcome,
}

#[allow(clippy::large_enum_variant)]
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Outcome {
    Ok { response: Response },
    Error { error: ApiError },
}

impl Reply {
    pub fn ok(id: u64, response: Response) -> Reply {
        Reply {
            id,
            api_version: API_VERSION,
            outcome: Outcome::Ok { response },
        }
    }

    pub fn err(id: u64, error: ApiError) -> Reply {
        Reply {
            id,
            api_version: API_VERSION,
            outcome: Outcome::Error { error },
        }
    }

    /// The reply as one line of JSON, newline included; serde escapes newlines inside strings,
    /// so a payload never breaks the framing. Serialization failure yields an error reply, not a panic.
    pub fn to_line(&self) -> String {
        match serde_json::to_string(self) {
            Ok(mut s) => {
                s.push('\n');
                s
            }
            Err(e) => {
                let fallback = Reply::err(
                    self.id,
                    ApiError::new(
                        crate::error::ErrorCode::Internal,
                        format!("reply could not be serialized: {e}"),
                    ),
                );
                // A plain literal, so the fallback cannot itself fail to serialize.
                serde_json::to_string(&fallback).unwrap_or_else(|_| {
                    format!(
                        r#"{{"id":{},"api_version":{API_VERSION},"outcome":{{"status":"error","error":{{"code":"internal","message":"unserializable"}}}}}}"#,
                        self.id
                    )
                }) + "\n"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_reads_as_a_method_and_params() {
        let json = serde_json::to_value(Request::GetBook { id: 3 }).unwrap();
        assert_eq!(json["method"], "get_book");
        assert_eq!(json["params"]["id"], 3);
    }

    #[test]
    fn a_parameterless_request_is_just_its_name() {
        let json = serde_json::to_string(&Request::ApiVersion).unwrap();
        assert_eq!(json, r#"{"method":"api_version"}"#);
        assert_eq!(
            serde_json::from_str::<Request>(&json).unwrap(),
            Request::ApiVersion
        );
    }

    /// An omitted `dry_run`/`new`/`overwrite` must never take the destructive reading.
    #[test]
    fn an_omitted_flag_takes_the_safe_default() {
        let r: Request =
            serde_json::from_str(r#"{"method":"import_file","params":{"path":"/x.epub"}}"#)
                .unwrap();
        assert_eq!(
            r,
            Request::ImportFile {
                path: "/x.epub".into(),
                new: false
            }
        );
        let r: Request = serde_json::from_str(
            r#"{"method":"convert_ebook","params":{"input":"a.epub","output":"b.azw3"}}"#,
        )
        .unwrap();
        assert_eq!(
            r,
            Request::ConvertEbook {
                input: "a.epub".into(),
                output: "b.azw3".into(),
                overwrite: false
            }
        );
    }

    #[test]
    fn a_reply_round_trips() {
        let reply = Reply::ok(9, Response::Id(42));
        let line = reply.to_line();
        assert!(line.ends_with('\n'));
        assert_eq!(
            serde_json::from_str::<Reply>(line.trim_end()).unwrap(),
            reply
        );
    }

    #[test]
    fn a_newline_in_the_payload_never_becomes_a_frame_break() {
        let reply = Reply::ok(1, Response::Text("line one\nline two\n".into()));
        let line = reply.to_line();
        assert_eq!(line.matches('\n').count(), 1, "{line}");
        assert_eq!(
            serde_json::from_str::<Reply>(line.trim_end()).unwrap(),
            reply
        );
    }

    #[test]
    fn an_error_reply_names_its_code() {
        let reply = Reply::err(
            2,
            ApiError::new(crate::error::ErrorCode::NotFound, "book id 3"),
        );
        let json: serde_json::Value = serde_json::from_str(reply.to_line().trim_end()).unwrap();
        assert_eq!(json["outcome"]["status"], "error");
        assert_eq!(json["outcome"]["error"]["code"], "not_found");
        assert_eq!(json["api_version"], API_VERSION);
    }
}
