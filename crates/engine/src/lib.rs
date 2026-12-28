//! bookmole engine: metadata search, imports, storage and the note vault.
//! Does no terminal I/O; frontends drive it through [`Engine`].
#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]

pub mod anchor;
pub mod apple_books;
mod based;
pub mod book;
pub mod book_store;
pub mod calibre;
pub mod cite;
pub mod citekey;
pub mod cloud_folder;
pub mod config;
pub mod copies;
pub mod crash;
pub mod data_dir;
pub mod device;
pub mod diagnostic;
/// The physical shape of one edition as proportions; height is 1.0 and the frontend picks the unit.
pub mod edition;
pub mod enrich;
pub mod epub;
pub mod error;
pub mod events;
pub mod files;
pub mod flashcards;
pub mod folders;
pub mod goodreads;
pub mod highlight_origin;
pub mod history;
pub mod identifiers;
pub mod identify;
pub mod images;
pub mod kindle_clippings;
pub mod kindle_notebook;
pub mod kinds;
pub mod ko_statistics;
pub mod koreader;
pub mod library;
pub mod links;
pub mod lists;
/// The one answer to "is this the book I already have"; internal, frontends use import paths.
pub(crate) mod matching;
pub mod names;
mod note_files;
pub mod note_graph;
mod note_kinds;
mod notebook;
pub mod notes;
pub mod partial_md5;
pub mod passage;
pub mod pdf;
mod pdf_content;
pub mod pdf_helper;
mod pdf_measure;
pub mod plugin;
pub mod preview;
pub mod progress;
pub mod providers;
pub mod query;
pub mod refs;
mod removal;
pub mod search;
pub mod sort;
pub mod spreadsheet;
pub mod storage;
mod store_fs;
pub mod store_path;
pub(crate) mod sync;
mod type1;
pub(crate) mod volumes;
pub mod watch;
pub mod wireless;
mod xmlscan;
pub mod zotero;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use reqwest::Client;

pub use apple_books::{
    AppleBooksBook, AppleBooksReport, AssetMatch, AssetOutcome, import_apple_books,
    link_apple_books_asset,
};
pub use based::{BasedBody, StoredNow, both_versions, holds_version_markers};
pub use book::{Book, ReadingState, isbn10_to_13, normalize_isbn, series_index_text};
pub use book_store::{
    AddOutcome, AddedFile, AdoptRefusal, Adoption, CalibreCopyEntry, CalibreCopyOutcome,
    CalibreCopyReport, MoveOutcome, Presence, StoreCheck, StoreLocation, StoreMove, StoreState,
    StoredFile,
};
pub use calibre::{
    Calibre, CalibreBook, CalibreBookReport, CalibreMatch, CalibreReport, CalibreRowState,
    ImportOptions as CalibreImportOptions, UnmatchedCalibreBook,
};
pub use cloud_folder::{CloudFolder, CloudService, LibraryLocation};
pub use config::{EngineConfig, system_keychain_wanted};
pub use copies::{
    BookStanding, Copy, CopyFacts, CopyFile, CopyForm, CopyHighlightSource, CopyPlace,
    CopyStanding, HighlightOriginFact, LearnedFrom, LibraryCopies, LibraryCopyCounts, NewCopy,
    NewPlace, PlaceAttach, PlaceFile, PlaceKind, Tenure,
};
pub use crash::CrashContext;
pub use data_dir::{DATA_DIR_ENV, DataDirError, LIBRARY_FOLDER_NAME, Platform};
pub use device::{
    DeviceBook, DeviceScan, DeviceState, MountSync, candidate_mounts, is_koreader_mount,
    koreader_dir, mount_roots, offers_reader,
};
pub use diagnostic::{Diagnostic, DiagnosticKind, ErrorClass, Severity};
pub use edition::{EditionShape, ShapeSource};
pub use enrich::{
    EnrichCandidate, EnrichMatch, EnrichOutcome, EnrichReport, FieldChange, HeldField,
};
pub use epub::{TableOfContents, TocEntry};
pub use error::{EngineError, Result};
pub use events::{EVENTS_PAGE_MAX, Event, EventChange, EventKind, EventPage, EventStream};
pub use files::{
    FileIdentity, FileImportReport, FileMatch, FileOutcome, ImportOptions as FileImportOptions,
    KeptCopy,
};
pub use flashcards::{AnkiExport, SavedAnkiExport};
pub use folders::{ExpandedPaths, SkippedEntries};
pub use goodreads::{
    GoodreadsBookReport, GoodreadsMatch, GoodreadsReport, ImportOptions as GoodreadsImportOptions,
    TextOutcome, UnmatchedRow,
};
pub use highlight_origin::{
    HighlightImportSummary, HighlightMark, HighlightOrigin, IdentityScope, ImportedHighlight,
    ImportedOutcome, PosKind, normalize_passage, same_passages,
};
pub use history::{
    DayRun, HistoryCompare, HistoryFigures, HistoryGroup, HistoryMetric, HistoryRead,
    HistoryRecord, HistoryRecords, HistorySeries, HistorySpan, HistorySplit, KeptRow, SavedCsv,
    SeriesBucket, SeriesPart, SeriesQuery, SourceName,
};
pub use identify::{FoundIdentifier, FoundIn, IdentifyReport, ItemLookup, ItemResult, RecordSaved};
pub use ko_statistics::{StatsImportReport, statistics_db};
pub use koreader::{
    BookImportStats, ImportReport, KoStats, KoStatus, KoSummary, MatchCandidate, MatchMethod,
    PullReport,
};
pub use library::{LibraryCounts, LibraryRow, LibraryTable};
pub use lists::{
    BookList, EntryShow, EntrySort, ListEntry, ListMembership, ListSort, ListSummary, ListTimeline,
    ShelfSuggestion, TIMELINE_MIN_DATED,
};
pub use note_files::{NoteFileUnwritten, NoteFilesOutcome, UnwrittenReason};
pub use note_graph::{GraphEdgeKind, GraphScope};
pub use notebook::{
    GraphEdgeView, GraphNodeView, LinkPreview, MAX_UTC_OFFSET_MINUTES, NoteGraphView, NoteLink,
    NoteRow, NoteRowQuery, ReadMark, ThreadSummary,
};
pub use notes::{
    CreatedNote, EXCERPT_CAP, KindRefusal, LINK_PARAGRAPH_CAP, LinkContext, LinkDirection,
    LinkParagraph, NewNoteInput, NoteAnchor, NoteKind, NotePart, PartMarker, VaultReconcile,
};
pub use partial_md5::partial_md5;
pub use pdf::{PdfInfo, pdf_info};
pub use pdf_helper::PdfUnread;
pub use pdf_helper::{end_helpers, run_helper_if_asked};
pub use plugin::{
    InstallReport, PLUGIN_DIR_NAME, PLUGIN_VERSION, Pairing, PluginCondition, PluginRefusal,
    PluginStatus, UninstallReport,
};
pub use progress::{Fraction, FractionSource, Progress};
pub use providers::ItemRecord;
pub use providers::googlebooks::{KeyVerdict, verify_key as verify_google_key};
pub use providers::{ProviderId, SearchRequest};
pub use removal::{FileKept, RemovedFile, RemovedNow};
pub use search::held::Held;
pub use search::session::{
    Correction, HeldList, HeldRow, ProviderState, ProviderStatus, QueryReading, SearchScope,
    SearchSnapshot, WorkRow,
};
pub use search::wellknown::{Unavailable as OfflineIndexUnavailable, WellKnownWork};
pub use search::works::{Edition, WorkResult};
pub use search::{FieldClaim, IsbnLookup, RankedResult, SearchOutcome};
pub use storage::imported_identity_hash;
pub use storage::{
    ActivitySummary, AnnotationAlternative, BookDuplicates, BookFile, BookFilter, BookMatch,
    BookQuery, BookSort, BookSummary, BookTag, BooksAlike, Confidence, CopyDuplicates, DayActivity,
    DayRange, DuplicateKind, FieldSource, FillStats, FlashcardRow, HiddenTie, Highlight,
    HighlightPosition, ItemCandidate, ItemField, ItemIdentifier, ItemPart, ItemSuggestion,
    KindFilter, LibraryScope, MAX_LOCATOR_LEN, MergeReport, Moment, MomentKind, MonthActivity,
    NewHighlight, NewReadingEvent, NoteCitations, NoteRecord, NoteScope, OutgoingLink,
    PairedDevice, PossibleDuplicates, REMOVAL_WAIT_SECS, RESURFACE_REST_DAYS, RUN_MIN_DAYS, Rating,
    RatingScale, ReadCount, ReadNumbering, Reading, ReadingDuplicates, ReadingEvent, ReadingFilter,
    ReadingQuery, ReadingRow, ReadingSort, ReadingYears, ReadingsAlike, RefillReport, RemovedBook,
    ResurfaceReason, Resurfaced, ResurfacedPassage, SearchHit, SearchSource, Setting, Source,
    StatusFilter, Storage, parse_local_date,
};
pub use storage::{FileHome, FileHomeRow, NoteFileNotice, NoteFileNoticeKind};

/// A book tied to another as its part or its whole, and what the tie says.
#[derive(Debug, Clone)]
pub struct RelatedItem {
    pub book: Book,
    pub tie: ItemPart,
}
pub use storage::{GoneBook, LeftBookFile, RemovalNotice, RemovalNoticeKind};
pub use sync::SyncArrivals;
#[cfg(feature = "internals")]
#[doc(hidden)]
pub use sync::test_server;
#[cfg(feature = "internals")]
#[doc(hidden)]
pub use sync::test_site;
pub use sync::{
    DEFAULT_SERVER as DEFAULT_HOSTED_SERVER, DEFAULT_SITE as DEFAULT_HOSTED_SITE, DeviceProof,
    DropOutcome, FetchOutcome, FileRefusal, FileSync, FileTransfer, FilesFailure, FilesOutcome,
    FilesPaused, HostedLink, HostedLinkAbandoned, HostedLinkStage, HostedLinkStarted,
    HostedLinkStatus, LetGo, MovedWork, RecoveryCode, SecretsKept, SyncBackoff, SyncConflict,
    SyncDevice, SyncDevices, SyncDue, SyncEnded, SyncError, SyncFeature, SyncIfDue,
    SyncLibraryStatus, SyncOutcome, SyncRemoval, SyncRow, SyncRowPlace, SyncRowTooLarge,
    SyncSchedule, SyncStanding, SyncState, SyncStatus, SyncTitled, SyncedFile, default_device_name,
};
pub use sync::{SYNC_NOTICES_PER_KIND, SyncNotice, SyncNoticeMark, SyncStops, SyncTold};
pub use watch::{
    MOUNT_QUIET, MountEvent, MountStir, MountWatcher, VAULT_QUIET, VaultEvent, VaultStir,
    VaultWatcher, watch_mounts,
};
pub use wireless::{ListenerMode, ListenerStatus, WirelessRefusal};

use providers::arxiv::ArxivProvider;
use providers::crossref::CrossrefProvider;
use providers::googlebooks::GoogleBooksProvider;
use providers::openalex::OpenAlexProvider;
use providers::openlibrary::OpenLibraryProvider;
use providers::{Manners, MetadataProvider};

struct ProviderManners {
    open_library: Arc<Manners>,
    google_books: Arc<Manners>,
    crossref: Arc<Manners>,
    arxiv: Arc<Manners>,
    openalex: Arc<Manners>,
}

fn roster_of(
    chosen: &HashMap<ProviderId, bool>,
    google_key: bool,
) -> Vec<(ProviderId, providers::ProviderAvailability)> {
    ProviderId::ALL
        .into_iter()
        .map(|id| {
            let has_key = match id {
                ProviderId::OpenLibrary
                | ProviderId::Crossref
                | ProviderId::Arxiv
                | ProviderId::OpenAlex => false,
                ProviderId::GoogleBooks => google_key,
            };
            (
                id,
                providers::availability(id, chosen.get(&id).copied(), has_key),
            )
        })
        .collect()
}

/// A provider that is off is not built, so nothing can send it anything.
/// Google Books is built only with the user's own key; keyless it answers 429.
fn build_providers(
    client: &Client,
    key: Option<String>,
    chosen: &HashMap<ProviderId, bool>,
    manners: &ProviderManners,
) -> Vec<Box<dyn MetadataProvider>> {
    let mut list: Vec<Box<dyn MetadataProvider>> = Vec::new();
    for (id, availability) in roster_of(chosen, key.is_some()) {
        if availability != providers::ProviderAvailability::Ready {
            continue;
        }
        match id {
            ProviderId::OpenLibrary => list.push(Box::new(
                OpenLibraryProvider::new(client.clone()).with_manners(manners.open_library.clone()),
            )),
            ProviderId::GoogleBooks => list.push(Box::new(
                GoogleBooksProvider::new(client.clone(), key.clone())
                    .with_manners(manners.google_books.clone()),
            )),
            ProviderId::Crossref => list.push(Box::new(
                CrossrefProvider::new(client.clone()).with_manners(manners.crossref.clone()),
            )),
            ProviderId::Arxiv => list.push(Box::new(
                ArxivProvider::new(client.clone()).with_manners(manners.arxiv.clone()),
            )),
            // Its own client, which follows no redirect off its host and sends no `Referer`.
            ProviderId::OpenAlex => match OpenAlexProvider::new() {
                Ok(p) => list.push(Box::new(p.with_manners(manners.openalex.clone()))),
                Err(e) => tracing::warn!(error = %e, "OpenAlex left out: no client for it"),
            },
        }
    }
    list
}

/// The providers a search asks, and those that answer only an identifier of their own.
type ProviderLists = (
    Vec<Box<dyn MetadataProvider>>,
    Vec<Box<dyn MetadataProvider>>,
);

fn split_providers(all: Vec<Box<dyn MetadataProvider>>) -> ProviderLists {
    all.into_iter().partition(|p| p.id().searches_books())
}

struct WellKnownCell {
    loader: search::wellknown::Loader,
    open: tokio::sync::OnceCell<
        std::result::Result<Arc<search::wellknown::WellKnown>, search::wellknown::Unavailable>,
    >,
}

impl WellKnownCell {
    fn new(loader: search::wellknown::Loader) -> Arc<Self> {
        Arc::new(WellKnownCell {
            loader,
            open: tokio::sync::OnceCell::new(),
        })
    }
}

fn wellknown_loader(db_url: &str) -> search::wellknown::Loader {
    let path = db_url
        .strip_prefix("sqlite://")
        .or_else(|| db_url.strip_prefix("sqlite:"))
        .map(|p| p.split('?').next().unwrap_or(p));
    match path {
        Some(p) if !p.is_empty() && !p.contains(":memory:") => {
            let dir = Path::new(p)
                .parent()
                .filter(|d| !d.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            search::wellknown::Loader::Embedded { dir }
        }
        _ => search::wellknown::Loader::None,
    }
}

fn flatten(done: SearchSnapshot) -> SearchOutcome {
    SearchOutcome {
        results: done
            .works
            .into_iter()
            .map(|row| RankedResult {
                score: row.work.score,
                sources: row.work.sources.clone(),
                book: row.work.flattened().clone(),
                shelf_id: row.work.held.certain(),
                claims: row.work.flattened_claims(),
            })
            .collect(),
        warnings: done.warnings,
    }
}

/// A client's claims checked against the book columns; a provider claim never names `user`.
fn claimed_columns(claims: &[FieldClaim]) -> Result<Vec<(&'static str, storage::Source)>> {
    let mut out: Vec<(&'static str, storage::Source)> = Vec::with_capacity(claims.len());
    for claim in claims {
        let field = storage::provider_columns()
            .find(|c| *c == claim.field)
            .ok_or_else(|| {
                EngineError::InvalidInput(format!(
                    "{:?} is not a book field a provider supplies",
                    claim.field
                ))
            })?;
        if out.iter().any(|(f, _)| *f == field) {
            return Err(EngineError::InvalidInput(format!(
                "{field} is claimed more than once"
            )));
        }
        out.push((field, claim.provider.into()));
    }
    Ok(out)
}

fn suggestion_query(title: &str, author: Option<&str>) -> String {
    match author {
        Some(a) if !a.is_empty() => format!("{title} by {a}"),
        _ => title.to_string(),
    }
}

#[derive(Debug, Clone, Default)]
pub struct WorkSuggestions {
    pub suggestions: Vec<WorkSuggestion>,
    /// The offline index was not there (it never says what was typed).
    pub warnings: Vec<Diagnostic>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkSuggestion {
    pub title: String,
    pub author: Option<String>,
    pub year: Option<i64>,
    pub source: SuggestionSource,
    pub query: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SuggestionSource {
    Library {
        book_id: i64,
    },
    WellKnown {
        wikidata: String,
        ol_works: Vec<String>,
    },
}

/// Sets every cover field together: a width without the path it measures describes the wrong image.
fn write_cover_onto(book: &mut Book, cover: &images::CoverFile) {
    book.cover_path = Some(cover.path.display().to_string());
    book.cover_thumb_path = cover.thumb_path.as_ref().map(|p| p.display().to_string());
    book.cover_width = cover.metrics.map(|m| m.width);
    book.cover_height = cover.metrics.map(|m| m.height);
    book.cover_accent = cover.metrics.map(|m| m.accent);
}

fn read<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|e| e.into_inner())
}

fn write<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(|e| e.into_inner())
}

pub struct Engine {
    /// Private so frontends go through the facade; [`Engine::storage`] exists only behind `internals`.
    storage: Storage,
    config: EngineConfig,
    /// Behind a lock so a key change can rebuild it through `&self`.
    /// The `Arc` is cloned out so no guard is held across a slow search.
    providers: RwLock<Arc<Vec<Box<dyn MetadataProvider>>>>,
    /// Built beside `providers` and kept apart from them, so no search or ISBN lookup asks one.
    item_providers: RwLock<Arc<Vec<Box<dyn MetadataProvider>>>>,
    /// The live key; `EngineConfig::google_api_key` is only the seed and goes stale after a change.
    google_api_key: RwLock<Option<String>>,
    /// User-Agent is `bookmole/<version>` and nothing that identifies the user to a provider.
    client: Client,
    manners: ProviderManners,
    provider_choices: RwLock<HashMap<ProviderId, bool>>,
    searches: search::session::Registry,
    /// Opened on first use, not at `open`: the first build takes seconds.
    wellknown: RwLock<Arc<WellKnownCell>>,
    calibre: Calibre,
    wireless: Arc<wireless::Listener>,
    apple_books_root: Option<PathBuf>,
    sync: sync::Slot,
    covers: images::CoverClient,
    zotero_turn: zotero::Turn,
    /// Held across a Preview rescan, so a second waits and then finds the first's work done.
    preview_turn: tokio::sync::Mutex<()>,
}

async fn reroot_covers(storage: &Storage, images_dir: &Path) {
    let rows = match storage.cover_paths().await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e, "could not read cover paths to re-root them");
            return;
        }
    };
    let mut moved = 0usize;
    for (id, cover, thumb) in rows {
        let new_cover = cover
            .as_deref()
            .and_then(|c| images::rerooted(c, images_dir));
        let new_thumb = thumb
            .as_deref()
            .and_then(|t| images::rerooted(t, images_dir));
        if new_cover.is_none() && new_thumb.is_none() {
            continue;
        }
        let cover = new_cover.map(|p| p.display().to_string()).or(cover);
        let thumb = new_thumb.map(|p| p.display().to_string()).or(thumb);
        match storage
            .reroot_cover(id, cover.as_deref(), thumb.as_deref())
            .await
        {
            Ok(()) => moved += 1,
            Err(e) => tracing::warn!(book_id = id, error = %e, "could not re-root a cover"),
        }
    }
    if moved > 0 {
        tracing::info!(moved, "covers pointed into this library's images folder");
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewPlaceRescan {
    pub copy_id: i64,
    pub path: PathBuf,
    pub outcome: preview::RescanOutcome,
    /// Empty unless `outcome` is `Reimported`.
    pub summary: HighlightImportSummary,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreviewBookImport {
    pub places: Vec<PreviewPlaceRescan>,
    pub totals: HighlightImportSummary,
}

fn add_counts(totals: &mut HighlightImportSummary, place: &HighlightImportSummary) {
    totals.inserted += place.inserted;
    totals.updated += place.updated;
    totals.unchanged += place.unchanged;
    totals.removed += place.removed;
    totals.unparsed += place.unparsed;
}

fn named_file(path: &Path, extensions: &[&str], what: &str) -> Result<()> {
    existing_file(path)?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    if !ext.is_some_and(|e| extensions.contains(&e.as_str())) {
        return Err(EngineError::InvalidInput(format!(
            "{} is not {what}",
            path.display()
        )));
    }
    Ok(())
}

fn existing_file(path: &Path) -> Result<()> {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(EngineError::NotFound(format!("{}", path.display())));
        }
        Err(e) => {
            return Err(EngineError::InvalidInput(format!(
                "cannot read {}: {e}",
                path.display()
            )));
        }
    };
    if !meta.is_file() {
        return Err(EngineError::InvalidInput(format!(
            "{} is not a file",
            path.display()
        )));
    }
    Ok(())
}

/// On a library that syncs, writes the files of notes that arrived before this version or whose
/// writing a sync did not finish. A failure is logged; the next sync carries on.
async fn bring_in_note_files(storage: &Storage, vault: &Path) {
    let synced = match storage.pool().acquire().await {
        Ok(mut conn) => sync::installed(&mut conn).await.unwrap_or(false),
        Err(_) => false,
    };
    if !synced {
        return;
    }
    let done = async {
        note_files::take_stock(storage, vault).await?;
        note_files::bring_in(storage, vault).await
    }
    .await;
    if let Err(e) = done {
        tracing::warn!(class = ?ErrorClass::from(&e), "could not write notes' files at open");
    }
}

async fn reconcile_book_store(storage: &Storage, default_root: &Path) {
    let reconciled = async {
        let location = store_location_of(storage, default_root).await?;
        book_store::reconcile(storage, &location).await
    }
    .await;
    if let Err(e) = reconciled {
        tracing::warn!(class = ?ErrorClass::from(&e), "could not finish the book store's moves");
    }
}

/// The book store's folder and its state, by metadata only: nothing is written into it.
async fn store_location_of(storage: &Storage, default_root: &Path) -> Result<StoreLocation> {
    let home = storage.file_home().await?;
    let is_default = home.root.is_none();
    let root = home
        .root
        .map(PathBuf::from)
        .unwrap_or_else(|| default_root.to_path_buf());
    let state = book_store::state_of(&root, is_default, home.store_id.as_deref());
    let cloud = cloud_folder::cloud_folder(&root);
    Ok(StoreLocation {
        root,
        is_default,
        state,
        cloud,
        adoption: None,
    })
}

/// `path` with `.` and `..` taken out by its text alone: the reader's spelling, links kept.
fn lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// [`lexical`], then with any part that exists resolved through its links, so two spellings of one
/// folder compare equal.
fn normalized(path: &Path) -> PathBuf {
    let lexical = lexical(path);
    let mut existing = lexical.clone();
    let mut rest = Vec::new();
    while !existing.exists() {
        match (
            existing.file_name().map(|n| n.to_os_string()),
            existing.parent(),
        ) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                existing = parent.to_path_buf();
            }
            _ => return lexical,
        }
    }
    let mut out = std::fs::canonicalize(&existing).unwrap_or(existing);
    for name in rest.into_iter().rev() {
        out.push(name);
    }
    out
}

pub(crate) struct ReadableFile {
    pub path: PathBuf,
    pub sha256: String,
}

impl Engine {
    pub async fn open(config: EngineConfig) -> Result<Engine> {
        std::fs::create_dir_all(&config.images_dir)?;
        std::fs::create_dir_all(&config.files_dir)?;
        std::fs::create_dir_all(&config.vault_dir)?;
        if let Some(db_path) = config.db_url.strip_prefix("sqlite://")
            && let Some(parent) = Path::new(db_path).parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let client = Client::builder()
            .user_agent(concat!("bookmole/", env!("CARGO_PKG_VERSION")))
            .build()?;
        let storage = Storage::open_with_vault(&config.db_url, Some(&config.vault_dir)).await?;
        reroot_covers(&storage, &config.images_dir).await;
        reconcile_book_store(&storage, &config.books_dir).await;
        bring_in_note_files(&storage, &config.vault_dir).await;
        if let Err(e) = storage.purge_search_cache(storage::now_unix()).await {
            tracing::warn!(class = ?ErrorClass::from(&e), "could not purge kept searches");
        }
        let key = config.google_api_key.clone();
        let manners = ProviderManners {
            open_library: Arc::new(Manners::open_library()),
            google_books: Arc::new(Manners::google_books()),
            crossref: Arc::new(Manners::crossref()),
            arxiv: Arc::new(Manners::arxiv()),
            openalex: Arc::new(Manners::openalex()),
        };
        let provider_choices = storage.provider_settings().await?;
        let (providers, item_providers) = split_providers(build_providers(
            &client,
            key.clone(),
            &provider_choices,
            &manners,
        ));
        let calibre = Calibre::detect(config.calibre_bin_dir.as_deref());
        let wellknown = wellknown_loader(&config.db_url);
        let keychain: Option<Arc<dyn sync::keychain::Keychain>> = config
            .system_keychain
            .then(|| Arc::new(sync::keychain::SystemKeychain::default()) as _);
        let zotero_turn = zotero::Turn::of(&config.db_url);
        let engine = Engine {
            storage,
            config,
            providers: RwLock::new(Arc::new(providers)),
            item_providers: RwLock::new(Arc::new(item_providers)),
            google_api_key: RwLock::new(key),
            client,
            manners,
            provider_choices: RwLock::new(provider_choices),
            searches: search::session::Registry::default(),
            wellknown: RwLock::new(WellKnownCell::new(wellknown)),
            calibre,
            wireless: Arc::new(wireless::Listener::new()),
            apple_books_root: apple_books::default_root(),
            sync: sync::Slot::with_keychain(keychain),
            covers: images::CoverClient::new()?,
            zotero_turn,
            preview_turn: tokio::sync::Mutex::new(()),
        };
        engine.move_sync_secret_to_keychain().await;
        engine.forget_grant_revoked_at_open().await;
        engine.remove_keychain_left_at_open().await;
        if let Err(e) = engine.remove_due_unsynced().await {
            tracing::warn!(class = ?ErrorClass::from(&e), "could not remove books for good");
        }
        Ok(engine)
    }

    /// For the engine's own integration tests; behind `internals` so shipped frontends cannot use it.
    #[cfg(any(test, feature = "internals"))]
    #[doc(hidden)]
    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    pub fn db_url(&self) -> &str {
        &self.config.db_url
    }

    pub fn images_dir(&self) -> &Path {
        &self.config.images_dir
    }

    pub fn vault_dir(&self) -> &Path {
        &self.config.vault_dir
    }

    pub fn files_dir(&self) -> &Path {
        &self.config.files_dir
    }

    pub fn log_dir(&self) -> &Path {
        &self.config.log_dir
    }

    /// Judged on the database's folder, never the vault's: the vault is plain markdown, safe to sync.
    pub fn library_location(&self) -> LibraryLocation {
        let mut location = LibraryLocation::of(&self.config.db_url, cloud_folder::cloud_folder);
        location.database_dir = location
            .database_dir
            .map(|d| std::path::absolute(&d).unwrap_or(d));
        location
    }

    /// The live key, which after a runtime change differs from the one `EngineConfig` was built with.
    pub fn google_api_key(&self) -> Option<String> {
        read(&self.google_api_key).clone()
    }

    /// Swaps the key (or clears it) and rebuilds the provider list.
    pub fn set_google_api_key(&self, key: Option<String>) {
        *write(&self.google_api_key) = key.clone();
        self.rebuild_providers();
    }

    fn rebuild_providers(&self) {
        let key = read(&self.google_api_key).clone();
        let chosen = read(&self.provider_choices).clone();
        let (books, items) =
            split_providers(build_providers(&self.client, key, &chosen, &self.manners));
        *write(&self.providers) = Arc::new(books);
        *write(&self.item_providers) = Arc::new(items);
    }

    /// Replaces the provider list for tests; a later `set_google_api_key` rebuilds it and undoes this.
    #[cfg(feature = "internals")]
    #[doc(hidden)]
    pub fn replace_providers(&self, providers: Vec<Box<dyn MetadataProvider>>) {
        let (books, items) = split_providers(providers);
        *write(&self.providers) = Arc::new(books);
        *write(&self.item_providers) = Arc::new(items);
    }

    /// Fetches covers for tests from loopback over plain HTTP, whatever host a URL names.
    #[cfg(feature = "internals")]
    #[doc(hidden)]
    pub fn fetch_covers_from_loopback(&mut self) {
        self.covers = images::CoverClient::loopback();
    }

    /// The providers a search, an ISBN lookup or an enrichment asks.
    fn providers(&self) -> Arc<Vec<Box<dyn MetadataProvider>>> {
        read(&self.providers).clone()
    }

    /// The providers that answer only an identifier of their own (a DOI, an arXiv id).
    fn item_providers(&self) -> Arc<Vec<Box<dyn MetadataProvider>>> {
        read(&self.item_providers).clone()
    }

    /// Federated search. Free text alone is parsed (title, author, ISBN) and ranked against every
    /// reading; a fielded request keeps its literal meaning.
    // The query is the user's private reading: `skip` keeps it out of the span.
    ///
    /// Free text runs a search session to its end, flattened to one record per work. `shelf_id` is only
    /// ever [`Held::Certain`] there: it means *Enter opens this book*, so a likely match is not enough.
    #[tracing::instrument(skip_all, fields(has_isbn = req.isbn.is_some()))]
    pub async fn search(&self, req: &SearchRequest) -> Result<SearchOutcome> {
        let mut req = req.clone();
        if let Some(raw) = &req.isbn {
            req.isbn =
                Some(normalize_isbn(raw).ok_or_else(|| EngineError::InvalidIsbn(raw.clone()))?);
        }
        match search::free_text(&req) {
            Some(text) => {
                let session = self
                    .begin_search(
                        "search-direct".into(),
                        text,
                        SearchScope::Everything,
                        req.limit,
                        search::session::Mode::ToDone,
                    )
                    .await?;
                Ok(flatten(session.finish().await))
            }
            None => {
                let mut outcome = search::federated_search(&self.providers(), &req).await?;
                for r in &mut outcome.results {
                    r.shelf_id = self.shelf_of(&r.book).await?;
                }
                Ok(outcome)
            }
        }
    }

    async fn begin_search(
        &self,
        id: String,
        text: &str,
        scope: SearchScope,
        limit: u32,
        mode: search::session::Mode,
    ) -> Result<search::session::SearchSession> {
        self.begin_search_as(id, text, scope, limit, mode, false)
            .await
    }

    async fn begin_search_as(
        &self,
        id: String,
        text: &str,
        scope: SearchScope,
        limit: u32,
        mode: search::session::Mode,
        literal: bool,
    ) -> Result<search::session::SearchSession> {
        // A provider in the list is ready whatever the settings say, so a test-replaced list is asked as
        // given.
        let providers = self.providers();
        let availability = roster_of(
            &read(&self.provider_choices),
            read(&self.google_api_key).is_some(),
        )
        .into_iter()
        .filter(|(id, _)| id.searches_books())
        .map(|(id, a)| {
            let built = providers.iter().any(|p| p.id() == id);
            let a = match (built, a) {
                (true, _) => providers::ProviderAvailability::Ready,
                (false, providers::ProviderAvailability::Ready) => {
                    providers::ProviderAvailability::Off
                }
                (false, other) => other,
            };
            (id, a)
        })
        .collect();
        let roster = search::session::Roster {
            providers,
            availability,
        };
        let (wellknown, missing) = match self.wellknown().await {
            Ok(w) => (Some(w), None),
            Err(why) => (None, Some(why)),
        };
        search::session::SearchSession::start_with(
            id,
            text,
            scope,
            limit,
            roster,
            Some(self.storage.clone()),
            mode,
            search::session::Extras {
                wellknown,
                missing,
                literal,
            },
        )
        .await
    }

    async fn wellknown(
        &self,
    ) -> std::result::Result<Arc<search::wellknown::WellKnown>, search::wellknown::Unavailable>
    {
        let cell = read(&self.wellknown).clone();
        cell.open
            .get_or_init(|| async {
                search::wellknown::WellKnown::open(&cell.loader)
                    .await
                    .map(Arc::new)
            })
            .await
            .clone()
    }

    #[cfg(feature = "internals")]
    #[doc(hidden)]
    pub fn use_wellknown(&self, loader: search::wellknown::Loader) {
        *write(&self.wellknown) = WellKnownCell::new(loader);
    }

    /// Suggestions as you type: held books, then well-known works, best known first.
    /// Never asks a provider; without the offline index only the library answers, with a warning.
    // `skip_all`: what is typed is the reader's private reading.
    #[tracing::instrument(skip_all)]
    pub async fn suggest_works(&self, prefix: &str, limit: usize) -> Result<WorkSuggestions> {
        let limit = limit.clamp(1, 20);
        let mut out = WorkSuggestions::default();
        if prefix.trim().is_empty() {
            return Ok(out);
        }
        let mine = self
            .storage
            .search_books_ranked(prefix, &BookFilter::default(), LibraryScope::All, limit)
            .await?;
        for (book, _) in mine {
            let Some(book_id) = book.id else { continue };
            let title = book.title.clone().unwrap_or_default();
            let author = book.authors_in_display_order().into_iter().next();
            out.suggestions.push(WorkSuggestion {
                query: suggestion_query(&title, author.as_deref()),
                title,
                author,
                year: book.publish_year,
                source: SuggestionSource::Library { book_id },
            });
        }
        match self.wellknown().await {
            Ok(wk) => {
                for h in wk.suggest(prefix, limit).await? {
                    if out.suggestions.len() >= limit * 2 {
                        break;
                    }
                    out.suggestions.push(WorkSuggestion {
                        query: suggestion_query(&h.title, h.author.as_deref()),
                        title: h.title,
                        author: h.author,
                        year: h.year.map(i64::from),
                        source: SuggestionSource::WellKnown {
                            wikidata: format!("Q{}", h.wikidata),
                            ol_works: h.ol_works,
                        },
                    });
                }
            }
            Err(
                why @ (search::wellknown::Unavailable::NotInThisBuild
                | search::wellknown::Unavailable::Failed(_)),
            ) => {
                out.warnings
                    .push(Diagnostic::offline_index_unavailable(why));
            }
            Err(search::wellknown::Unavailable::NotConfigured) => {}
        }
        Ok(out)
    }

    #[tracing::instrument(skip_all)]
    pub async fn start_search_as_typed(
        &self,
        text: &str,
        scope: SearchScope,
        limit: u32,
    ) -> Result<SearchSnapshot> {
        let limit = limit.clamp(1, 40);
        let session = self
            .begin_search_as(
                self.searches.mint(),
                text,
                scope,
                limit,
                search::session::Mode::Progressive,
                true,
            )
            .await?;
        Ok(self.searches.insert(session).snapshot())
    }

    #[tracing::instrument(skip_all)]
    pub async fn search_as_typed(&self, req: &SearchRequest) -> Result<SearchOutcome> {
        match search::free_text(req) {
            Some(text) => {
                let session = self
                    .begin_search_as(
                        "search-direct".into(),
                        text,
                        SearchScope::Everything,
                        req.limit,
                        search::session::Mode::ToDone,
                        true,
                    )
                    .await?;
                Ok(flatten(session.finish().await))
            }
            None => self.search(req).await,
        }
    }

    /// Starts a search session and returns its first snapshot; `limit` is at most 40.
    /// Poll with [`Engine::poll_search`], end with [`Engine::end_search`].
    #[tracing::instrument(skip_all)]
    pub async fn start_search(
        &self,
        text: &str,
        scope: SearchScope,
        limit: u32,
    ) -> Result<SearchSnapshot> {
        let limit = limit.clamp(1, 40);
        let session = self
            .begin_search(
                self.searches.mint(),
                text,
                scope,
                limit,
                search::session::Mode::Progressive,
            )
            .await?;
        Ok(self.searches.insert(session).snapshot())
    }

    /// The next snapshot after `after_revision`, waiting up to `wait` (capped at 1.5 s).
    /// `NotFound` for a session that ended, went idle or never started.
    pub async fn poll_search(
        &self,
        session: &str,
        after_revision: u64,
        wait: std::time::Duration,
    ) -> Result<SearchSnapshot> {
        let s = self.searches.get(session)?;
        Ok(s.poll(after_revision, wait).await)
    }

    pub fn end_search(&self, session: &str) -> bool {
        self.searches.end(session)
    }

    /// Books in the library that answer `query`, best first, at most `limit`.
    /// Reads only the books index; no provider is reachable from here.
    // `skip_all`: the query is the reader's private reading.
    #[tracing::instrument(skip_all)]
    pub async fn search_library(&self, query: &str, limit: usize) -> Result<Vec<BookMatch>> {
        self.storage
            .search_books(
                query,
                &BookFilter::default(),
                LibraryScope::InLibrary,
                limit,
            )
            .await
    }

    pub fn search_providers(&self) -> Vec<(ProviderId, providers::ProviderAvailability)> {
        roster_of(
            &read(&self.provider_choices),
            read(&self.google_api_key).is_some(),
        )
    }

    pub async fn set_search_provider_enabled(
        &self,
        provider: ProviderId,
        enabled: bool,
    ) -> Result<()> {
        self.storage.set_provider_enabled(provider, enabled).await?;
        write(&self.provider_choices).insert(provider, enabled);
        self.rebuild_providers();
        Ok(())
    }

    pub async fn search_cache_status(&self) -> Result<storage::SearchCacheStatus> {
        self.storage.search_cache_status().await
    }

    /// Forgets kept searches, and with `records` the kept provider records too; no book is touched.
    pub async fn forget_searches(&self, records: bool) -> Result<()> {
        self.storage.forget_searches(records).await
    }

    /// The shelf's copy of a provider's book, matched on ISBN-13 then ISBN-10.
    /// A book without an ISBN is `None`: nothing else is stable enough to say it is the same one.
    /// A book in Recently deleted is not on the shelf; saving it again restores it.
    pub async fn shelf_of(&self, book: &Book) -> Result<Option<i64>> {
        for isbn in [book.isbn_13.as_deref(), book.isbn_10.as_deref()]
            .into_iter()
            .flatten()
        {
            if let Some(found) = self.storage.find_book_by_isbn(isbn).await?
                && let Some(id) = found.id
                && !self.storage.is_removed(id).await?
            {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    /// Direct edition lookup by ISBN, merging fields across providers asked concurrently.
    /// A failing provider is left out; [`Engine::lookup_isbn_reported`] reports it.
    // `skip_all`: a typed ISBN is a query, and a query is never in a span.
    #[tracing::instrument(skip_all)]
    pub async fn lookup_isbn(&self, raw: &str) -> Result<Option<Book>> {
        Ok(self.lookup_isbn_reported(raw).await?.book)
    }

    #[tracing::instrument(skip_all)]
    pub async fn lookup_isbn_reported(&self, raw: &str) -> Result<IsbnLookup> {
        let isbn = normalize_isbn(raw).ok_or_else(|| EngineError::InvalidIsbn(raw.to_string()))?;
        let outcome = search::lookup_isbn_result(&self.providers(), &isbn).await;
        Ok(IsbnLookup {
            book: outcome.results.into_iter().next().map(|r| r.book),
            warnings: outcome.warnings,
        })
    }

    /// [`Engine::lookup_isbn_reported`] as a search result: at most one, the same book, with the
    /// merge's per-field claims to hand to [`Engine::save_search_result`] and the library's copy in
    /// `shelf_id`. An ISBN no provider knows is an empty outcome.
    #[tracing::instrument(skip_all)]
    pub async fn lookup_isbn_result(&self, raw: &str) -> Result<SearchOutcome> {
        let isbn = normalize_isbn(raw).ok_or_else(|| EngineError::InvalidIsbn(raw.to_string()))?;
        let mut outcome = search::lookup_isbn_result(&self.providers(), &isbn).await;
        for r in &mut outcome.results {
            r.shelf_id = self.shelf_of(&r.book).await?;
        }
        Ok(outcome)
    }

    /// Saves (insert-or-merge) and returns the stored copy. A record is merged into the stored book
    /// one of its ISBNs finds, else into the stored book its `id` names, and is a new book only
    /// when neither finds one: a stored book sent back is never added a second time. An id is
    /// taken again by a new book once the book that held it goes; a record of such an id finds
    /// the book only with that book's `created_at`, so a record of the book that went never
    /// writes into the one that took its id.
    /// Writes no field provenance: the merged `Book` no longer says which provider supplied what.
    /// Its kind is the reader's, never the providers': one other than the kind the book shows is
    /// the reader's say, as with [`Engine::set_book_fields`], and the kind it shows writes nothing.
    pub async fn save_book(&self, book: &Book) -> Result<Book> {
        let mut book = book.clone();
        kinds::normalise_in(&mut book)?;
        let id = self.storage.save_book_shown(&book).await?;
        self.storage
            .get_book(id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("book id {id}")))
    }

    /// [`Engine::save_book`] for a search result: each field the result's `claims` name is stamped
    /// with its provider. A field the user owns keeps its value and its `user` stamp. A claim naming
    /// no column a provider supplies, or a column twice, is refused.
    pub async fn save_search_result(&self, book: &Book, claims: &[FieldClaim]) -> Result<Book> {
        let claims = claimed_columns(claims)?;
        self.save_book_claimed(book, &claims).await
    }

    /// [`Engine::save_search_result`], and whether it brought the book back from Recently
    /// deleted, as saving a book a removed one has the ISBN of does.
    pub async fn save_search_result_reported(
        &self,
        book: &Book,
        claims: &[FieldClaim],
    ) -> Result<(Book, bool)> {
        let before = self.removed_now().await?;
        let saved = self.save_search_result(book, claims).await?;
        Ok((saved, self.restored_since(&before).await?))
    }

    async fn save_book_claimed(
        &self,
        book: &Book,
        claims: &[(&'static str, storage::Source)],
    ) -> Result<Book> {
        let mut book = book.clone();
        kinds::normalise_in(&mut book)?;
        let id = self.storage.save_book_attributed(&book, claims).await?;
        self.storage
            .get_book(id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("book id {id}")))
    }

    pub async fn list_books(&self, query: &BookQuery) -> Result<Vec<Book>> {
        self.storage.list_books(query).await
    }

    pub async fn count_books(&self, filter: &BookFilter) -> Result<i64> {
        self.storage.count_books(filter).await
    }

    pub async fn book_summaries(&self, book_ids: &[i64]) -> Result<Vec<BookSummary>> {
        self.storage.book_summaries(book_ids).await
    }

    pub async fn get_book(&self, id: i64) -> Result<Option<Book>> {
        self.storage.get_book(id).await
    }

    /// One book per id, in the order asked; an id naming no book is left out.
    pub async fn book_faces(&self, book_ids: &[i64]) -> Result<Vec<Book>> {
        let mut seen: std::collections::HashMap<i64, Option<Book>> = Default::default();
        let mut out = Vec::with_capacity(book_ids.len());
        for id in book_ids {
            if !seen.contains_key(id) {
                seen.insert(*id, self.storage.get_book(*id).await?);
            }
            if let Some(Some(b)) = seen.get(id) {
                out.push(b.clone());
            }
        }
        Ok(out)
    }

    /// The JSON text a frontend stored under `key`; stored, never interpreted, and no secret belongs
    /// here.
    pub async fn get_setting(&self, key: &str) -> Result<Option<String>> {
        self.storage.get_setting(key).await
    }

    /// Refuses a key outside `[a-z0-9._-]{1,64}` and a value that is not JSON (`InvalidInput`).
    pub async fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.storage.set_setting(key, value).await
    }

    /// Every setting under `prefix`, a literal prefix where `""` is all, by key.
    pub async fn list_settings(&self, prefix: &str) -> Result<Vec<Setting>> {
        self.storage.list_settings(prefix).await
    }

    /// Shelf names other systems minted for this book: inert provenance, nothing reads them to decide.
    pub async fn book_tags(&self, book_id: i64) -> Result<Vec<BookTag>> {
        self.storage.book_tags(book_id).await
    }

    /// One row per book being read now (an open reading in state `reading`), most recently touched
    /// first. The [`Reading`] rides beside the [`Book`] because `Book`'s progress fields project the
    /// current reading.
    pub async fn currently_reading(&self, limit: i64) -> Result<Vec<(Book, Reading)>> {
        self.storage.list_open_readings(limit).await
    }

    pub async fn resolve_books(&self, selector: &str) -> Result<Vec<Book>> {
        self.resolve_books_in(selector, LibraryScope::All).await
    }

    /// [`Engine::resolve_books`] restricted to books in the library; a copy-less book on a list never
    /// answers.
    pub async fn resolve_library_books(&self, selector: &str) -> Result<Vec<Book>> {
        self.resolve_books_in(selector, LibraryScope::InLibrary)
            .await
    }

    async fn resolve_books_in(&self, selector: &str, scope: LibraryScope) -> Result<Vec<Book>> {
        // `@key` is a citation key; one no book holds may still be a title.
        if selector.trim_start().starts_with('@') {
            let mut cited = Vec::new();
            for id in self.storage.books_cited_as(selector).await? {
                let hit = self.storage.get_book(id).await?;
                cited.extend(self.in_scope(hit, scope).await?);
            }
            if !cited.is_empty() {
                return Ok(cited);
            }
        }
        // ISBN before id: a bare ISBN-13 also parses as an i64, so trying the id first never resolves it.
        if let Some(isbn) = normalize_isbn(selector) {
            let hit = self.storage.find_book_by_isbn(&isbn).await?;
            if let Some(book) = self.in_scope(hit, scope).await? {
                return Ok(vec![book]);
            }
        }
        if let Ok(id) = selector.parse::<i64>() {
            let hit = self.storage.get_book(id).await?;
            if let Some(book) = self.in_scope(hit, scope).await? {
                return Ok(vec![book]);
            }
        }
        self.storage.find_books_by_title_in(selector, scope).await
    }

    async fn in_scope(&self, book: Option<Book>, scope: LibraryScope) -> Result<Option<Book>> {
        let Some(book) = book else { return Ok(None) };
        let inside = match (scope, book.id) {
            (_, None) => false,
            (LibraryScope::All, Some(id)) => !self.storage.is_removed(id).await?,
            (LibraryScope::InLibrary, Some(id)) => self.storage.in_library(id).await?,
            (LibraryScope::NotInLibrary, Some(id)) => {
                !self.storage.is_removed(id).await? && !self.storage.in_library(id).await?
            }
        };
        Ok(inside.then_some(book))
    }

    /// Downloads the cover at the book's URL and makes it the cover of the stored book, adding
    /// the book by its ISBN where it has no id. A book already showing a cover sync carries keeps
    /// it, and `None` is returned: only [`Engine::fetch_cover`] replaces that.
    pub async fn download_cover(&self, book: &mut Book) -> Result<Option<PathBuf>> {
        self.download_cover_as(book, false).await
    }

    async fn download_cover_as(
        &self,
        book: &mut Book,
        replace_synced: bool,
    ) -> Result<Option<PathBuf>> {
        let Some(url) = book.cover_url.clone() else {
            return Ok(None);
        };
        let cover = self.download_cover_file(&url).await?;
        let id = match book.id {
            Some(id) => Some(id),
            // Not `upsert_book` for a known id: with no ISBN it inserts a duplicate row, ignoring
            // `Book::id`. Not `enrich_book` either: its no-clobber merge would keep the old file.
            // `set_cover` replaces.
            None if book.isbn_10.is_some() || book.isbn_13.is_some() => {
                Some(self.storage.upsert_book(book, None).await?)
            }
            None => None,
        };
        if let Some(id) = id {
            let synced = self.storage.shown_cover_of(id).await?.is_some();
            if synced && !replace_synced {
                return Ok(None);
            }
            // Asked for, the URL's cover replaces the covers sync carried: every device
            // downloads it again.
            let reference = if replace_synced {
                storage::CoverRef::Provider
            } else {
                storage::CoverRef::Keep
            };
            self.storage
                .set_cover_as(id, &cover, None, reference)
                .await?;
        }
        write_cover_onto(book, &cover);
        Ok(Some(cover.path))
    }

    /// Every cover download goes through here and so through [`images::CoverClient`]'s policy:
    /// https only, public hosts only, a size cap and an image check.
    async fn download_cover_file(&self, url: &str) -> Result<images::CoverFile> {
        self.covers.fetch(url, &self.config.images_dir).await
    }

    /// Back-fills measurements of covers already on disk; returns `(measured, unreadable)`.
    /// A missing or undecodable file is counted and skipped, and files are never renamed.
    pub async fn measure_stored_covers(&self) -> Result<(usize, usize)> {
        let mut measured = 0;
        let mut unreadable = 0;
        for (id, path) in self.storage.unmeasured_covers().await? {
            let measured_now =
                tokio::task::spawn_blocking(move || images::measure_stored(Path::new(&path)))
                    .await
                    .map_err(|e| EngineError::Other(format!("measuring a cover: {e}")))?;
            match measured_now {
                Ok(cover) if cover.metrics.is_some() => {
                    self.storage.set_cover(id, &cover, None).await?;
                    measured += 1;
                }
                _ => unreadable += 1,
            }
        }
        Ok((measured, unreadable))
    }

    pub async fn rebuild_sort_keys(&self) -> Result<usize> {
        self.storage.rebuild_sort_keys().await
    }

    /// Asks the providers about a book we already have and merges what they say.
    /// An explicit per-book action only: never automatic, and there is deliberately no bulk form.
    pub async fn enrich_book_from_providers(&self, book_id: i64) -> Result<EnrichReport> {
        let providers = self.providers();
        let mut report = enrich::enrich_metadata(&self.storage, &providers, book_id).await?;

        // The cover goes last and only where there is no file: the merge may have just supplied the URL.
        let book = self
            .storage
            .get_book(book_id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("book id {book_id}")))?;
        if book.cover_path.is_none()
            && self.storage.shown_cover_of(book_id).await?.is_none()
            && let Some(url) = book.cover_url.as_deref()
        {
            match self.download_cover_file(url).await {
                Ok(cover) => {
                    // The URL's supplier is the origin of the file fetched from it, `None` if the URL predates this
                    // run. The claim is on `cover_path` alone.
                    let source = report.source_of("cover_url");
                    self.storage.set_cover(book_id, &cover, source).await?;
                    report.cover = Some(cover.path);
                }
                Err(e) => report.warnings.push(Diagnostic::cover_unavailable(&e)),
            }
        }
        Ok(report)
    }

    /// Writes user-supplied fields and records them as the user's, so a hand correction survives the
    /// next provider merge. Sets only; it cannot clear a field.
    pub async fn set_book_fields(&self, book_id: i64, fields: &Book) -> Result<Book> {
        let Some(current) = self.storage.get_book(book_id).await? else {
            return Err(EngineError::NotFound(format!("book id {book_id}")));
        };
        let mut fields = fields.clone();
        kinds::normalise_in(&mut fields)?;
        let fields = &fields;
        if let Some(refusal) = self.isbn_held_elsewhere(&current, fields, false).await? {
            return Err(refusal);
        }
        if let Err(e) = self
            .storage
            .enrich_book(book_id, fields, Some(Source::User))
            .await
        {
            if let EngineError::Db(sqlx::Error::Database(db)) = &e
                && db.is_unique_violation()
                && let Some(refusal) = self.isbn_held_elsewhere(&current, fields, true).await?
            {
                return Err(refusal);
            }
            return Err(e);
        }
        if fields.title.is_some() || !fields.authors.is_empty() {
            self.follow_book_in_store(book_id).await;
        }
        self.storage
            .get_book(book_id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("book id {book_id}")))
    }

    /// The refusal of giving `book` an ISBN of `fields` that another book holds however either
    /// spells it, in either form, naming that book. An ISBN the same column of `book` holds
    /// already, in any spelling, is refused only `even_its_own`: two books that came to hold one
    /// ISBN in two spellings or forms before this was refused can still be edited, though neither
    /// takes the other's.
    async fn isbn_held_elsewhere(
        &self,
        book: &Book,
        fields: &Book,
        even_its_own: bool,
    ) -> Result<Option<EngineError>> {
        use crate::storage::same_isbn;
        let Some(book_id) = book.id else {
            return Ok(None);
        };
        let given = [
            (&fields.isbn_13, &book.isbn_13),
            (&fields.isbn_10, &book.isbn_10),
        ];
        let asked = given.into_iter().filter_map(|(given, held)| {
            let given = given.as_deref()?;
            let its_own = held.as_deref().is_some_and(|h| same_isbn(h, given));
            (even_its_own || !its_own).then_some(given)
        });
        for isbn in asked {
            if let Some(id) = self.storage.isbn_holder(isbn, Some(book_id)).await?
                && let Some(other) = self.storage.get_book(id).await?
            {
                let title = other.display_title();
                return Ok(Some(EngineError::InvalidInput(
                    if self.storage.is_removed(id).await? {
                        format!(
                            "ISBN {isbn} is already book #{id}'s, {title}, which is in Recently \
                             deleted: two books cannot hold one ISBN, so restore it or remove it \
                             for good"
                        )
                    } else {
                        format!(
                            "ISBN {isbn} is already book #{id}'s, {title}: two books cannot hold \
                             one ISBN"
                        )
                    },
                )));
            }
        }
        Ok(None)
    }

    /// Where each field of a book came from, and when. An absent field means nobody has claimed it.
    pub async fn field_provenance(&self, book_id: i64) -> Result<Vec<FieldSource>> {
        self.storage.field_provenance(book_id).await
    }

    pub async fn fetch_cover(&self, book_id: i64) -> Result<Option<PathBuf>> {
        let mut book = self
            .storage
            .get_book(book_id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("book id {book_id}")))?;
        self.download_cover_as(&mut book, true).await
    }

    /// Lets go of the cover the reader chose for a book, on every device: it shows the cover
    /// taken from its file, if any, else the one its URL gives.
    pub async fn clear_book_cover(&self, book_id: i64) -> Result<Book> {
        if self.storage.get_book(book_id).await?.is_none() {
            return Err(EngineError::NotFound(format!("book id {book_id}")));
        }
        if self.storage.clear_reader_cover(book_id).await?.is_some() {
            self.show_covers().await?;
        }
        self.storage
            .get_book(book_id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("book id {book_id}")))
    }

    /// Makes the image at `path` the book's cover, as the reader's own: a copy is kept in the
    /// covers folder, no provider's cover replaces it, and sync carries it to the reader's other
    /// devices, which show it without being asked. Refused, with nothing written, for a file that
    /// is not an image this version reads or is larger than a cover may be.
    pub async fn set_book_cover(&self, book_id: i64, path: &Path) -> Result<Book> {
        if self.storage.get_book(book_id).await?.is_none() {
            return Err(EngineError::NotFound(format!("book id {book_id}")));
        }
        let path = path.to_owned();
        let images_dir = self.config.images_dir.clone();
        let (cover, reference) = tokio::task::spawn_blocking(move || {
            let too_large = || {
                EngineError::InvalidInput(format!(
                    "a cover is at most {} MB; this file is larger",
                    images::COVER_LIMIT >> 20
                ))
            };
            let meta = std::fs::metadata(&path)?;
            if !meta.is_file() {
                return Err(EngineError::InvalidInput(
                    "a cover is read from a file, and this is not one".into(),
                ));
            }
            if meta.len() > images::COVER_LIMIT as u64 {
                return Err(too_large());
            }
            let mut bytes = Vec::new();
            {
                use std::io::Read;
                std::fs::File::open(&path)?
                    .take(images::COVER_LIMIT as u64 + 1)
                    .read_to_end(&mut bytes)?;
            }
            if bytes.len() > images::COVER_LIMIT {
                return Err(too_large());
            }
            let Some(size) = images::dimensions(&bytes) else {
                return Err(EngineError::InvalidInput(
                    "this file is not an image Bookmole reads".into(),
                ));
            };
            let Some(reference) = images::reference(&bytes) else {
                return Err(EngineError::InvalidInput(format!(
                    "this image is {} by {} pixels, more than a cover may be",
                    size.0, size.1
                )));
            };
            Ok((images::store_cover(&bytes, &images_dir)?, reference))
        })
        .await
        .map_err(|e| EngineError::Other(format!("storing a cover: {e}")))??;
        self.storage
            .set_cover_as(
                book_id,
                &cover,
                Some(Source::User),
                storage::CoverRef::Reader(&reference),
            )
            .await?;
        self.storage
            .get_book(book_id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("book id {book_id}")))
    }

    /// Every reading of this book, oldest first; a reread is a row, not a flag.
    pub async fn list_readings(&self, book_id: i64) -> Result<Vec<Reading>> {
        self.storage.list_readings(book_id).await
    }

    pub async fn get_reading(&self, id: i64) -> Result<Option<Reading>> {
        self.storage.get_reading(id).await
    }

    /// Every reading of this book, oldest first, each with its own progress.
    /// Pairs each read with the book's length, since `Reading` has no page count of its own.
    pub async fn readings_with_progress(&self, book_id: i64) -> Result<Vec<(Reading, Progress)>> {
        let length = self.length_of(book_id).await?;
        Ok(self
            .storage
            .list_readings(book_id)
            .await?
            .into_iter()
            .map(|r| {
                let p = Progress::of_reading(&r, length);
                (r, p)
            })
            .collect())
    }

    pub async fn reading_with_progress(&self, id: i64) -> Result<Option<(Reading, Progress)>> {
        let Some(r) = self.storage.get_reading(id).await? else {
            return Ok(None);
        };
        let length = self.length_of(r.book_id).await?;
        let p = Progress::of_reading(&r, length);
        Ok(Some((r, p)))
    }

    pub async fn active_reading_with_progress(
        &self,
        book_id: i64,
    ) -> Result<Option<(Reading, Progress)>> {
        let Some(r) = self.storage.active_reading(book_id).await? else {
            return Ok(None);
        };
        let length = self.length_of(book_id).await?;
        let p = Progress::of_reading(&r, length);
        Ok(Some((r, p)))
    }

    async fn length_of(&self, book_id: i64) -> Result<Option<i64>> {
        Ok(self
            .storage
            .get_book(book_id)
            .await?
            .and_then(|b| b.page_count))
    }

    pub async fn list_reading_rows(&self, query: &ReadingQuery) -> Result<Vec<ReadingRow>> {
        self.storage.list_reading_rows(query).await
    }

    /// Which years a filter's readings ended in, newest first, and whether any is still open.
    /// Years are UTC, as `DayRange` is; a frontend's local-time year would disagree with the list.
    pub async fn reading_years(&self, filter: &ReadingFilter) -> Result<ReadingYears> {
        self.storage.reading_years(filter).await
    }

    pub async fn count_readings(&self, filter: &ReadingFilter) -> Result<i64> {
        self.storage.count_readings(filter).await
    }

    /// The book's open reading; at most one exists (`idx_readings_one_open`).
    pub async fn active_reading(&self, book_id: i64) -> Result<Option<Reading>> {
        self.storage.active_reading(book_id).await
    }

    /// Writes reading progress and returns the book with its projections refreshed.
    /// Opens a reading when none is open. A page alone leaves a put-down reading put down;
    /// `finished: Some(false)` picks it up as [`Engine::pick_up`] does, and `Some(true)` finishes it.
    pub async fn update_progress(
        &self,
        book_id: i64,
        page: Option<i64>,
        finished: Option<bool>,
    ) -> Result<Book> {
        self.refuse_removed(book_id).await?;
        self.storage.update_progress(book_id, page, finished).await
    }

    /// Finishes the book's open reading on a UTC `YYYY-MM-DD` day (`None` is now). Unlike
    /// `update_progress(finished: Some(true))` it refuses when no reading is open instead of opening
    /// one.
    pub async fn finish_reading_on(&self, book_id: i64, on: Option<&str>) -> Result<Book> {
        self.refuse_removed(book_id).await?;
        if self.storage.get_book(book_id).await?.is_none() {
            return Err(EngineError::NotFound(format!("book id {book_id}")));
        }
        let open = self.storage.active_reading(book_id).await?.ok_or_else(|| {
            EngineError::InvalidInput(format!("book id {book_id} has no open reading to finish"))
        })?;
        let now = storage::now_unix();
        let day_start = match on {
            None => None,
            Some(day) => Some(DayRange::new(day, day)?.unix_bounds().0),
        };
        let at = finish_instant(day_start, now, open.started_at)?;
        self.storage
            .close_reading_at(open.id, at, storage::STATUS_FINISHED)
            .await?;
        self.storage
            .get_book(book_id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("book id {book_id}")))
    }

    /// Records the page count as the user's own, held against later provider merges.
    /// Refuses below 1: `Progress` reads a stored `0` as no length.
    pub async fn set_page_count(&self, book_id: i64, page_count: i64) -> Result<Book> {
        if page_count < 1 {
            return Err(EngineError::InvalidInput(format!(
                "a page count is at least 1, got {page_count}"
            )));
        }
        let fields = Book {
            page_count: Some(page_count),
            ..Book::default()
        };
        self.set_book_fields(book_id, &fields).await
    }

    /// Closes the open reading and opens a new one. A put-down reading stays put down, closed at the
    /// instant it was put down; any other open reading is finished.
    pub async fn reread(&self, book_id: i64) -> Result<i64> {
        self.refuse_removed(book_id).await?;
        self.storage.reread(book_id).await
    }

    /// The reader puts the book's open reading down. It stays open, so picking it up is not a reread,
    /// but it leaves the currently-reading list, reading-now and the timeline. Refused unless the open
    /// reading is in state `reading`.
    pub async fn put_down(&self, book_id: i64) -> Result<(Reading, Progress)> {
        self.refuse_removed(book_id).await?;
        let open = self.open_reading_of(book_id, "put down").await?;
        if ReadingState::from(open.status.as_str()) != ReadingState::Reading {
            return Err(EngineError::InvalidInput(format!(
                "book id {book_id}'s open reading is {}, not being read",
                open.status
            )));
        }
        self.storage.abandon_reading(book_id).await?;
        self.reading_after(open.id).await
    }

    /// The reader picks a put-down reading back up: it is `reading` again and its put-down instant
    /// is cleared. Refused when the open reading is not put down.
    pub async fn pick_up(&self, book_id: i64) -> Result<(Reading, Progress)> {
        self.refuse_removed(book_id).await?;
        let open = self.open_reading_of(book_id, "pick up").await?;
        if !self.storage.pick_up_reading(book_id).await? {
            return Err(EngineError::InvalidInput(format!(
                "book id {book_id}'s open reading is not put down"
            )));
        }
        self.reading_after(open.id).await
    }

    async fn open_reading_of(&self, book_id: i64, verb: &str) -> Result<Reading> {
        if self.storage.get_book(book_id).await?.is_none() {
            return Err(EngineError::NotFound(format!("book id {book_id}")));
        }
        self.storage.active_reading(book_id).await?.ok_or_else(|| {
            EngineError::InvalidInput(format!("book id {book_id} has no open reading to {verb}"))
        })
    }

    async fn reading_after(&self, reading_id: i64) -> Result<(Reading, Progress)> {
        self.reading_with_progress(reading_id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("reading id {reading_id}")))
    }

    /// Rebuilds the activity log from what is already in the database; idempotent.
    /// Explicit only: an import that also refilled would make the log depend on the last importer.
    pub async fn refill_reading_events(&self) -> Result<RefillReport> {
        self.storage.refill_reading_events().await
    }

    pub async fn reading_events(&self, book_id: i64) -> Result<Vec<ReadingEvent>> {
        self.storage.reading_events(book_id).await
    }

    /// What is known about a period. `minutes` and `pages` are `None` when nothing measured them,
    /// which is not zero and must not be shown as zero.
    pub async fn activity_summary(&self, range: &DayRange) -> Result<ActivitySummary> {
        self.storage.activity_summary(range).await
    }

    pub async fn activity_by_day(&self, range: &DayRange) -> Result<Vec<DayActivity>> {
        self.storage.activity_by_day(range).await
    }

    /// The period by month; only months carrying an event come back.
    /// Not foldable from days: `minutes: None` would collapse to 0 and distinct `books` is lost.
    pub async fn activity_by_month(&self, range: &DayRange) -> Result<Vec<MonthActivity>> {
        self.storage.activity_by_month(range).await
    }

    /// Moments not yet shown, newest first, derived on every call; nothing about a moment is stored.
    /// No push channel and deliberately no count: `limit` is the only lever and takes the newest.
    pub async fn pending_moments(&self, limit: Option<i64>) -> Result<Vec<Moment>> {
        self.storage
            .pending_moments(storage::now_unix(), limit)
            .await
    }

    /// Records that a moment was surfaced; idempotent, keeping the first time.
    /// The id is opaque: a frontend hands back what it was given.
    pub async fn acknowledge_moment(&self, id: &str) -> Result<()> {
        self.storage.acknowledge_moment(id).await
    }

    /// This book's highlights across every reading; `reading_id` is `None` where no reading's window
    /// holds one.
    pub async fn list_highlights(&self, book_id: i64) -> Result<Vec<Highlight>> {
        self.storage.list_highlights(book_id).await
    }

    /// Groups of highlight ids that are the same passage seen by more than one row; rows are never
    /// merged.
    pub async fn same_passages(&self, book_id: i64) -> Result<Vec<Vec<i64>>> {
        Ok(highlight_origin::same_passages(
            &self.storage.list_highlights(book_id).await?,
        ))
    }

    pub async fn highlights_for_reading(&self, reading_id: i64) -> Result<Vec<Highlight>> {
        self.storage.highlights_for_reading(reading_id).await
    }

    /// The passage the reader chose for a reading's card, `None` when not chosen.
    /// Always a member of [`Engine::card_passage_candidates`]; selection stays below the seam.
    pub async fn card_passage(&self, reading_id: i64) -> Result<Option<Highlight>> {
        self.storage.card_passage(reading_id).await
    }

    /// Chooses the card passage, or clears it with `None`. Must be a candidate for the reading
    /// (`InvalidInput` otherwise); a missing reading or highlight is `NotFound`.
    pub async fn set_card_passage(&self, reading_id: i64, highlight_id: Option<i64>) -> Result<()> {
        self.refuse_removed_reading(reading_id).await?;
        self.storage
            .set_card_passage(reading_id, highlight_id)
            .await
    }

    pub async fn card_passage_candidates(&self, reading_id: i64) -> Result<Vec<Highlight>> {
        self.storage.card_passage_candidates(reading_id).await
    }

    /// Writes the reader's own annotation; `origin_note` is the source app's and imports refresh it.
    pub async fn set_annotation(&self, highlight_id: i64, annotation: Option<&str>) -> Result<()> {
        self.storage.set_annotation(highlight_id, annotation).await
    }

    /// The reader's other annotations of a highlight, set aside when two highlights became one or
    /// when one was promoted over them.
    pub async fn annotation_alternatives(
        &self,
        highlight_id: i64,
    ) -> Result<Vec<AnnotationAlternative>> {
        self.storage.annotation_alternatives(highlight_id).await
    }

    /// Every alternative annotation of a book's highlights in one read.
    pub async fn book_annotation_alternatives(
        &self,
        book_id: i64,
    ) -> Result<Vec<AnnotationAlternative>> {
        self.storage.book_annotation_alternatives(book_id).await
    }

    /// Shows an alternative as the annotation; the one it replaces becomes an alternative.
    pub async fn promote_annotation_alternative(
        &self,
        highlight_id: i64,
        text: &str,
    ) -> Result<()> {
        self.storage
            .promote_annotation_alternative(highlight_id, text)
            .await
    }

    pub async fn remove_annotation_alternative(&self, highlight_id: i64, text: &str) -> Result<()> {
        self.storage
            .remove_annotation_alternative(highlight_id, text)
            .await
    }

    /// Imports a local .epub: ISBN, provider enrichment, embedded cover.
    /// Falls back to the epub's own metadata when there is no usable ISBN or providers are unreachable.
    #[tracing::instrument(skip(self), fields(path = %path.display()))]
    pub async fn import_epub(&self, path: &Path) -> Result<Book> {
        Ok(self.import_epub_reported(path).await?.0)
    }

    /// [`Engine::import_epub`], saying what the reader should know: that the file brought a book
    /// back from Recently deleted. Such a book is matched by the file's ISBN, by the file itself
    /// (its KOReader identity), or by title and author, and comes back with all it had rather
    /// than a second book being made.
    pub async fn import_epub_reported(&self, path: &Path) -> Result<(Book, Vec<Diagnostic>)> {
        let mut said = Vec::new();
        let mut file = epub::EpubFile::open(path)?;
        let info = file.info();
        let mut seed = match &info.isbn {
            Some(isbn) => self.lookup_isbn(isbn).await?.unwrap_or_default(),
            None => Book::default(),
        };

        // Two records with two origins, merged by the shared statement: the provider wins and the file
        // fills the gaps (`Storage::fill_book`).
        let mut from_epub = Book {
            title: info.title.clone(),
            authors: info.authors.clone(),
            language: info.language.clone(),
            ..Default::default()
        };
        if seed.isbn_10.is_none()
            && seed.isbn_13.is_none()
            && let Some(isbn) = &info.isbn
        {
            match isbn.len() {
                10 => from_epub.isbn_10 = Some(isbn.clone()),
                _ => from_epub.isbn_13 = Some(isbn.clone()),
            }
            // The seed carries the ISBN only as a conflict key: without it `upsert_book` plain-inserts and
            // re-importing the file would make a second book.
            seed.isbn_10.clone_from(&from_epub.isbn_10);
            seed.isbn_13.clone_from(&from_epub.isbn_13);
        }
        let cover_bytes = file.cover_bytes();
        drop(file);
        let cover = match cover_bytes {
            Some(bytes) => {
                let images_dir = self.config.images_dir.clone();
                let stored = tokio::task::spawn_blocking(move || {
                    images::store_cover(&bytes, &images_dir)
                        .map(|cover| (cover, images::reference(&bytes)))
                })
                .await
                .map_err(|e| EngineError::Other(format!("storing a cover: {e}")))??;
                Some(stored)
            }
            None => None,
        };
        if let Some((cover, _)) = &cover {
            from_epub.cover_path = Some(cover.path.display().to_string());
        }

        let removed = self.removed_match_for_epub(path, &seed, &from_epub).await?;
        let id = match removed {
            Some(id) => id,
            None => self.storage.upsert_book(&seed, None).await?,
        };
        if let Some(id) = removed
            && let Some(restored) = self.restored_by_import(id, false).await?
        {
            said.push(restored);
        }
        if self.storage.shown_cover_of(id).await?.is_some() {
            // The book's cover is one sync carries, which may not have arrived yet.
            from_epub.cover_path = None;
        }
        self.storage
            .fill_book(id, &from_epub, Some(storage::Source::Epub))
            .await?;
        // Measurements are written only if the fill kept this cover (the stored row wins), read back
        // rather than predicted, else they would describe an image the row does not point at.
        // A cover taken from the book's own file is one no provider gives back, so sync carries it.
        if let Some((cover, reference)) = &cover
            && let Some(stored) = self.storage.get_book(id).await?
            && stored.cover_path.as_deref() == Some(cover.path.display().to_string().as_str())
        {
            let reference = match reference {
                Some(reference) => storage::CoverRef::File(reference),
                None => storage::CoverRef::Keep,
            };
            self.storage
                .set_cover_as(id, cover, Some(storage::Source::Epub), reference)
                .await?;
        }
        let saved = self
            .get_book(id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("book id {id}")))?;

        // Record the file's KOReader identity now so the sidecar later links by `md5`, the only branch
        // that works with sidecars kept away from the book. `link_device_book`, not `set_device_link`:
        // a scan must not relabel a link the user made by hand.
        if let Some(id) = saved.id {
            let md5 = partial_md5::partial_md5(path)?;
            self.storage
                .link_device_book(&md5, id, storage::LinkedBy::Auto)
                .await?;
        }
        Ok((saved, said))
    }

    /// The book in Recently deleted an EPUB is, if any: by ISBN, by the file's KOReader
    /// identity, then by a title and author match sure enough to take unasked.
    async fn removed_match_for_epub(
        &self,
        path: &Path,
        seed: &Book,
        from_epub: &Book,
    ) -> Result<Option<i64>> {
        let removed = |b: Option<Book>| async move {
            Ok::<_, EngineError>(match b.and_then(|b| b.id) {
                Some(id) if self.storage.is_removed(id).await? => Some(id),
                _ => None,
            })
        };
        for isbn in [&seed.isbn_13, &seed.isbn_10].into_iter().flatten() {
            if let Some(id) = removed(self.storage.find_book_by_isbn(isbn).await?).await? {
                return Ok(Some(id));
            }
        }
        if seed.isbn_13.is_some() || seed.isbn_10.is_some() {
            return Ok(None);
        }
        let md5 = partial_md5::partial_md5(path)?;
        if let Some(id) = removed(self.storage.find_book_by_partial_md5(&md5).await?).await? {
            return Ok(Some(id));
        }
        let title = seed.title.as_deref().or(from_epub.title.as_deref());
        let authors = if seed.authors.is_empty() {
            &from_epub.authors
        } else {
            &seed.authors
        };
        let scored =
            koreader::scores_for(&self.storage, &matching::Query::new(title, authors)).await?;
        Ok(scored
            .first()
            .filter(|s| s.can_auto && s.removed)
            .and_then(|s| s.book.id))
    }

    /// Takes ownership of an ebook file: copies it into the content store and attaches the row. Creates
    /// a book only when nothing plausibly claims the file; a near miss returns
    /// [`FileOutcome::Unmatched`] with nothing written, overridden by `FileImportOptions { new: true
    /// }`. A file whose extension is not one of [`folders::BOOK_EXTENSIONS`] is refused as
    /// invalid input, saying which files are taken, and so is an empty file, with nothing
    /// written.
    #[tracing::instrument(skip(self), fields(path = %path.display(), new = opts.new))]
    pub async fn import_file(
        &self,
        path: &Path,
        opts: files::ImportOptions,
    ) -> Result<FileImportReport> {
        let mut report = files::import(self, path, opts).await?;
        // Adding a file is adding its book: one in Recently deleted comes back.
        if report.outcome != FileOutcome::Unmatched
            && let Some(id) = report.book_id
        {
            report.restored = self.restored_by_import(id, false).await?.is_some();
        }
        self.copy_in_when_home(&mut report, path).await?;
        Ok(report)
    }

    /// When Bookmole is the home of files, a file added to a book is also copied into the book
    /// store; the original stays where it was. A store that cannot take it now is said in the
    /// report, never an error that would undo the import.
    async fn copy_in_when_home(&self, report: &mut FileImportReport, path: &Path) -> Result<()> {
        let Some(book_id) = report.book_id else {
            return Ok(());
        };
        if report.outcome == FileOutcome::Unmatched
            || self.storage.file_home().await?.home != FileHome::Bookmole
        {
            return Ok(());
        }
        match self.add_stored_file(book_id, path).await {
            Ok(added) => report.store_file = Some(added.file),
            Err(e) => report.store_error = Some(e.to_string()),
        }
        Ok(())
    }

    /// Attaches a file to a book the caller already chose; no matching, no creation.
    pub async fn add_file_to_book(&self, book_id: i64, path: &Path) -> Result<FileImportReport> {
        if self.storage.get_book(book_id).await?.is_none() {
            return Err(EngineError::NotFound(format!("book id {book_id}")));
        }
        let mut report =
            files::attach(&self.storage, &self.config.files_dir, book_id, path).await?;
        self.copy_in_when_home(&mut report, path).await?;
        Ok(report)
    }

    pub async fn identify_file(&self, path: &Path) -> Result<FileIdentity> {
        files::identify(&self.storage, path, &pdf_helper::Operation::interactive()).await
    }

    /// Expands paths into book files: a folder is walked (bounded, skipping hidden entries and linked
    /// folders) and a calibre library is named, not walked. Reads directory listings only.
    pub async fn expand_book_paths(&self, paths: Vec<PathBuf>) -> Result<ExpandedPaths> {
        tokio::task::spawn_blocking(move || folders::expand(&paths, folders::Bounds::SHIPPED))
            .await
            .map_err(|e| EngineError::Other(format!("folder walk task: {e}")))
    }

    pub async fn book_files(&self, book_id: i64) -> Result<Vec<BookFile>> {
        self.storage.book_files(book_id).await
    }

    /// Why the marks of the book's PDF cannot be read, where they cannot: the file is too complex,
    /// encrypted or not readable as a PDF. `None` with no PDF at hand.
    pub async fn pdf_marks_unread(&self, book_id: i64) -> Result<Option<Diagnostic>> {
        let Some(file) = self.readable_file(book_id, |f| f == "pdf").await? else {
            return Ok(None);
        };
        let reads = pdf_helper::Operation::interactive();
        tokio::task::spawn_blocking(move || preview::refusal(&file.path, &reads))
            .await
            .map_err(|e| EngineError::Other(format!("pdf check task: {e}")))
    }

    /// Chapter list of the first epub this book owns, read from the file, not stored.
    /// `None`: no readable epub. `Some` of an empty list: the epub has no navigable TOC.
    /// An owned epub that fails to parse is an error.
    pub async fn table_of_contents(&self, book_id: i64) -> Result<Option<TableOfContents>> {
        let Some(file) = self.readable_file(book_id, files::is_epub).await? else {
            return Ok(None);
        };
        let entries = epub::table_of_contents(&file.path)?;
        Ok(Some(TableOfContents {
            sha256: file.sha256,
            entries,
        }))
    }

    /// The one way a book's file is found to be read. When Bookmole is the home of files, the book
    /// store's file comes first; then a file kept in the content store, then the first `path`
    /// place whose file is on disk and whose copy is not `unreadable`, then (when calibre is the
    /// home) the book store's, each of a format `format` takes. A gone file is skipped, never an
    /// error.
    pub(crate) async fn readable_file(
        &self,
        book_id: i64,
        format: fn(&str) -> bool,
    ) -> Result<Option<ReadableFile>> {
        let home = self.storage.file_home().await?.home;
        if home == FileHome::Bookmole
            && let Some(file) = self.store_readable(book_id, format).await?
        {
            return Ok(Some(file));
        }
        if let Some(file) = self.other_readable(book_id, format).await? {
            return Ok(Some(file));
        }
        if home == FileHome::Calibre {
            return self.store_readable(book_id, format).await;
        }
        Ok(None)
    }

    async fn store_readable(
        &self,
        book_id: i64,
        format: fn(&str) -> bool,
    ) -> Result<Option<ReadableFile>> {
        let location = self.store_location().await?;
        for file in self.storage.store_files_for_book(book_id).await? {
            if !format(&file.format)
                || book_store::presence(&location.root, location.state, &file) != Presence::Present
            {
                continue;
            }
            if let Some(path) = file
                .place
                .as_ref()
                .and_then(|p| store_path::resolve(&location.root, &p.rel_path).ok())
            {
                return Ok(Some(ReadableFile {
                    path,
                    sha256: file.sha256,
                }));
            }
        }
        Ok(None)
    }

    async fn other_readable(
        &self,
        book_id: i64,
        format: fn(&str) -> bool,
    ) -> Result<Option<ReadableFile>> {
        if let Some(file) = self
            .storage
            .book_files(book_id)
            .await?
            .into_iter()
            .find(|f| format(&f.format))
        {
            return Ok(Some(ReadableFile {
                path: self.file_path(&file),
                sha256: file.sha256,
            }));
        }
        for copy in self.storage.copies_for_book(book_id).await? {
            if copy.unreadable {
                continue;
            }
            for place in copy.places.iter().filter(|p| p.kind == PlaceKind::Path) {
                let path = PathBuf::from(&place.reference);
                if !format(&files::format_of(&path)) {
                    continue;
                }
                if !path.is_file() {
                    self.storage
                        .mark_place_missing(PlaceKind::Path, &place.reference, storage::now_unix())
                        .await?;
                    continue;
                }
                if place.missing_since.is_some() {
                    self.storage
                        .unmiss_place(PlaceKind::Path, &place.reference)
                        .await?;
                }
                let sha256 = match &place.last_hash {
                    Some(h) => h.clone(),
                    None => files::sha256_of(&path)?,
                };
                return Ok(Some(ReadableFile { path, sha256 }));
            }
        }
        Ok(None)
    }

    pub async fn book_file(&self, sha256: &str) -> Result<Option<BookFile>> {
        self.storage.book_file(sha256).await
    }

    /// Derived from the row, never stored, so the path cannot disagree with the content address.
    pub fn file_path(&self, file: &BookFile) -> PathBuf {
        files::content_path(&self.config.files_dir, &file.sha256, &file.format)
    }

    /// Removes the bytes and forgets the row; `false` when the sha was not ours, so a repeat is a
    /// no-op. Bytes the disk will not remove are an error, and the file stays listed.
    pub async fn remove_file(&self, sha256: &str) -> Result<bool> {
        let Some(file) = self.storage.book_file(sha256).await? else {
            return Ok(false);
        };
        match std::fs::remove_file(self.file_path(&file)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        self.storage.delete_book_file(sha256).await?;
        self.storage.delete_place(PlaceKind::Store, sha256).await?;
        Ok(true)
    }

    /// Where this library's ebook files live, on this device.
    pub async fn file_home(&self) -> Result<FileHomeRow> {
        self.storage.file_home().await
    }

    /// Records the home of files. Making Bookmole the home copies nothing by itself: the one copy
    /// from calibre is [`Engine::copy_from_calibre`]. Making calibre the home again leaves the book
    /// store's files where they are, still listed, and reading goes to calibre's first. Safe to
    /// repeat.
    pub async fn set_file_home(&self, home: FileHome) -> Result<FileHomeRow> {
        self.storage.set_file_home(home).await
    }

    /// The book store's folder and what it is like now, by metadata only: nothing is written into
    /// it. `cloud` says when another program syncs the folder too.
    pub async fn store_location(&self) -> Result<StoreLocation> {
        store_location_of(&self.storage, &self.config.books_dir).await
    }

    /// Points the book store at another folder (`None`: the default beside the vault). Moves no
    /// file. The folder must exist and be empty, or already be this library's store (a reader who
    /// moved it points here at its new place and every file is found again, since paths are kept
    /// relative); it then carries the marker that names it this library's store, the one file
    /// choosing writes. It may not be inside the vault or the data directory (other than the
    /// default `books` folder), nor hold either. A folder another program syncs is allowed;
    /// `cloud` says so.
    ///
    /// Any other folder, including the store's own folder after its marker was lost, is refused
    /// with [`EngineError::StoreNeedsAdopting`] and nothing is written. With `adopt`, the reader's
    /// word, it is checked against the records, marked as this library's store, and the location's
    /// `adoption` says what it held. `adopt` with `None` takes back the default folder, making it
    /// again when it is gone: once the library has a store, nothing else makes that folder anew,
    /// and without it the store reads [`StoreState::Missing`].
    pub async fn set_store_location(
        &self,
        root: Option<&Path>,
        adopt: bool,
    ) -> Result<StoreLocation> {
        let mut target = self.store_target(root).await?;
        if root.is_none() && target.is_none() && adopt {
            match std::fs::create_dir(&self.config.books_dir) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
            target = self.store_target(root).await?;
        }
        let adoption = match (root, target) {
            (Some(_), Some((chosen, recorded))) => {
                book_store::adopt(&self.storage, &chosen, adopt, recorded.as_deref()).await?
            }
            (None, Some((default, recorded))) if adopt => {
                book_store::adopt(&self.storage, &default, true, recorded.as_deref()).await?
            }
            _ => None,
        };
        let text = root.map(|r| lexical(r).display().to_string());
        self.storage.set_store_root(text.as_deref()).await?;
        let mut location = self.store_location().await?;
        location.adoption = adoption;
        if let Err(e) = book_store::reconcile(&self.storage, &location).await {
            tracing::warn!(class = ?ErrorClass::from(&e), "could not finish the book store's moves");
        }
        Ok(location)
    }

    /// What [`Engine::set_store_location`] would do with `root` (`None`: the default folder),
    /// found by the same checks and writing nothing: no marker, folder or record. A folder it
    /// would refuse without `adopt` answers why, with what taking it would report; a path it
    /// would refuse outright fails as it would. For the default folder, which is pointed at
    /// without `adopt` whatever it holds, `needs_taking` says why the store stays
    /// [`StoreState::NotThisStore`] until it is taken.
    pub async fn check_store_location(&self, root: Option<&Path>) -> Result<StoreCheck> {
        match self.store_target(root).await? {
            Some((dir, recorded)) => {
                book_store::check(&self.storage, &dir, recorded.as_deref(), root.is_some()).await
            }
            None => Ok(StoreCheck::default()),
        }
    }

    /// The folder choosing `root` looks at, normalized, and the store's folder as the records
    /// have it, to tell a lost marker from a stranger; `None` for the default folder while it does
    /// not exist. A chosen path that may not be the store fails here.
    async fn store_target(
        &self,
        root: Option<&Path>,
    ) -> Result<Option<(PathBuf, Option<PathBuf>)>> {
        let before = self.store_location().await?;
        let Some(root) = root else {
            let books = &self.config.books_dir;
            if !books.is_dir() {
                return Ok(None);
            }
            let default = normalized(books);
            let recorded = before.is_default.then(|| default.clone());
            return Ok(Some((default, recorded)));
        };
        if !root.is_absolute() {
            return Err(EngineError::InvalidInput(format!(
                "{} is not an absolute path",
                root.display()
            )));
        }
        let chosen = normalized(root);
        let books = normalized(&self.config.books_dir);
        let data = self
            .config
            .books_dir
            .parent()
            .map(normalized)
            .unwrap_or_else(|| books.clone());
        let vault = normalized(&self.config.vault_dir);
        let overlaps = |dir: &Path| chosen.starts_with(dir) || dir.starts_with(&chosen);
        if chosen != books && (overlaps(&data) || overlaps(&vault)) {
            return Err(EngineError::InvalidInput(format!(
                "{} overlaps the notes vault or the library's data folder",
                root.display()
            )));
        }
        if !chosen.is_dir() {
            return Err(EngineError::InvalidInput(format!(
                "{} is not a folder that exists; choose one that does",
                root.display()
            )));
        }
        Ok(Some((chosen, Some(normalized(&before.root)))))
    }

    /// Copies a file into the book store for `book_id`, at `Author/Title/Title.ext`. The same bytes
    /// for the same book again write nothing; if this device had lost the file, it is put back.
    pub async fn add_stored_file(&self, book_id: i64, path: &Path) -> Result<AddedFile> {
        let location = self.store_location().await?;
        let (outcome, id) = book_store::add(&self.storage, &location, book_id, path, None).await?;
        let file = self.describe_stored(id).await?;
        Ok(AddedFile { outcome, file })
    }

    /// A book's files in the book store, with whether this device holds each, problems first
    /// ([`book_store::problems_first`]), then in the order they were added. An unknown book is
    /// `NotFound`.
    pub async fn stored_files(&self, book_id: i64) -> Result<Vec<StoredFile>> {
        if self.storage.get_book(book_id).await?.is_none() {
            return Err(EngineError::NotFound(format!("book id {book_id}")));
        }
        let files = self.storage.store_files_for_book(book_id).await?;
        self.listed(files).await
    }

    /// Files whose book was removed, problems first, then oldest first. They stay on disk until
    /// the reader removes them.
    pub async fn unreferenced_stored_files(&self) -> Result<Vec<StoredFile>> {
        let files = self.storage.unreferenced_store_files().await?;
        self.listed(files).await
    }

    /// Every file the book store records, whether this device holds it or not, each with its
    /// book's title and the presence a listing finds by sizes alone: no file's contents are read.
    /// Paged by record: `limit` files from `offset`, every file for a negative `limit`. Each page
    /// lists its problems first ([`book_store::problems_first`]), then by record, so the whole
    /// store is in that order only when one page asks for every file; only the files of the page
    /// asked for are looked at on disk.
    pub async fn all_stored_files(&self, limit: i64, offset: i64) -> Result<Vec<StoredFile>> {
        let page = self.storage.store_files_page(limit, offset).await?;
        self.listed(page).await
    }

    /// [`Engine::all_stored_files`] with the whole store in one order, problems first
    /// ([`book_store::problems_first`]), then by record, and a page cut from that: a problem is
    /// on the first pages wherever its record is. Every recorded file is looked at on disk for
    /// each page, by its size and never its contents; only the page's files are described.
    pub async fn stored_files_problems_first(
        &self,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<StoredFile>> {
        let location = self.store_location().await?;
        let mut all: Vec<(storage::StoreFile, Presence)> = self
            .storage
            .store_files_page(-1, 0)
            .await?
            .into_iter()
            .map(|f| {
                let presence = book_store::presence(&location.root, location.state, &f);
                (f, presence)
            })
            .collect();
        book_store::problems_first(&mut all, |(_, presence)| *presence);
        let offset = usize::try_from(offset.max(0)).unwrap_or(usize::MAX);
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let mut page = Vec::new();
        for (file, presence) in all.into_iter().skip(offset).take(limit) {
            page.push(
                book_store::describe_as(&self.storage, &location.root, file, presence).await?,
            );
        }
        Ok(page)
    }

    /// Hashes the files this device holds (one book's, or all) and records any that no longer
    /// match, then lists them, problems first, then by book's files in the order they were added
    /// (all: by record). Reads every byte, so only on the reader's word.
    pub async fn verify_stored_files(&self, book_id: Option<i64>) -> Result<Vec<StoredFile>> {
        let files = match book_id {
            Some(id) => {
                if self.storage.get_book(id).await?.is_none() {
                    return Err(EngineError::NotFound(format!("book id {id}")));
                }
                self.storage.store_files_for_book(id).await?
            }
            None => self.storage.placed_store_files().await?,
        };
        let location = self.store_location().await?;
        book_store::verify(&self.storage, &location.root, location.state, files.clone()).await?;
        let mut fresh = Vec::with_capacity(files.len());
        for f in files {
            if let Some(f) = self.storage.store_file(f.id).await? {
                fresh.push(f);
            }
        }
        self.listed(fresh).await
    }

    /// The one copy of calibre's files into the book store, owed since Bookmole became the home.
    /// Copies each file at most once and leaves calibre's library untouched; stopping part-way and
    /// running again carries on. Once done it copies nothing more: later changes in calibre are
    /// not followed.
    pub async fn copy_from_calibre(&self, dry_run: bool) -> Result<CalibreCopyReport> {
        let location = self.store_location().await?;
        book_store::copy_from_calibre(&self.storage, &location, dry_run).await
    }

    /// Moves every book's files to where its title and authors now put them; a change the reader
    /// did not make through [`Engine::set_book_fields`] moves nothing until this is run.
    pub async fn tidy_stored_files(&self, dry_run: bool) -> Result<Vec<StoreMove>> {
        let location = self.store_location().await?;
        let mut books: Vec<i64> = self
            .storage
            .placed_store_files()
            .await?
            .into_iter()
            .filter_map(|f| f.book_id)
            .collect();
        books.sort_unstable();
        books.dedup();
        let mut moves = Vec::new();
        for book_id in books {
            moves.extend(book_store::relocate(&self.storage, &location, book_id, dry_run).await?);
        }
        Ok(moves)
    }

    /// The reader renamed a book or folded two: its folder in the book store follows. Never fails
    /// the edit; a folder that cannot move now shows its planned path until the reader tidies.
    async fn follow_book_in_store(&self, book_id: i64) {
        let moved = async {
            if self.storage.store_files_for_book(book_id).await?.is_empty() {
                return Ok(Vec::new());
            }
            let location = self.store_location().await?;
            if location.state != StoreState::Ready {
                return Ok(Vec::new());
            }
            book_store::relocate(&self.storage, &location, book_id, false).await
        }
        .await;
        match moved {
            Ok(moves) => {
                for m in moves {
                    if let MoveOutcome::Failed(e) = m.outcome {
                        tracing::warn!(file_id = m.file_id, error = %e, "a book's file did not follow its new title");
                    }
                }
            }
            Err(e) => {
                tracing::warn!(class = ?ErrorClass::from(&e), "a book's files did not follow its new title");
            }
        }
    }

    async fn describe_stored(&self, id: i64) -> Result<StoredFile> {
        let file = self
            .storage
            .store_file(id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("stored file id {id}")))?;
        let mut all = self.describe_all(vec![file]).await?;
        all.pop()
            .ok_or_else(|| EngineError::Other("a described file".into()))
    }

    /// `files` as a listing shows them, in the order given.
    async fn describe_all(&self, files: Vec<storage::StoreFile>) -> Result<Vec<StoredFile>> {
        let location = self.store_location().await?;
        let mut out = Vec::with_capacity(files.len());
        for f in files {
            out.push(book_store::describe(&self.storage, &location.root, location.state, f).await?);
        }
        Ok(out)
    }

    /// `files` as a listing shows them, problems first.
    async fn listed(&self, files: Vec<storage::StoreFile>) -> Result<Vec<StoredFile>> {
        let mut out = self.describe_all(files).await?;
        book_store::problems_first(&mut out, |f| f.presence);
        Ok(out)
    }

    #[tracing::instrument(skip(self), fields(path = %path.display()))]
    pub async fn import_koreader(&self, path: &Path, dry_run: bool) -> Result<ImportReport> {
        koreader::import(&self.storage, path, dry_run).await
    }

    /// `sidecar` is a sidecar file or its book's `.sdr` directory ([`koreader::one_sidecar`]), as
    /// for [`Engine::sidecar_candidates`] and [`Engine::link_sidecar`].
    #[tracing::instrument(skip(self), fields(path = %sidecar.display()))]
    pub async fn pull_book_from_sidecar(&self, sidecar: &Path) -> Result<PullReport> {
        koreader::import_book_from_sidecar(&self.storage, &koreader::one_sidecar(sidecar)?).await
    }

    #[tracing::instrument(skip(self), fields(root = %root.display()))]
    pub async fn scan_device(&self, root: &Path) -> Result<device::DeviceScan> {
        device::scan_device(&self.storage, root).await
    }

    /// Pulls a selection of the device in, one report per book.
    /// Deliberately does not import statistics; see [`Engine::import_device_statistics`].
    pub async fn sync_device(&self, paths: &[PathBuf]) -> Result<Vec<PullReport>> {
        device::sync_device(&self.storage, paths).await
    }

    /// The plugin's state on this reader, and whether the reader it says it is paired with is known
    /// here. Never writes to the mount, but recognising a paired reader stamps `last_seen_at`; it is
    /// stamped here so every frontend records it the same way.
    #[tracing::instrument(skip(self), fields(mount = %mount.display()))]
    pub async fn plugin_status(&self, mount: &Path) -> Result<plugin::PluginStatus> {
        let mut status = plugin::inspect(mount)?;
        // A reader can be paired with several computers; only this side knows which id is ours, so
        // each candidate is tried with one `touch_device_seen` (false for a reader we have no row for).
        status.paired = false;
        status.device_id = None;
        for pairing in &status.pairings {
            if self
                .storage
                .touch_device_seen(&pairing.device_id, mount.to_str())
                .await?
            {
                status.paired = true;
                status.device_id = Some(pairing.device_id.clone());
                break;
            }
        }
        Ok(status)
    }

    /// Installs or upgrades the plugin on a mounted reader and pairs with it.
    /// Never called automatically: mount-to-import is read-only so that writing is an explicit act.
    /// An already paired reader keeps its id and token.
    #[tracing::instrument(skip(self), fields(mount = %mount.display()))]
    pub async fn install_plugin(&self, mount: &Path) -> Result<plugin::InstallReport> {
        self.install_plugin_at(mount, storage::now_unix()).await
    }

    async fn install_plugin_at(&self, mount: &Path, now: i64) -> Result<plugin::InstallReport> {
        let seen = plugin::inspect(mount)?;
        // Our entry is the one we have a row for: a file's single `device_id` may be another install's,
        // and overwriting it would strand that machine's `paired_devices` row.
        let mut existing = None;
        for pairing in &seen.pairings {
            if let Some(d) = self.storage.paired_device(&pairing.device_id).await? {
                existing = Some(d);
                break;
            }
        }
        // `paired_at` is carried over too: stamping `now` would make `pairing.lua` disagree with
        // `paired_devices.installed_at`.
        let (device_id, token, paired_at) = match existing {
            Some(d) => (d.device_id, d.token, d.installed_at),
            None => (plugin::mint_id(16)?, plugin::mint_id(32)?, now),
        };

        let report = plugin::install(
            mount,
            &device_id,
            &token,
            paired_at,
            plugin::this_computer().as_deref(),
            // A hint, not a fact: the address as of now. `None` (wifi off) writes nothing.
            plugin::this_lan_address().as_deref(),
        )?;
        self.storage
            .record_pairing(
                &device_id,
                mount.file_name().and_then(|n| n.to_str()),
                &token,
                report.version,
                mount.to_str(),
                paired_at,
            )
            .await?;
        Ok(report)
    }

    #[tracing::instrument(skip(self), fields(mount = %mount.display()))]
    pub async fn uninstall_plugin(&self, mount: &Path) -> Result<plugin::UninstallReport> {
        let mut report = plugin::uninstall(mount)?;
        // Uninstalling ends every computer's pairing, but the only row we may drop is our own.
        report.forgot_device = None;
        for id in &report.removed_pairings {
            if self.storage.forget_pairing(id).await? {
                report.forgot_device = Some(id.clone());
                break;
            }
        }
        Ok(report)
    }

    pub async fn paired_devices(&self) -> Result<Vec<PairedDevice>> {
        self.storage.list_paired_devices().await
    }

    pub async fn listener_status(&self) -> Result<wireless::ListenerStatus> {
        Ok(self.wireless.status(storage::now_unix()).await)
    }

    /// Opens the door for `minutes` (default five; `Some(0)` until stopped).
    /// Never on an automatic path: reaching outward is an explicit act. Closes after the first
    /// completed push, which is one whole session of every book a tap carried.
    #[tracing::instrument(skip(self))]
    pub async fn start_listening(&self, minutes: Option<u32>) -> Result<wireless::ListenerStatus> {
        let bind = std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED);
        self.wireless
            .open(
                self.storage.clone(),
                plugin::this_computer().unwrap_or_else(|| "bookmole".into()),
                bind,
                wireless::RENDEZVOUS_PORT,
                minutes,
                storage::now_unix(),
            )
            .await
    }

    /// Closes it; idempotent, since the window may have expired before the user pressed stop.
    pub async fn stop_listening(&self) -> Result<wireless::ListenerStatus> {
        Ok(self.wireless.stop().await)
    }

    /// Fetches from a paired reader whose window is open: the rendezvous dialled the other way, with
    /// the same MAC check so a rogue answering first cannot open a session. Needs no open door.
    /// `ReaderNotFound` when nothing answers; callers must not guess why.
    #[tracing::instrument(skip(self))]
    pub async fn pull_from_reader(&self, device_id: &str) -> Result<Vec<koreader::PullReport>> {
        let device = self
            .storage
            .paired_device(device_id)
            .await?
            .ok_or(wireless::WirelessRefusal::UnknownDevice)?;
        let bind = std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED);
        let beacon = wireless::UdpBeacon::bind_ephemeral(bind)
            .await?
            // Three seconds, the plugin's own figure for this exchange; not a knob.
            .deadline(std::time::Duration::from_secs(3));
        let report = wireless::pull_from(
            &self.storage,
            &device,
            &beacon,
            &Self::rendezvous_targets(),
            &plugin::mint_id(16)?,
        )
        .await?;
        Ok(report.pulled)
    }

    fn rendezvous_targets() -> Vec<std::net::SocketAddr> {
        plugin::broadcast_addresses()
            .into_iter()
            .map(|a| std::net::SocketAddr::new(a.into(), wireless::RENDEZVOUS_PORT))
            .collect()
    }

    /// This computer's LAN address, `None` with wifi off, for a person to type into a reader.
    /// A hint, never a handle: nothing may store it or join on it, since a lease moves.
    pub fn lan_address(&self) -> Option<String> {
        plugin::this_lan_address()
    }

    /// Pairs with a reader over wifi using the code its screen shows (case, spaces, hyphens ignored).
    /// The code is a secret and is never logged. `host` is an extra place to send for networks where
    /// broadcast fails. `PairingNotAnswered` when nothing proves the code; the reader is silent either
    /// way.
    #[tracing::instrument(skip(self, code))]
    pub async fn pair_with_reader(&self, code: &str, host: Option<&str>) -> Result<PairedDevice> {
        if wireless::normalise_code(code).is_none() {
            return Err(wireless::WirelessRefusal::NotAPairingCode.into());
        }
        let port = wireless::RENDEZVOUS_PORT;
        let mut targets = Self::rendezvous_targets();
        if let Some(host) = host.map(str::trim).filter(|h| !h.is_empty()) {
            let not_found = || wireless::WirelessRefusal::AddressNotFound {
                host: host.to_string(),
            };
            let resolved = tokio::net::lookup_host((host, port))
                .await
                .map_err(|_| not_found())?
                // IPv4 only: the reader's socket is `udp4`.
                .find(std::net::SocketAddr::is_ipv4)
                .ok_or_else(not_found)?;
            targets.push(resolved);
        }

        let bind = std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED);
        let beacon = wireless::UdpBeacon::bind_ephemeral(bind).await?;
        wireless::pair_with(
            &self.storage,
            &beacon,
            &targets,
            code,
            &plugin::this_computer().unwrap_or_else(|| "bookmole".into()),
            &plugin::mint_id(16)?,
            storage::now_unix(),
        )
        .await
    }

    /// The listener itself, behind `internals` so the engine's tests can drive `serve_push` without a
    /// broadcast socket.
    #[cfg(feature = "internals")]
    pub fn wireless(&self) -> &Arc<wireless::Listener> {
        &self.wireless
    }

    /// Forgets a pairing without the reader in hand, dropping only our row.
    /// The plugin still holds the token on the device; callers must say "removed from here".
    pub async fn forget_device(&self, device_id: &str) -> Result<bool> {
        self.storage.forget_pairing(device_id).await
    }

    /// Names a reader; blank clears it. The default is the mount's directory name.
    pub async fn rename_device(&self, device_id: &str, label: &str) -> Result<bool> {
        self.storage.set_device_label(device_id, label).await
    }

    /// Scans one mounted reader, syncs every syncable book, and stamps `last_synced_at` for a known
    /// reader. Re-scans below the seam because a handle held across a round trip may be stale. Does not
    /// import reading time; see [`Engine::import_device_statistics`].
    #[tracing::instrument(skip(self), fields(mount = %mount.display()))]
    pub async fn sync_mount(&self, mount: &Path) -> Result<device::MountSync> {
        let scan = self.scan_device(mount).await?;
        let paths: Vec<PathBuf> = scan.syncable().map(|b| b.path.clone()).collect();

        // Read before the sync so created copies can name their reader, stamped only after it succeeds.
        let device_id = match plugin::inspect(mount) {
            Ok(status) => status.device_id,
            // Not a KOReader mount or an unreadable `_meta.lua` is no reason to fail a sync; no pairing is
            // needed.
            Err(_) => None,
        };
        let known = match &device_id {
            Some(id) => self.storage.paired_device(id).await?.map(|d| d.device_id),
            None => None,
        };
        let reports = device::sync_device_for(&self.storage, &paths, known.as_deref()).await?;
        let device_id = match device_id {
            Some(id) if self.storage.stamp_device_sync(&id).await? => Some(id),
            // A `pairing.lua` with no row of ours belongs to another install; record nothing about it.
            _ => None,
        };

        Ok(device::MountSync {
            mount: mount.to_path_buf(),
            device_id,
            found: scan.books.len(),
            synced: paths.len(),
            reports,
            warnings: scan.warnings,
        })
    }

    /// Imports measured reading time from a device's `statistics.sqlite3` into the activity log.
    /// Separate from [`Engine::sync_device`] because arrival is read-only; the user asks for it by
    /// name. A device without the statistics plugin returns an empty report with a `Diagnostic`.
    pub async fn import_device_statistics(&self, mount: &Path) -> Result<StatsImportReport> {
        ko_statistics::import_device_statistics(&self.storage, mount).await
    }

    pub async fn sidecar_candidates(&self, sidecar: &Path) -> Result<Vec<MatchCandidate>> {
        let sidecar = koreader::one_sidecar(sidecar)?;
        let sc = koreader::parse_sidecar(&std::fs::read_to_string(sidecar)?)?;
        koreader::match_candidates(&self.storage, &sc).await
    }

    pub async fn link_sidecar(&self, sidecar: &Path, book_id: i64) -> Result<String> {
        let sidecar = koreader::one_sidecar(sidecar)?;
        let sc = koreader::parse_sidecar(&std::fs::read_to_string(&sidecar)?)?;
        let Some(md5) = sc.partial_md5 else {
            return Err(EngineError::InvalidInput(format!(
                "{} has no partial_md5_checksum, so there is nothing to link it by",
                sidecar.display()
            )));
        };
        koreader::link_sidecar(&self.storage, &md5, book_id).await?;
        Ok(md5)
    }

    pub async fn merge_books(&self, src: i64, dst: i64) -> Result<MergeReport> {
        let report = self.storage.merge_books(src, dst).await?;
        self.after_merge(&report).await;
        Ok(report)
    }

    async fn after_merge(&self, report: &MergeReport) {
        self.follow_book_in_store(report.remains).await;
        self.remove_cover_files(report.orphaned_cover.as_slice())
            .await;
    }

    /// Removes cover files a fold left no book naming, and their thumbnails. Read again here: a
    /// fold in a sync whose transaction was rolled back and made again may have named a file
    /// that a book still names.
    async fn remove_cover_files(&self, covers: &[String]) {
        if covers.is_empty() {
            return;
        }
        let named = match self.storage.cover_file_names().await {
            Ok(named) => named,
            Err(e) => {
                tracing::warn!(class = ?ErrorClass::from(&e), "cover files a fold left were kept");
                return;
            }
        };
        for cover in covers {
            let cover = PathBuf::from(cover);
            if cover
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| named.contains(n))
            {
                continue;
            }
            std::fs::remove_file(images::thumb_path_of(&cover)).ok();
            std::fs::remove_file(cover).ok();
        }
    }

    /// Gives a book an identifier the reader named (`scheme` as `identifiers` names it, the
    /// value written any way the scheme accepts), and the identifiers it implies. Where other
    /// books in the library hold a joining identifier this book now has, they are made one with
    /// it, unless two of them carry ISBNs of different books. The link and the joins are one
    /// transaction: an error leaves neither. Returns the id of the book that holds it now.
    pub async fn link_item_identifier(
        &self,
        book_id: i64,
        scheme: &str,
        value: &str,
    ) -> Result<i64> {
        self.refuse_removed(book_id).await?;
        let joined = self
            .storage
            .link_and_join(book_id, scheme, value, Source::User)
            .await?;
        for &book in &joined.remains {
            self.follow_book_in_store(book).await;
        }
        self.remove_cover_files(&joined.orphaned_covers).await;
        let normal = identifiers::normalise(scheme, value).unwrap_or_default();
        let holders = self.storage.books_for_identifier(scheme, &normal).await?;
        Ok(if holders.contains(&book_id) || holders.is_empty() {
            book_id
        } else {
            holders[0]
        })
    }

    /// A book's citation key, where it has one.
    pub async fn citation_key(&self, book_id: i64) -> Result<Option<String>> {
        self.storage.citation_key(book_id).await
    }

    /// The books in the library, not in Recently deleted, that a citation key names, in id
    /// order: more than one where two devices each gave the key before they synced.
    pub async fn books_cited_as(&self, key: &str) -> Result<Vec<Book>> {
        let mut books = Vec::new();
        for id in self.storage.books_cited_as(key).await? {
            books.extend(self.storage.get_book(id).await?);
        }
        Ok(books)
    }

    /// What each of `ids` is cited from, in the order given, read together; ids of no book are
    /// left out.
    async fn cite_items(&self, ids: &[i64]) -> Result<Vec<cite::CiteItem>> {
        let mut books: HashMap<i64, Book> = self
            .storage
            .books_by_ids(ids)
            .await?
            .into_iter()
            .filter_map(|b| Some((b.id?, b)))
            .collect();
        let parts = self.storage.parts_among(ids).await?;
        let mut ties: HashMap<i64, ItemPart> = HashMap::new();
        for &id in ids.iter().filter(|id| parts.contains(id)) {
            let mut wholes = self.storage.wholes_of(id).await?;
            // A part of several wholes is cited as itself: nothing says which one is meant.
            if let (Some(tie), true) = (wholes.pop(), wholes.is_empty()) {
                ties.insert(id, tie);
            }
        }
        let whole_ids: Vec<i64> = ties.values().map(|t| t.book_id).collect();
        let wholes: HashMap<i64, Book> = self
            .storage
            .books_by_ids(&whole_ids)
            .await?
            .into_iter()
            .filter_map(|b| Some((b.id?, b)))
            .collect();
        let read: Vec<i64> = ids.iter().chain(&whole_ids).copied().collect();
        let mut fields = self.storage.item_fields_of(&read).await?;
        let mut identifiers = self.storage.item_identifiers_of(ids).await?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(book) = books.remove(id) else {
                continue;
            };
            let whole = ties.remove(id).and_then(|tie| {
                Some(cite::CiteWhole {
                    book: wholes.get(&tie.book_id)?.clone(),
                    fields: fields.get(&tie.book_id).cloned().unwrap_or_default(),
                    locator: tie.locator,
                })
            });
            out.push(cite::CiteItem {
                book,
                fields: fields.remove(id).unwrap_or_default(),
                identifiers: identifiers.remove(id).unwrap_or_default(),
                whole,
            });
        }
        Ok(out)
    }

    /// The key each item wanting the key one of `books` wants is cited by (every item where
    /// `None`), as [`cite::assign_keys`] gives them, with ties between items alike in all else
    /// broken by their ids in sync.
    async fn cite_keys(
        &self,
        seeds: &mut [cite::KeySeed],
        books: Option<&[i64]>,
    ) -> Result<HashMap<i64, cite::CiteKey>> {
        let tied = cite::tied(seeds, books);
        if !tied.is_empty() {
            let mut conn = self.storage.pool().acquire().await?;
            let gids = crate::sync::book_gids(&mut conn, &tied).await?;
            for seed in seeds.iter_mut() {
                seed.gid = gids.get(&seed.book_id).cloned();
            }
        }
        Ok(cite::assign_keys(seeds, books))
    }

    /// A bibliography of the books named, or of the whole library where none is named, in
    /// `format`. Books in Recently deleted are left out, as are ids of no book. A book keeps the
    /// key it holds; one with none is cited by a key made from its author, year and title. That
    /// key is not stored: it changes when they do, and when an item wanting the same key is
    /// added before it, removed for good, or given or relieved of that key. `bookmole citekey`
    /// gives a book its key to keep.
    pub async fn bibliography(
        &self,
        book_ids: Option<&[i64]>,
        format: cite::BibliographyFormat,
    ) -> Result<cite::Bibliography> {
        let mut seeds = self.storage.cite_key_seeds().await?;
        let live: HashSet<i64> = seeds
            .iter()
            .filter(|s| !s.removed)
            .map(|s| s.book_id)
            .collect();
        let ids: Vec<i64> = match book_ids {
            Some(ids) => ids.iter().copied().filter(|id| live.contains(id)).collect(),
            None => seeds
                .iter()
                .filter(|s| !s.removed)
                .map(|s| s.book_id)
                .collect(),
        };
        let keys = self
            .cite_keys(&mut seeds, book_ids.map(|_| ids.as_slice()))
            .await?;
        let items = self.cite_items(&ids).await?;
        Ok(cite::bibliography(&items, &keys, format))
    }

    /// A book's marked passages as Markdown with Pandoc citations: each passage's words exactly,
    /// the page as the document prints it, and what the reader wrote beside it. The keys cited
    /// are the ones [`Engine::bibliography`] writes.
    pub async fn quotes(&self, book_id: i64) -> Result<cite::Quotes> {
        self.refuse_removed(book_id).await?;
        let book = self
            .storage
            .get_book(book_id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("book id {book_id}")))?;
        let parts_of = self.storage.parts_of(book_id).await?;
        let mut asked: Vec<i64> = parts_of.iter().map(|t| t.book_id).collect();
        asked.push(book_id);
        let mut seeds = self.storage.cite_key_seeds().await?;
        let keys = self.cite_keys(&mut seeds, Some(&asked)).await?;
        let key = keys
            .get(&book_id)
            .ok_or_else(|| EngineError::NotFound(format!("book id {book_id}")))?;
        let parts: Vec<cite::CitePart> = parts_of
            .into_iter()
            .filter_map(|tie| {
                Some(cite::CitePart {
                    key: keys.get(&tie.book_id)?.clone(),
                    locator: tie.locator,
                })
            })
            .collect();
        let highlights = self.storage.list_highlights(book_id).await?;
        Ok(cite::quotes(&book, key, &parts, &highlights))
    }

    /// The parts of a book that are items of their own, in order; those in Recently deleted are
    /// left out.
    pub async fn parts_of(&self, book_id: i64) -> Result<Vec<RelatedItem>> {
        let ties = self.storage.parts_of(book_id).await?;
        self.related(ties).await
    }

    /// The books a book is a part of, by title; those in Recently deleted are left out.
    pub async fn wholes_of(&self, book_id: i64) -> Result<Vec<RelatedItem>> {
        let ties = self.storage.wholes_of(book_id).await?;
        self.related(ties).await
    }

    async fn related(&self, ties: Vec<ItemPart>) -> Result<Vec<RelatedItem>> {
        let ids: Vec<i64> = ties.iter().map(|t| t.book_id).collect();
        let mut books: HashMap<i64, Book> = self
            .storage
            .books_by_ids(&ids)
            .await?
            .into_iter()
            .filter_map(|b| Some((b.id?, b)))
            .collect();
        Ok(ties
            .into_iter()
            .filter_map(|tie| {
                let book = books.remove(&tie.book_id)?;
                Some(RelatedItem { book, tie })
            })
            .collect())
    }

    /// The reader says `part` is a part of `whole`, replacing what the reader said of the two
    /// before; what a provider says of them stays its own.
    /// Refused for a book in Recently deleted, for a book as a part of itself, and where `whole`
    /// is already a part, however far down, of `part`.
    pub async fn set_part_of(
        &self,
        part: i64,
        whole: i64,
        position: Option<i64>,
        locator: Option<&str>,
    ) -> Result<()> {
        self.refuse_removed(part).await?;
        self.refuse_removed(whole).await?;
        self.storage
            .set_part_of(part, whole, position, locator, Source::User)
            .await?;
        Ok(())
    }

    /// The reader says `part` is not a part of `whole`; returns whether it was shown as one.
    /// Both stay. Allowed for a book in Recently deleted, so a tie to one can be taken back.
    pub async fn remove_part_of(&self, part: i64, whole: i64) -> Result<bool> {
        self.storage.remove_part_of(part, whole).await
    }

    /// The identifiers a book holds besides its ISBNs.
    pub async fn item_identifiers(&self, book_id: i64) -> Result<Vec<ItemIdentifier>> {
        self.storage.item_identifiers(book_id).await
    }

    pub async fn create_note(&self, input: NewNoteInput) -> Result<CreatedNote> {
        if let Some(id) = input.book_id {
            self.refuse_removed(id).await?;
        }
        let book = match input.book_id {
            Some(id) => self.storage.get_book(id).await?,
            None => None,
        };
        notes::create_note(&self.storage, &self.config.vault_dir, book.as_ref(), input).await
    }

    /// Notes, newest first. `limit` cuts along `created_at`; `None` is every note, for walking the
    /// graph.
    pub async fn list_notes(
        &self,
        scope: NoteScope,
        limit: Option<i64>,
    ) -> Result<Vec<NoteRecord>> {
        self.storage.list_notes(scope, limit).await
    }

    /// Everything the reader wrote or kept matching one query, as one ranked list. `source` narrows
    /// which indexes are asked, never the order; `book_id` must be applied here because `limit` cuts
    /// the global list, so filtering afterwards loses hits. Empty query is no hits.
    pub async fn search_marks(
        &self,
        query: &str,
        source: Option<SearchSource>,
        book_id: Option<i64>,
        limit: i64,
    ) -> Result<Vec<SearchHit>> {
        self.storage
            .search_marks(query, source, book_id, limit)
            .await
    }

    pub async fn get_note(&self, note_id: i64) -> Result<Option<NoteRecord>> {
        self.storage.get_note(note_id).await
    }

    /// One older note to offer back on `today`, the caller's local date (the engine has no zone).
    /// `None` is ordinary for a young or empty notebook.
    pub async fn resurface_note(&self, today: time::Date) -> Result<Option<Resurfaced>> {
        self.storage.resurface_note(today).await
    }

    /// One older passage to offer back on `today`, the caller's local date; see
    /// [`Self::resurface_note`].
    pub async fn resurface_passage(&self, today: time::Date) -> Result<Option<ResurfacedPassage>> {
        self.storage.resurface_passage(today).await
    }

    /// This reading's note of that kind (`kind` is [`NoteKind::as_str`]); at most one exists.
    pub async fn note_for_reading(
        &self,
        reading_id: i64,
        kind: &str,
    ) -> Result<Option<NoteRecord>> {
        self.storage.note_for_reading(reading_id, kind).await
    }

    /// The note's file in the vault. Refused, touching nothing, for a stored path that is not a
    /// markdown file inside the vault ([`notes::note_file`]), as another device may have sent.
    pub fn note_path(&self, note: &NoteRecord) -> Result<PathBuf> {
        notes::note_file(&self.config.vault_dir, &note.file_path)
    }

    /// The note's file, for writing, deleting or reading into the index: [`Engine::note_path`],
    /// refused when the file is another note's. Another note owns it when their paths differ only
    /// in case or Unicode normalisation and its path sorts first (`storage::notes::path_key`);
    /// and, since no key can match every file system, when the file exists and is the same file
    /// as another note's, by identity on disk, and that note's path sorts first.
    pub(crate) async fn owned_note_file(&self, note: &NoteRecord) -> Result<PathBuf> {
        let refuse = || {
            EngineError::InvalidInput(
                "a note's file belongs to another note whose path names the same file".into(),
            )
        };
        let file = self.note_path(note)?;
        if self
            .storage
            .note_shares_a_file(note.id, &note.file_path)
            .await?
        {
            return Err(refuse());
        }
        let Some(identity) = notes::file_identity(&file) else {
            return Ok(file);
        };
        let vault = self.config.vault_dir.clone();
        let others = self.storage.note_files().await?;
        let (id, path) = (note.id, note.file_path.clone());
        let shared = tokio::task::spawn_blocking(move || {
            others.iter().any(|other| {
                other.id != id
                    && other.file_path < path
                    && notes::note_file(&vault, &other.file_path)
                        .ok()
                        .and_then(|f| notes::file_identity(&f))
                        .is_some_and(|other| other == identity)
            })
        })
        .await
        .map_err(|e| EngineError::Other(format!("comparing note files: {e}")))?;
        if shared {
            return Err(refuse());
        }
        Ok(file)
    }

    /// Each `[[wikilink]]` this note's body wrote and the note it resolves to, if any.
    /// A target with no note yet is kept as text and resolves when that note appears.
    pub async fn outgoing_links(&self, note_id: i64) -> Result<Vec<OutgoingLink>> {
        self.storage.outgoing_links(note_id).await
    }

    pub async fn backlinks(&self, note_id: i64) -> Result<Vec<NoteRecord>> {
        self.storage.backlinks(note_id).await
    }

    /// Every link a note's body holds, in body order: wikilinks, embeds and `bookmole://` links,
    /// each with its fragment, where it sits, and what it reaches here. A link to something not
    /// here (yet) is listed unresolved, and resolves once it arrives. `NotFound` for no such note.
    pub async fn note_links_out(&self, note_id: i64) -> Result<Vec<storage::BodyLink>> {
        self.storage.note_links_out(note_id).await
    }

    /// Every link that reaches an item, passage, note or list, with the note it is written in,
    /// newest note first. `NotFound` for no such row.
    pub async fn backlinks_to(
        &self,
        kind: refs::RefKind,
        id: i64,
    ) -> Result<Vec<storage::Backlink>> {
        self.storage.backlinks_to(kind, id).await
    }

    /// Every link of a note in both directions, with the other note's book and, for incoming, the
    /// paragraph. Incoming first, then outgoing in body order; a self-link appears in neither.
    /// Paragraphs are the reader's writing, never above `trace!`. An unreadable source file gives
    /// `paragraph: None`.
    pub async fn link_contexts(&self, note_id: i64) -> Result<Vec<LinkContext>> {
        let mut books: std::collections::HashMap<i64, Option<Book>> =
            std::collections::HashMap::new();
        let mut out = Vec::new();

        for (target_title, source) in self.storage.incoming_links(note_id).await? {
            let paragraph = match self.note_body(&source) {
                Ok(body) => notes::link_paragraph(&body, &target_title),
                Err(e) => {
                    tracing::debug!(note_id = source.id, error = %e, "link source body unreadable");
                    None
                }
            };
            let book = self.book_face(&mut books, source.book_id).await?;
            out.push(LinkContext {
                direction: LinkDirection::Incoming,
                target_title,
                note: Some(source),
                book,
                paragraph,
            });
        }

        for link in self.storage.outgoing_links(note_id).await? {
            if link.to.as_ref().is_some_and(|n| n.id == note_id) {
                continue;
            }
            let book_id = link.to.as_ref().and_then(|n| n.book_id);
            let book = self.book_face(&mut books, book_id).await?;
            out.push(LinkContext {
                direction: LinkDirection::Outgoing,
                target_title: link.target_title,
                note: link.to,
                book,
                paragraph: None,
            });
        }
        Ok(out)
    }

    async fn book_face(
        &self,
        cache: &mut std::collections::HashMap<i64, Option<Book>>,
        book_id: Option<i64>,
    ) -> Result<Option<Book>> {
        let Some(id) = book_id else { return Ok(None) };
        if let Some(b) = cache.get(&id) {
            return Ok(b.clone());
        }
        let b = self.storage.get_book(id).await?;
        cache.insert(id, b.clone());
        Ok(b)
    }

    pub fn note_body(&self, note: &NoteRecord) -> Result<String> {
        let file = self.note_path(note)?;
        let content = std::fs::read_to_string(&file)?;
        Ok(notes::note_body(&content).trim_end().to_string())
    }

    /// Replaces a note's body, keeping its frontmatter, and reindexes FTS and wikilink edges.
    /// Refused with [`EngineError::ChangedSinceRead`] while another device's text is stored and
    /// not in the file yet.
    pub async fn update_note_body(&self, note: &NoteRecord, body: &str) -> Result<()> {
        self.rewrite_note(note, |_| Ok(body.to_owned())).await?;
        Ok(())
    }

    /// Removes the markdown file, then the row and FTS entry; a missing file is not an error, and
    /// a row whose path is refused, or whose file is another note's, loses its row alone.
    pub async fn delete_note(&self, note: &NoteRecord) -> Result<()> {
        if let Ok(file) = self.owned_note_file(note).await {
            match std::fs::remove_file(&file) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        self.storage.delete_note(note.id).await
    }

    /// Re-reads one note file and reindexes FTS and wikilink edges, since an outside edit may add a
    /// link.
    pub async fn refresh_note_from_disk(&self, note: &NoteRecord) -> Result<()> {
        let file = self.owned_note_file(note).await?;
        let content = std::fs::read_to_string(&file)?;
        notes::take_in(
            &self.storage,
            note.id,
            &note.file_path,
            &note.title,
            &content,
        )
        .await?;
        Ok(())
    }

    /// Files in the vault that sync kept or left rather than write over or remove, for the reader
    /// to settle: a note's file kept with another device's text beside it, the old file of a
    /// note moved elsewhere, the file of a note deleted elsewhere. A notice goes once the file it
    /// is about does (for a conflict, the copy beside the kept file), or when dismissed.
    pub async fn note_file_notices(&self) -> Result<Vec<NoteFileNotice>> {
        note_files::settle_notices(&self.storage, &self.config.vault_dir).await?;
        self.storage.note_file_notices().await
    }

    /// Stops listing a notice; its files stay as they are. `false` when there was none.
    pub async fn dismiss_note_file_notice(&self, id: i64) -> Result<bool> {
        self.storage.forget_note_file_notice(id).await
    }

    /// Follows the vault so outside edits stay searchable. The caller polls it; it spawns nothing.
    /// Fails where the platform cannot watch; degrade to [`Engine::reconcile_vault`].
    pub fn watch_vault(&self) -> Result<VaultWatcher> {
        watch::watch_vault(&self.config.vault_dir, self.storage.clone())
    }

    /// Brings every note's index in line with its file, once: the half a watcher cannot see, edits
    /// made while bookmole was not running. A note whose file is missing is left exactly as it is,
    /// and so is one whose file cannot be read, which is a warning.
    pub async fn reconcile_vault(&self) -> Result<VaultReconcile> {
        notes::reconcile_vault(&self.storage, &self.config.vault_dir).await
    }

    /// Opens this reading's reflection, creating it once and returning the same note after.
    /// `reading_id: None` is the current reading, opened if the book has none.
    pub async fn open_reflection(
        &self,
        book_id: i64,
        reading_id: Option<i64>,
    ) -> Result<CreatedNote> {
        self.open_anchored(book_id, reading_id, NoteKind::Reflection)
            .await
    }

    /// Opens this reading's review: public prose, the only note kind that carries a rating.
    /// Never derived from the reflection: no shared body or frontmatter.
    pub async fn open_review(&self, book_id: i64, reading_id: Option<i64>) -> Result<CreatedNote> {
        self.open_anchored(book_id, reading_id, NoteKind::Review)
            .await
    }

    pub async fn open_reflection_record(
        &self,
        book_id: i64,
        reading_id: Option<i64>,
    ) -> Result<NoteRecord> {
        self.open_anchored_record(book_id, reading_id, NoteKind::Reflection)
            .await
    }

    pub async fn open_review_record(
        &self,
        book_id: i64,
        reading_id: Option<i64>,
    ) -> Result<NoteRecord> {
        self.open_anchored_record(book_id, reading_id, NoteKind::Review)
            .await
    }

    async fn open_anchored_record(
        &self,
        book_id: i64,
        reading_id: Option<i64>,
        kind: NoteKind,
    ) -> Result<NoteRecord> {
        let note = self.open_anchored(book_id, reading_id, kind).await?;
        self.storage
            .get_note(note.id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("note id {}", note.id)))
    }

    async fn open_anchored(
        &self,
        book_id: i64,
        reading_id: Option<i64>,
        kind: NoteKind,
    ) -> Result<CreatedNote> {
        self.refuse_removed(book_id).await?;
        let book = self
            .storage
            .get_book(book_id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("book id {book_id}")))?;

        let reading_id = match reading_id {
            Some(id) => {
                let reading = self
                    .storage
                    .get_reading(id)
                    .await?
                    .ok_or_else(|| EngineError::NotFound(format!("reading id {id}")))?;
                if reading.book_id != book_id {
                    return Err(EngineError::InvalidInput(format!(
                        "reading {id} belongs to book {}, not {book_id}",
                        reading.book_id
                    )));
                }
                id
            }
            // `ensure_reading`, not `open_reading`: a second reading starts only when the user asks.
            None => {
                let now = time::OffsetDateTime::now_utc().unix_timestamp();
                self.storage
                    .ensure_reading(book_id, Some(now), "manual")
                    .await?
            }
        };

        if let Some(existing) = self
            .storage
            .note_for_reading(reading_id, kind.as_str())
            .await?
        {
            let links = self
                .storage
                .note_links(existing.id)
                .await?
                .into_iter()
                .map(|(target, _)| target)
                .collect();
            let file = self.note_path(&existing)?;
            return Ok(CreatedNote {
                id: existing.id,
                title: existing.title,
                file,
                links,
            });
        }

        let readings = self.storage.list_readings(book_id).await?;
        let nth = readings
            .iter()
            .position(|r| r.id == reading_id)
            .map(|i| i + 1);
        let label = match kind {
            NoteKind::Review => "Review",
            _ => "Reflection",
        };
        // The title is a wikilink target, so a reread's must not collide with the first reading's.
        let title = match nth {
            Some(n) if n > 1 => format!("{label}: {} ({n})", book.display_title()),
            _ => format!("{label}: {}", book.display_title()),
        };

        notes::create_note(
            &self.storage,
            &self.config.vault_dir,
            Some(&book),
            NewNoteInput {
                book_id: Some(book_id),
                reading_id: Some(reading_id),
                kind,
                title: Some(title),
                body: String::new(),
                ..Default::default()
            },
        )
        .await
    }

    /// Rates a review on the active scale, storing the raw value and scale id so the mapping
    /// stays re-derivable when the user edits it.
    pub async fn set_rating(&self, note_id: i64, value: f64) -> Result<()> {
        let note = self
            .storage
            .get_note(note_id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("note id {note_id}")))?;
        // A reflection's private score would not be the same number and must not share this column.
        if note.kind != NoteKind::Review.as_str() {
            return Err(EngineError::InvalidInput(format!(
                "note {note_id} is a {}; a rating belongs to a review",
                note.kind
            )));
        }
        let scale = self.storage.active_rating_scale().await?.ok_or_else(|| {
            EngineError::InvalidInput(
                "no rating scale defined — `bookmole rating scale --min --max --step`".into(),
            )
        })?;
        self.storage.set_review_rating(note_id, &scale, value).await
    }

    /// The review's rating on Goodreads' 0-5 in quarters, `None` when unrated.
    /// An unmapped rating is [`EngineError::UnmappedRating`], never rounded.
    pub async fn goodreads_rating(&self, note_id: i64) -> Result<Option<f64>> {
        let Some(rating) = self.storage.review_rating(note_id).await? else {
            return Ok(None);
        };
        match self
            .storage
            .goodreads_for(&rating.scale, rating.value)
            .await?
        {
            Some(g) => Ok(Some(g)),
            None => Err(EngineError::UnmappedRating {
                value: rating.value,
                scale: rating.scale.name,
            }),
        }
    }

    /// The review's raw rating value together with its scale; a value is meaningless without its scale.
    pub async fn review_rating(&self, note_id: i64) -> Result<Option<Rating>> {
        self.storage.review_rating(note_id).await
    }

    /// Unrates a review; `false` when it had no rating, so a repeat is a no-op.
    pub async fn clear_review_rating(&self, note_id: i64) -> Result<bool> {
        self.storage.clear_review_rating(note_id).await
    }

    /// Defines a scale, or redefines one by name. A new scale becomes the default; redefining keeps the
    /// flag.
    pub async fn put_rating_scale(
        &self,
        name: &str,
        min: f64,
        max: f64,
        step: f64,
    ) -> Result<RatingScale> {
        self.storage.put_rating_scale(name, min, max, step).await
    }

    pub async fn rating_scales(&self) -> Result<Vec<RatingScale>> {
        self.storage.list_rating_scales().await
    }

    /// The scale flagged `is_default`, with deliberately no ordering fallback.
    pub async fn active_rating_scale(&self) -> Result<Option<RatingScale>> {
        self.storage.active_rating_scale().await
    }

    pub async fn rating_scale_by_name(&self, name: &str) -> Result<Option<RatingScale>> {
        self.storage.rating_scale_by_name(name).await
    }

    /// What this scale's values mean on Goodreads' 0-5 in quarters: an explicit lookup table;
    /// a point with no entry is reported, never rounded.
    pub async fn rating_map(&self, scale_id: i64) -> Result<Vec<(f64, f64)>> {
        self.storage.rating_map(scale_id).await
    }

    pub async fn map_rating(&self, scale: &RatingScale, value: f64, goodreads: f64) -> Result<()> {
        self.storage.map_rating(scale, value, goodreads).await
    }

    /// Cites a highlight from a note by reference, so the citation survives a device refresh.
    pub async fn cite(&self, note_id: i64, highlight_id: i64) -> Result<()> {
        self.storage.add_citation(note_id, highlight_id).await?;
        Ok(())
    }

    pub async fn uncite(&self, note_id: i64, highlight_id: i64) -> Result<bool> {
        self.storage.remove_citation(note_id, highlight_id).await
    }

    pub async fn citations_for(&self, note_id: i64) -> Result<Vec<Highlight>> {
        self.storage.citations_for(note_id).await
    }

    /// Which passages each note cites, one entry per requested id in the order asked, empties included.
    /// Returns ids, not rows, so the reader's text is not sent once per citing note.
    pub async fn citations_for_notes(&self, note_ids: &[i64]) -> Result<Vec<NoteCitations>> {
        self.storage.citations_for_notes(note_ids).await
    }

    #[tracing::instrument(skip(self), fields(path = %path.display(), dry_run = opts.dry_run))]
    pub async fn import_goodreads(
        &self,
        path: &Path,
        opts: goodreads::ImportOptions,
    ) -> Result<GoodreadsReport> {
        goodreads::import(self, path, opts).await
    }

    /// Builds a Goodreads-importable CSV of the library plus every failure; the caller owns the file.
    pub async fn export_goodreads(&self) -> Result<(String, Vec<Diagnostic>)> {
        goodreads::export(self).await
    }

    /// Records that a Goodreads row is that book, so it is never re-guessed.
    /// Takes Goodreads' own `Book Id`; a row without one cannot be linked, as nothing else is stable.
    pub async fn link_goodreads_row(&self, external_id: &str, book_id: i64) -> Result<()> {
        self.link_foreign_record(goodreads::SOURCE, external_id, book_id)
            .await
    }

    /// Which calibre tools this machine has, resolved once at [`Engine::open`]; never prompt to
    /// install.
    pub fn calibre(&self) -> &Calibre {
        &self.calibre
    }

    /// Converts a book between formats through `ebook-convert`, which reads both off the extensions.
    /// Refuses to overwrite unless told: the output path is typed by hand and a lost file has no undo.
    #[tracing::instrument(skip(self), fields(input = %input.display(), output = %output.display()))]
    pub async fn convert_ebook(
        &self,
        input: &Path,
        output: &Path,
        overwrite: bool,
    ) -> Result<PathBuf> {
        calibre::convert(&self.calibre, input, output, overwrite).await
    }

    pub async fn calibre_library(&self, library: Option<&Path>) -> Result<Vec<CalibreBook>> {
        calibre::list_library(&self.calibre, library).await
    }

    #[tracing::instrument(skip(self), fields(dry_run = opts.dry_run))]
    pub async fn import_calibre_library(
        &self,
        opts: &calibre::ImportOptions,
    ) -> Result<CalibreReport> {
        let mut report = calibre::import(self, opts).await?;
        if !opts.dry_run && self.storage.file_home().await?.home == FileHome::Bookmole {
            let mut books: Vec<i64> = report.books.iter().filter_map(|b| b.book_id).collect();
            books.sort_unstable();
            books.dedup();
            let location = self.store_location().await?;
            match book_store::copy_calibre_files(&self.storage, &location, false, Some(&books))
                .await
            {
                Ok(entries) => report.store_copy = Some(entries),
                Err(e) => report.store_copy_error = Some(e.to_string()),
            }
        }
        Ok(report)
    }

    /// Records that a calibre book is that book of ours.
    /// Keyed on calibre's uuid, never its `id`: ids are per-library and reused after a delete.
    pub async fn link_calibre_book(&self, uuid: &str, book_id: i64) -> Result<()> {
        self.link_foreign_record(calibre::SOURCE, uuid, book_id)
            .await
    }

    async fn link_foreign_record(
        &self,
        source: &str,
        external_id: &str,
        book_id: i64,
    ) -> Result<()> {
        if external_id.trim().is_empty() {
            return Err(EngineError::InvalidInput(format!(
                "that {source} record has no id, so there is nothing to link it by"
            )));
        }
        if self.storage.get_book(book_id).await?.is_none() {
            return Err(EngineError::NotFound(format!("book {book_id}")));
        }
        self.storage
            .link_external_id(source, external_id, book_id)
            .await
    }

    /// Captures a flashcard, optionally anchored to its source passage. Returns `false` when the card
    /// already existed (`UNIQUE(book_id, word)`), which is not a failure. The book and highlight pair
    /// is re-read here, not trusted: a highlight of another book is refused.
    pub async fn create_flashcard(
        &self,
        book_id: i64,
        highlight_id: Option<i64>,
        word: &str,
        context: Option<&str>,
    ) -> Result<bool> {
        self.refuse_removed(book_id).await?;
        // Trimmed because `UNIQUE(book_id, word)` is the dedup and " mot" and "mot" are one word.
        let word = word.trim();
        if word.is_empty() {
            return Err(EngineError::InvalidInput(
                "a flashcard needs a word".to_string(),
            ));
        }
        if self.storage.get_book(book_id).await?.is_none() {
            return Err(EngineError::NotFound(format!("book {book_id}")));
        }
        if let Some(hid) = highlight_id {
            match self.storage.highlight_book(hid).await? {
                None => return Err(EngineError::NotFound(format!("highlight {hid}"))),
                Some(owner) if owner != book_id => {
                    return Err(EngineError::InvalidInput(format!(
                        "highlight {hid} belongs to book {owner}, not book {book_id}"
                    )));
                }
                Some(_) => {}
            }
        }
        self.storage
            .insert_flashcard(book_id, highlight_id, word, context)
            .await
    }

    pub async fn list_flashcards(&self, include_exported: bool) -> Result<Vec<FlashcardRow>> {
        self.storage.list_flashcards(include_exported).await
    }

    pub async fn list_flashcards_for_book(&self, book_id: i64) -> Result<Vec<FlashcardRow>> {
        self.storage.list_flashcards_for_book(book_id).await
    }

    pub async fn export_flashcards(&self, include_exported: bool) -> Result<(String, usize)> {
        let cards = self.storage.list_flashcards(include_exported).await?;
        let tsv = flashcards::export_tsv(&cards);
        let ids: Vec<i64> = cards.iter().map(|c| c.id).collect();
        self.storage.mark_flashcards_exported(&ids).await?;
        Ok((tsv, ids.len()))
    }

    /// Anki's text-import format with a stable GUID per card, so a re-import updates rather than
    /// duplicates. `book_id: None` is the whole library; an unknown book is `NotFound`. Exported cards
    /// are marked, so `include_exported: false` means only cards made since the last file. They are
    /// marked before the caller has the text: to write a file, use [`Engine::write_anki_export`].
    pub async fn export_anki(
        &self,
        book_id: Option<i64>,
        include_exported: bool,
    ) -> Result<AnkiExport> {
        let (export, ids) = self.build_anki(book_id, include_exported).await?;
        self.storage.mark_flashcards_exported(&ids).await?;
        Ok(export)
    }

    /// [`Engine::export_anki`] without marking: the text and card ids; marking is the caller's, after
    /// delivery.
    async fn build_anki(
        &self,
        book_id: Option<i64>,
        include_exported: bool,
    ) -> Result<(AnkiExport, Vec<i64>)> {
        let (cards, scope) = match book_id {
            None => (self.storage.list_flashcards(include_exported).await?, None),
            Some(id) => {
                let book = self
                    .storage
                    .get_book(id)
                    .await?
                    .ok_or_else(|| EngineError::NotFound(format!("book {id}")))?;
                let cards = self
                    .storage
                    .list_flashcards_for_book(id)
                    .await?
                    .into_iter()
                    .filter(|c| include_exported || !c.exported)
                    .collect();
                (cards, book.title)
            }
        };

        let mut authors: std::collections::HashMap<i64, Vec<String>> =
            std::collections::HashMap::new();
        for c in &cards {
            if let std::collections::hash_map::Entry::Vacant(slot) = authors.entry(c.book_id) {
                let names = self
                    .storage
                    .get_book(c.book_id)
                    .await?
                    .map(|b| b.authors_in_display_order())
                    .unwrap_or_default();
                slot.insert(names);
            }
        }
        let notes: Vec<flashcards::AnkiCard<'_>> = cards
            .iter()
            .map(|card| flashcards::AnkiCard {
                card,
                authors: authors.get(&card.book_id).map_or(&[][..], Vec::as_slice),
            })
            .collect();
        let text = flashcards::export_anki(&notes);

        let now = time::OffsetDateTime::now_utc();
        let stamp = format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}",
            now.year(),
            u8::from(now.month()),
            now.day(),
            now.hour(),
            now.minute(),
            now.second()
        );
        let filename = flashcards::anki_filename(scope.as_deref(), &stamp);

        let ids: Vec<i64> = cards.iter().map(|c| c.id).collect();
        Ok((
            AnkiExport {
                text,
                count: ids.len(),
                filename,
            },
            ids,
        ))
    }

    pub fn exports_dir(&self) -> &Path {
        &self.config.exports_dir
    }

    /// [`Engine::export_anki`] written to [`Engine::exports_dir`]; writes nothing when no card went
    /// out.
    pub async fn save_anki_export(
        &self,
        book_id: Option<i64>,
        include_exported: bool,
    ) -> Result<SavedAnkiExport> {
        self.write_anki_export(book_id, include_exported, |filename| {
            let dir = self.exports_dir();
            std::fs::create_dir_all(dir)?;
            // A same-second export gets a suffix, not an overwrite: the first file's cards are already marked.
            let mut path = dir.join(filename);
            let mut n = 2;
            while path.exists() {
                let stem = filename.trim_end_matches(".txt");
                path = dir.join(format!("{stem}-{n}.txt"));
                n += 1;
            }
            Ok(path)
        })
        .await
    }

    /// [`Engine::export_anki`] written where `place` says, given the suggested file name; writes
    /// nothing when no card went out. Cards are marked only after the write lands, so a failed
    /// write loses none.
    pub async fn write_anki_export(
        &self,
        book_id: Option<i64>,
        include_exported: bool,
        place: impl FnOnce(&str) -> Result<PathBuf>,
    ) -> Result<SavedAnkiExport> {
        let (export, ids) = self.build_anki(book_id, include_exported).await?;
        if export.count == 0 {
            return Ok(SavedAnkiExport {
                path: None,
                count: 0,
            });
        }
        let path = place(&export.filename)?;
        let mut file = std::fs::File::create(&path)?;
        std::io::Write::write_all(&mut file, export.text.as_bytes())?;
        // A pipe or a terminal cannot be synced.
        if file.metadata()?.is_file() {
            file.sync_all()?;
        }
        self.storage.mark_flashcards_exported(&ids).await?;
        Ok(SavedAnkiExport {
            path: Some(path),
            count: export.count,
        })
    }

    pub async fn list_lists(&self, sort: ListSort, preview: usize) -> Result<Vec<ListSummary>> {
        self.storage.list_summaries(sort, preview).await
    }

    pub async fn get_list(&self, id: i64) -> Result<BookList> {
        self.storage.get_list(id).await
    }

    pub async fn create_list(&self, name: &str, description: Option<&str>) -> Result<BookList> {
        self.storage.create_list(name, description).await
    }

    pub async fn update_list(
        &self,
        id: i64,
        name: &str,
        description: Option<&str>,
    ) -> Result<BookList> {
        self.storage.update_list(id, name, description).await
    }

    pub async fn delete_list(&self, id: i64) -> Result<()> {
        self.storage.delete_list(id).await
    }

    pub async fn list_entries(
        &self,
        list_id: i64,
        show: EntryShow,
        sort: EntrySort,
    ) -> Result<Vec<ListEntry>> {
        self.storage.list_entries(list_id, show, sort).await
    }

    pub async fn add_to_list(
        &self,
        list_id: i64,
        book_id: i64,
        note: Option<&str>,
    ) -> Result<ListEntry> {
        self.refuse_removed(book_id).await?;
        self.storage.add_to_list(list_id, book_id, note).await
    }

    /// Puts a search result on a list without owning it. An existing book is reused, matched by ISBN
    /// then by `koreader::scores_for`, taking only a match it may link unasked; otherwise the book is
    /// created through `save_book` with no copy, so it is on the list and not in the library.
    /// Idempotent.
    pub async fn add_candidate_to_list(
        &self,
        list_id: i64,
        candidate: &Book,
        note: Option<&str>,
    ) -> Result<ListEntry> {
        self.add_claimed_candidate_to_list(list_id, candidate, &[], note)
            .await
    }

    /// [`Engine::add_candidate_to_list`] for a search result: a book it creates is stamped as
    /// [`Engine::save_search_result`] stamps one. A book already known is reused and not written.
    pub async fn add_search_result_to_list(
        &self,
        list_id: i64,
        candidate: &Book,
        claims: &[FieldClaim],
        note: Option<&str>,
    ) -> Result<ListEntry> {
        let claims = claimed_columns(claims)?;
        self.add_claimed_candidate_to_list(list_id, candidate, &claims, note)
            .await
    }

    /// [`Engine::add_search_result_to_list`], and whether it brought the book back from Recently
    /// deleted.
    pub async fn add_search_result_to_list_reported(
        &self,
        list_id: i64,
        candidate: &Book,
        claims: &[FieldClaim],
        note: Option<&str>,
    ) -> Result<(ListEntry, bool)> {
        let before = self.removed_now().await?;
        let entry = self
            .add_search_result_to_list(list_id, candidate, claims, note)
            .await?;
        Ok((entry, self.restored_since(&before).await?))
    }

    async fn add_claimed_candidate_to_list(
        &self,
        list_id: i64,
        candidate: &Book,
        claims: &[(&'static str, storage::Source)],
        note: Option<&str>,
    ) -> Result<ListEntry> {
        // A missing list is `NotFound` before a book is created for it.
        self.storage.get_list(list_id).await?;
        let mut found = None;
        for raw in [&candidate.isbn_13, &candidate.isbn_10]
            .into_iter()
            .flatten()
        {
            let isbn = normalize_isbn(raw).unwrap_or_else(|| raw.clone());
            if let Some(b) = self.storage.find_book_by_isbn(&isbn).await? {
                found = b.id;
                break;
            }
        }
        if found.is_none() {
            let query = matching::Query::new(candidate.title.as_deref(), &candidate.authors);
            found = koreader::scores_for(&self.storage, &query)
                .await?
                .into_iter()
                .next()
                .filter(|s| s.can_auto)
                .and_then(|s| s.book.id);
        }
        let book_id = match found {
            Some(id) => id,
            None => {
                let mut fresh = candidate.clone();
                fresh.id = None;
                self.save_book_claimed(&fresh, claims)
                    .await?
                    .id
                    .ok_or_else(|| EngineError::Other("a stored book has an id".into()))?
            }
        };
        // Putting a book found again on a list is adding it: one in Recently deleted comes back.
        self.restored_by_import(book_id, false).await?;
        self.storage.add_to_list(list_id, book_id, note).await
    }

    pub async fn remove_from_list(&self, list_id: i64, book_id: i64) -> Result<()> {
        self.refuse_removed(book_id).await?;
        self.storage.remove_from_list(list_id, book_id).await
    }

    pub async fn move_in_list(&self, list_id: i64, book_id: i64, to: usize) -> Result<()> {
        self.refuse_removed(book_id).await?;
        self.storage.move_in_list(list_id, book_id, to).await
    }

    pub async fn set_list_note(
        &self,
        list_id: i64,
        book_id: i64,
        note: Option<&str>,
    ) -> Result<()> {
        self.refuse_removed(book_id).await?;
        self.storage.set_list_note(list_id, book_id, note).await
    }

    pub async fn lists_for_book(&self, book_id: i64) -> Result<Vec<ListMembership>> {
        self.storage.lists_for_book(book_id).await
    }

    pub async fn list_timeline(&self, list_id: i64) -> Result<ListTimeline> {
        self.storage.list_timeline(list_id).await
    }

    pub async fn shelf_suggestions(&self, preview: usize) -> Result<Vec<ShelfSuggestion>> {
        self.storage.shelf_suggestions(preview).await
    }

    pub async fn keep_shelf(&self, source: &str, tag: &str) -> Result<BookList> {
        self.storage.keep_shelf(source, tag).await
    }

    pub async fn dismiss_shelf(&self, source: &str, tag: &str) -> Result<()> {
        self.storage.dismiss_shelf(source, tag).await
    }

    // A book is in the library when it has a copy not ended (`have_now` is not `false`), or any
    // copy and has been touched. Only the reader changes `have_now`; copies never delete a book.

    pub async fn add_copy(&self, new: &NewCopy) -> Result<Copy> {
        self.refuse_removed(new.book_id).await?;
        self.storage.create_copy(new).await
    }

    pub async fn get_copy(&self, id: i64) -> Result<Option<Copy>> {
        self.storage.get_copy(id).await
    }

    pub async fn copies_for_book(&self, book_id: i64) -> Result<Vec<Copy>> {
        self.storage.copies_for_book(book_id).await
    }

    /// Writes a copy's user-editable fields; the only way `have_now` changes.
    pub async fn update_copy(&self, copy: &Copy) -> Result<bool> {
        self.refuse_removed_copy(copy.id).await?;
        self.storage.update_copy(copy).await
    }

    pub async fn delete_copy(&self, id: i64) -> Result<bool> {
        self.refuse_removed_copy(id).await?;
        self.storage.delete_copy(id).await
    }

    pub async fn copy_for_place(&self, kind: PlaceKind, reference: &str) -> Result<Option<Copy>> {
        self.storage.copy_for_place(kind, reference).await
    }

    pub async fn attach_place(&self, copy_id: i64, place: &NewPlace) -> Result<PlaceAttach> {
        self.refuse_removed_copy(copy_id).await?;
        self.storage.attach_place(copy_id, place).await
    }

    /// For frontends with no "how do you have it" step: records one `unrecorded` copy so a created book
    /// stays on the shelf. Returns `None` if the book has any copy; call only after a creating save.
    pub async fn ensure_unrecorded_copy(&self, book_id: i64) -> Result<Option<Copy>> {
        self.refuse_removed(book_id).await?;
        if !self.storage.copies_for_book(book_id).await?.is_empty() {
            return Ok(None);
        }
        let new = NewCopy::new(book_id, None, Tenure::Unrecorded, LearnedFrom::User);
        self.storage.create_copy(&new).await.map(Some)
    }

    /// [`Engine::save_book`] that records an `unrecorded` copy when the save created the book;
    /// an update to an existing book adds nothing.
    pub async fn save_book_unrecorded(&self, book: &Book) -> Result<Book> {
        self.save_unrecorded_claimed(book, &[]).await
    }

    /// [`Engine::save_book_unrecorded`] for a search result, stamping each claimed field as
    /// [`Engine::save_search_result`] does.
    pub async fn save_search_result_unrecorded(
        &self,
        book: &Book,
        claims: &[FieldClaim],
    ) -> Result<Book> {
        let claims = claimed_columns(claims)?;
        self.save_unrecorded_claimed(book, &claims).await
    }

    async fn save_unrecorded_claimed(
        &self,
        book: &Book,
        claims: &[(&'static str, storage::Source)],
    ) -> Result<Book> {
        let mut book = book.clone();
        kinds::normalise_in(&mut book)?;
        let id = self
            .storage
            .upsert_book_with_first_copy(&book, claims, |id| {
                NewCopy::new(id, None, Tenure::Unrecorded, LearnedFrom::User)
            })
            .await?;
        self.storage
            .get_book(id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("book id {id}")))
    }

    /// Keeps this copy's file on this computer; explicit, never by import. When Bookmole is the
    /// home of files the file goes into the book store under its book's folder; otherwise into
    /// `database/files/` with a `store` place attached.
    pub async fn keep_copy_here(&self, copy_id: i64) -> Result<KeptCopy> {
        self.refuse_removed_copy(copy_id).await?;
        if self.storage.file_home().await?.home != FileHome::Bookmole {
            return files::keep_copy_here(&self.storage, &self.config.files_dir, copy_id).await;
        }
        let copy = self
            .storage
            .get_copy(copy_id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("copy id {copy_id}")))?;
        let src = files::copy_file_here(&copy).ok_or_else(|| {
            EngineError::InvalidInput("this copy has no file on this computer to keep".into())
        })?;
        let added = self.add_stored_file(copy.book_id, &src).await?;
        Ok(KeptCopy {
            sha256: added.file.sha256,
            stored_path: added.file.path.unwrap_or_default(),
            already_present: added.outcome == AddOutcome::AlreadyHeld,
            attached: None,
        })
    }

    /// Derived facts about a copy a frontend must not guess: format, whether *Keep a copy here* works,
    /// and the paired reader name for each `reader` place.
    pub async fn copy_facts(&self, copy: &Copy) -> Result<CopyFacts> {
        let has = |k: PlaceKind| copy.places.iter().any(|p| p.kind == k);
        let in_book_store = self
            .storage
            .store_files_for_book(copy.book_id)
            .await?
            .iter()
            .any(|f| {
                f.place.is_some()
                    && copy.places.iter().any(|p| {
                        p.kind == PlaceKind::Path && p.last_hash.as_deref() == Some(&f.sha256)
                    })
            });
        let can_keep_here = !has(PlaceKind::Store)
            && !in_book_store
            && copy.places.iter().any(|p| {
                p.kind == PlaceKind::Path
                    && p.missing_since.is_none()
                    && Path::new(&p.reference).is_file()
            });
        let stored = if has(PlaceKind::Store) {
            self.storage.book_files(copy.book_id).await?
        } else {
            Vec::new()
        };
        let mut reader_devices = Vec::new();
        for p in copy.places.iter().filter(|p| p.kind == PlaceKind::Reader) {
            if let Some(id) = &p.detail
                && let Some(name) = self.storage.paired_device(id).await?.and_then(|d| d.label)
            {
                reader_devices.push((p.reference.clone(), name));
            }
        }
        Ok(CopyFacts {
            format: copies::derive_format(&copy.places, &stored),
            can_keep_here,
            reader_devices,
        })
    }

    /// Where each of a book's highlights sits in its file, in [`Engine::list_highlights`] order.
    /// An unknown book is `NotFound`.
    pub async fn highlight_positions(&self, book_id: i64) -> Result<Vec<HighlightPosition>> {
        if self.storage.get_book(book_id).await?.is_none() {
            return Err(EngineError::NotFound(format!("book id {book_id}")));
        }
        self.storage.highlight_positions(book_id).await
    }

    /// The reference shown for a row, or `None` when nothing has asked for one. A row that is
    /// not here is `NotFound`.
    pub async fn ref_of(&self, kind: refs::RefKind, id: i64) -> Result<Option<refs::Ref>> {
        if !self.storage.ref_owner_exists(kind, id).await? {
            return Err(EngineError::NotFound(format!("{kind} id {id}")));
        }
        self.storage.ref_of(kind, id).await
    }

    /// The reference shown for a row, made now if it has none; the only call that makes one.
    pub async fn ensure_ref(&self, kind: refs::RefKind, id: i64) -> Result<refs::Ref> {
        self.storage.ensure_ref(kind, id).await
    }

    /// What a bare reference or a `bookmole://` URI names here. Text that is neither is
    /// `InvalidInput`; one this library holds no row for resolves with no id.
    pub async fn resolve_ref(&self, text: &str) -> Result<refs::ResolvedRef> {
        use refs::{RefText, ResolvedKind, ResolvedRef, Uri};
        let parsed = RefText::parse(text).ok_or_else(|| {
            EngineError::InvalidInput("not a reference or bookmole:// URI".into())
        })?;
        let (kind, reference, fragment) = match parsed {
            RefText::Bare(r) => (None, r, None),
            RefText::Uri(Uri::Entity(u)) => (Some(u.kind), u.reference, u.fragment),
            RefText::Uri(Uri::Other { kind, .. }) => {
                return Ok(ResolvedRef {
                    kind: Some(ResolvedKind::Other(kind)),
                    id: None,
                    fragment: None,
                });
            }
        };
        let found = self.storage.resolve_ref(kind, reference).await?;
        Ok(ResolvedRef {
            kind: found.map(|(k, _)| k).or(kind).map(ResolvedKind::Known),
            id: found.map(|(_, id)| id),
            fragment,
        })
    }

    /// One passage whole. An unknown id is `NotFound`.
    pub async fn passage(&self, id: i64) -> Result<passage::Passage> {
        let Some(p) = self.storage.stored_passage(id).await? else {
            return Err(EngineError::NotFound(format!("passage id {id}")));
        };
        let reference = self.storage.ref_of(refs::RefKind::Passage, id).await?;
        let book = self.storage.get_book(p.book_id).await?;
        let pos_kind = p.pos_kind.as_deref().map(PosKind::from_stored);
        let anchor =
            anchor::Anchor::from_row(pos_kind.as_ref(), p.pos0.as_deref(), p.pos1.as_deref());
        Ok(passage::Passage {
            id: p.id,
            reference,
            book,
            text: p.text,
            page: p.page,
            page_label: p.page_label,
            chapter: p.chapter,
            anchor,
            mark: p.mark.and_then(|m| m.parse().ok()),
            origin: p.origin,
            colour: p.colour,
            annotation: p.annotation,
            origin_note: p.origin_note,
            marked_at: p.marked_at,
        })
    }

    /// The passage a reference or `bookmole://passage/` URI names. Text that is neither, or a
    /// URI of another kind, is `InvalidInput`; one naming no passage here is `NotFound`.
    pub async fn passage_by_ref(&self, text: &str) -> Result<passage::Passage> {
        use refs::{RefKind, RefText, Uri};
        let reference = match RefText::parse(text) {
            Some(RefText::Bare(r)) => r,
            Some(RefText::Uri(Uri::Entity(u))) if u.kind == RefKind::Passage => u.reference,
            Some(RefText::Uri(_)) => {
                return Err(EngineError::InvalidInput(
                    "the URI names something other than a passage".into(),
                ));
            }
            None => {
                return Err(EngineError::InvalidInput(
                    "not a reference or bookmole:// URI".into(),
                ));
            }
        };
        match self
            .storage
            .resolve_ref(Some(RefKind::Passage), reference)
            .await?
        {
            Some((_, id)) => self.passage(id).await,
            None => Err(EngineError::NotFound(format!("passage {reference}"))),
        }
    }

    pub async fn highlight_origins(&self, book_id: i64) -> Result<Vec<HighlightOriginFact>> {
        let copies = self.storage.copies_for_book(book_id).await?;
        let mut by_copy = std::collections::HashMap::new();
        for copy in &copies {
            let facts = self.copy_facts(copy).await?;
            let device = facts.reader_devices.into_iter().next().map(|(_, n)| n);
            let local = copy.places.iter().any(|p| {
                matches!(
                    p.kind,
                    PlaceKind::Path | PlaceKind::Store | PlaceKind::Calibre | PlaceKind::AppleBooks
                )
            });
            by_copy.insert(copy.id, (device, local));
        }
        Ok(self
            .storage
            .list_highlights(book_id)
            .await?
            .into_iter()
            .map(|h| {
                let (device_name, on_this_computer) = h
                    .copy_id
                    .and_then(|c| by_copy.get(&c).cloned())
                    .unwrap_or((None, false));
                HighlightOriginFact {
                    highlight_id: h.id,
                    origin: h.origin,
                    copy_id: h.copy_id,
                    device_name,
                    on_this_computer,
                    pos_kind: h.pos_kind,
                    text_unavailable: h.text_unavailable,
                }
            })
            .collect())
    }

    /// One row per file of a copy's file-bearing places, in copy then place order; `reader` and
    /// `apple_books` places give no row. `path` places read size and `on_disk` now, since an epub
    /// `path` place is never rescanned. A `calibre` place gives a row per recorded format path, or one
    /// pathless row carrying the library root. An unknown book is `NotFound`.
    pub async fn copy_files(&self, book_id: i64) -> Result<Vec<CopyFile>> {
        if self.storage.get_book(book_id).await?.is_none() {
            return Err(EngineError::NotFound(format!("book id {book_id}")));
        }
        fn look(path: &Path) -> (Option<bool>, Option<i64>) {
            match std::fs::metadata(path) {
                Ok(m) if m.is_file() => (Some(true), Some(m.len() as i64)),
                _ => (Some(false), None),
            }
        }
        let mut out = Vec::new();
        for copy in self.storage.copies_for_book(book_id).await? {
            for place in &copy.places {
                let row = |format: Option<String>,
                           path: Option<PathBuf>,
                           calibre_library: Option<String>,
                           on_disk: Option<bool>,
                           size: Option<i64>| CopyFile {
                    copy_id: copy.id,
                    kind: place.kind,
                    reference: place.reference.clone(),
                    format,
                    path,
                    calibre_library,
                    on_disk,
                    size,
                    missing_since: place.missing_since,
                    last_seen_at: place.last_seen_at,
                };
                match place.kind {
                    PlaceKind::Path => {
                        let path = PathBuf::from(&place.reference);
                        let format = Some(files::format_of(&path)).filter(|f| f != "bin");
                        let (on_disk, size) = look(&path);
                        out.push(row(format, Some(path), None, on_disk, size));
                    }
                    PlaceKind::Store => match self.storage.book_file(&place.reference).await? {
                        Some(file) => {
                            let path = self.file_path(&file);
                            let on_disk = Some(path.is_file());
                            out.push(row(
                                Some(file.format.to_lowercase()),
                                Some(path),
                                None,
                                on_disk,
                                Some(file.size),
                            ));
                        }
                        None => out.push(row(None, None, None, None, None)),
                    },
                    PlaceKind::Calibre => {
                        let library = place
                            .detail
                            .as_deref()
                            .map(|d| copies::calibre_root(d).to_string());
                        let recorded = self
                            .storage
                            .place_files(PlaceKind::Calibre, &place.reference)
                            .await?;
                        if recorded.is_empty() {
                            out.push(row(None, None, library.clone(), None, None));
                        }
                        for f in recorded {
                            let (on_disk, size) = look(&f.path);
                            out.push(row(
                                Some(f.format),
                                Some(f.path),
                                library.clone(),
                                on_disk,
                                size,
                            ));
                        }
                    }
                    PlaceKind::Reader | PlaceKind::AppleBooks => {}
                }
            }
        }
        Ok(out)
    }

    /// One row per `(copy, origin)` (copy id, then origin; copy-less history first), with the reader
    /// and when the source was last read. No counts. An unknown book is `NotFound`.
    pub async fn copy_highlight_sources(&self, book_id: i64) -> Result<Vec<CopyHighlightSource>> {
        if self.storage.get_book(book_id).await?.is_none() {
            return Err(EngineError::NotFound(format!("book id {book_id}")));
        }
        let copies = self.storage.copies_for_book(book_id).await?;
        let mut device = std::collections::HashMap::new();
        for copy in &copies {
            let facts = self.copy_facts(copy).await?;
            device.insert(
                copy.id,
                facts.reader_devices.into_iter().next().map(|(_, n)| n),
            );
        }
        let mut groups = std::collections::BTreeMap::new();
        for h in self.storage.list_highlights(book_id).await? {
            groups.insert((h.copy_id, h.origin.as_str().to_owned()), h.origin);
        }
        let seen = |copy: &Copy, kind: PlaceKind, pdf_only: bool| {
            copy.places
                .iter()
                .filter(|p| p.kind == kind)
                .filter(|p| !pdf_only || files::format_of(Path::new(&p.reference)) == "pdf")
                .filter_map(|p| p.last_seen_at)
                .max()
        };
        Ok(groups
            .into_iter()
            .map(|((copy_id, _), origin)| {
                let copy = copy_id.and_then(|id| copies.iter().find(|c| c.id == id));
                let last_read_at = copy.and_then(|c| match origin {
                    HighlightOrigin::Koreader => seen(c, PlaceKind::Reader, false),
                    HighlightOrigin::Preview => seen(c, PlaceKind::Path, true),
                    HighlightOrigin::AppleBooks => seen(c, PlaceKind::AppleBooks, false),
                    HighlightOrigin::Kindle
                    | HighlightOrigin::KindleApp
                    | HighlightOrigin::Zotero
                    | HighlightOrigin::User
                    | HighlightOrigin::Unknown(_) => None,
                });
                CopyHighlightSource {
                    copy_id,
                    origin,
                    device_name: copy_id.and_then(|id| device.get(&id).cloned().flatten()),
                    last_read_at,
                }
            })
            .collect())
    }

    /// *Find the file*: this copy's file is at `path` now; re-checked (`NotFound`, `InvalidInput` if
    /// not a file or it belongs to another book's copy). One transaction attaches the `path` place and
    /// removes this copy's missing `path` places; a same-book copy holding it is merged. PDF annotation
    /// read failures are only logged. `have_now` is never touched.
    pub async fn relocate_copy_file(&self, copy_id: i64, path: &Path) -> Result<Copy> {
        self.refuse_removed_copy(copy_id).await?;
        let copy = self
            .storage
            .get_copy(copy_id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("copy id {copy_id}")))?;
        existing_file(path)?;
        let at = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let reference = at.display().to_string();
        let sha256 = files::sha256_of(&at)?;
        let taken = || {
            EngineError::InvalidInput(format!(
                "{} is already a copy of another book",
                at.display()
            ))
        };
        if let Some(c) = self
            .storage
            .copy_for_place(PlaceKind::Path, &reference)
            .await?
            && c.book_id != copy.book_id
        {
            return Err(taken());
        }
        if let Some(c) = self.storage.copy_for_hash(&sha256).await?
            && c.book_id != copy.book_id
        {
            return Err(taken());
        }
        if let Some(f) = self.storage.book_file(&sha256).await?
            && f.book_id != copy.book_id
        {
            return Err(taken());
        }
        let stale: Vec<String> = copy
            .places
            .iter()
            .filter(|p| p.kind == PlaceKind::Path && p.reference != reference)
            .filter(|p| p.missing_since.is_some() || !Path::new(&p.reference).is_file())
            .map(|p| p.reference.clone())
            .collect();
        let mut place = NewPlace::new(PlaceKind::Path, reference.clone());
        place.last_hash = Some(sha256);
        place.last_mtime = files::mtime_of(&at);
        if let PlaceAttach::OtherBook { .. } = self
            .storage
            .relocate_path_place(copy_id, &place, &stale)
            .await?
        {
            return Err(taken());
        }
        tracing::debug!(copy_id, removed = stale.len(), "a copy's file was found");
        if let Ok(md5) = partial_md5::partial_md5(&at) {
            self.storage
                .link_device_book(&md5, copy.book_id, storage::LinkedBy::Auto)
                .await?;
        }
        if files::format_of(&at) == "pdf" {
            let reads = pdf_helper::Operation::batch();
            match preview::import_pdf_annotations(
                &self.storage,
                copy.book_id,
                Some(copy_id),
                &at,
                &reads,
            )
            .await
            {
                Ok(summary) => {
                    for d in &summary.diagnostics {
                        tracing::warn!(diagnostic = %d, "a found pdf's annotations were not all read");
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, path = %at.display(), "a found pdf's annotations could not be stored");
                }
            }
        }
        self.storage
            .get_copy(copy_id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("copy id {copy_id}")))
    }

    /// See [`Storage::merge_copies`]; returns the copy that remains.
    pub async fn merge_copies(&self, keep: i64, other: i64) -> Result<i64> {
        self.refuse_removed_copy(keep).await?;
        self.storage.merge_copies(keep, other).await
    }

    /// See [`Storage::merge_readings`]; returns the reading that remains.
    pub async fn merge_readings(&self, keep: i64, other: i64) -> Result<i64> {
        self.refuse_removed_reading(keep).await?;
        self.storage.merge_readings(keep, other).await
    }

    /// Rows that may be one thing recorded twice and that nothing merges on its own, as when two
    /// devices that both held a library join one synced library: copies of one book of the same
    /// form and tenure; readings of one book finished on one day, or put down having begun on one
    /// day; books without an ISBN under one filing title and author, or one Open Library or Google
    /// Books id. Read from the library each time; nothing is stored or counted.
    /// [`Engine::merge_copies`], [`Engine::merge_readings`] and [`Engine::merge_books`] resolve
    /// them, and [`Engine::mark_not_duplicates`] keeps a group that really is two things out.
    pub async fn possible_duplicates(&self) -> Result<PossibleDuplicates> {
        self.storage.possible_duplicates().await
    }

    /// Marks every two of `ids`, copies, readings or books, as two things rather than one
    /// recorded twice (copies and readings of one book). The mark syncs; a group every two of
    /// whose rows are marked is left out of [`Engine::possible_duplicates`] on every device until
    /// another row joins it, and then listed again whole.
    pub async fn mark_not_duplicates(&self, kind: DuplicateKind, ids: &[i64]) -> Result<()> {
        self.storage.mark_not_duplicates(kind, ids).await
    }

    /// Takes back the marks between every two of `ids`; whether there were any.
    pub async fn unmark_not_duplicates(&self, kind: DuplicateKind, ids: &[i64]) -> Result<bool> {
        self.storage.unmark_not_duplicates(kind, ids).await
    }

    /// The groups [`Engine::possible_duplicates`] leaves out because every two of their rows are
    /// marked as not duplicates.
    pub async fn marked_not_duplicates(&self) -> Result<PossibleDuplicates> {
        self.storage.marked_not_duplicates().await
    }

    pub async fn refresh_place(
        &self,
        kind: PlaceKind,
        reference: &str,
        last_hash: Option<&str>,
        last_mtime: Option<i64>,
    ) -> Result<bool> {
        self.storage
            .refresh_place(kind, reference, last_hash, last_mtime)
            .await
    }

    /// Marks a place missing, keeping the earliest instant; the copy is unchanged.
    pub async fn mark_place_missing(
        &self,
        kind: PlaceKind,
        reference: &str,
        since: i64,
    ) -> Result<bool> {
        self.storage
            .mark_place_missing(kind, reference, since)
            .await
    }

    pub async fn unmiss_place(&self, kind: PlaceKind, reference: &str) -> Result<bool> {
        self.storage.unmiss_place(kind, reference).await
    }

    pub async fn in_library(&self, book_id: i64) -> Result<bool> {
        self.storage.in_library(book_id).await
    }

    /// Whether the book has any reading, event, highlight, note or flashcard; a list or metadata edit
    /// does not count.
    pub async fn touched(&self, book_id: i64) -> Result<bool> {
        self.storage.touched(book_id).await
    }

    pub async fn read_without_copy(&self, book_id: i64) -> Result<bool> {
        self.storage.read_without_copy(book_id).await
    }

    pub async fn library_copies(&self) -> Result<LibraryCopies> {
        self.storage.library_copies().await
    }

    pub async fn book_standing(&self, book_id: i64) -> Result<BookStanding> {
        self.storage.book_standing(book_id).await
    }

    // The importers below re-check a named file (exists, is a file, right kind) so a bad path is
    // `NotFound`/`InvalidInput`, not a diagnostic about a file nobody meant.

    pub fn with_apple_books_root(mut self, root: Option<PathBuf>) -> Self {
        self.apple_books_root = root;
        self
    }

    /// Re-reads every PDF this book has as a `path` place, through [`preview::rescan_path_place`].
    /// mtime-gated by the place's `last_mtime`, which adding the file also records; a gone file marks
    /// its place missing.
    pub async fn import_preview_annotations(&self, book_id: i64) -> Result<PreviewBookImport> {
        if self.storage.get_book(book_id).await?.is_none() {
            return Err(EngineError::NotFound(format!("book id {book_id}")));
        }
        let _turn = self.preview_turn.lock().await;
        let mut out = PreviewBookImport::default();
        let reads = pdf_helper::Operation::interactive();
        for copy in self.storage.copies_for_book(book_id).await? {
            for place in &copy.places {
                if place.kind != PlaceKind::Path
                    || files::format_of(Path::new(&place.reference)) != "pdf"
                {
                    continue;
                }
                let rescan =
                    preview::rescan_path_place(&self.storage, copy.id, &place.reference, &reads)
                        .await?;
                add_counts(&mut out.totals, &rescan.summary);
                out.places.push(PreviewPlaceRescan {
                    copy_id: copy.id,
                    path: PathBuf::from(&place.reference),
                    outcome: rescan.outcome,
                    summary: rescan.summary,
                });
            }
        }
        let added = out.totals.inserted + out.totals.updated > 0;
        if let Some(said) = self.pulled_into(book_id, added, false).await? {
            out.totals.diagnostics.push(said);
        }
        Ok(out)
    }

    /// [`Engine::import_preview_annotations`] for every book in the library at once, over the PDF
    /// `path` places of copies that have not ended. One rescan at a time: a second call waits for
    /// the first and then finds its places unchanged. A place that cannot be read is left out of
    /// `places` and becomes a `PdfUnreadable` diagnostic in `totals`; only a database error ends
    /// the call.
    pub async fn rescan_preview_files(&self) -> Result<PreviewBookImport> {
        let _turn = self.preview_turn.lock().await;
        let mut out = PreviewBookImport::default();
        let reads = pdf_helper::Operation::batch();
        let mut added_to: Vec<i64> = Vec::new();
        for (book_id, place) in self.storage.live_path_places().await? {
            let path = PathBuf::from(&place.reference);
            if files::format_of(&path) != "pdf" {
                continue;
            }
            let rescan = match preview::rescan_place(&self.storage, book_id, &place, &reads).await {
                Ok(r) => r,
                Err(e @ (EngineError::Db(_) | EngineError::Migrate(_))) => return Err(e),
                Err(e) => {
                    out.totals.diagnostics.push(Diagnostic::pdf_unreadable(
                        path,
                        ErrorClass::from(&e),
                        e.to_string(),
                    ));
                    continue;
                }
            };
            add_counts(&mut out.totals, &rescan.summary);
            if rescan.summary.inserted + rescan.summary.updated > 0
                && added_to.last() != Some(&book_id)
            {
                added_to.push(book_id);
            }
            out.places.push(PreviewPlaceRescan {
                copy_id: place.copy_id,
                path,
                outcome: rescan.outcome,
                summary: rescan.summary,
            });
        }
        for book_id in added_to {
            if let Some(said) = self.pulled_into(book_id, true, false).await? {
                out.totals.diagnostics.push(said);
            }
        }
        Ok(out)
    }

    /// Makes the PDF a `path` place of a copy of `book_id` as [`Engine::add_file_to_book`] does, then
    /// imports its annotations regardless of mtime. `NotFound` if absent; `InvalidInput` if not a
    /// `.pdf` or if its bytes or place belong to another book's copy. An unparseable PDF is `Ok` with a
    /// diagnostic.
    pub async fn import_preview_file(
        &self,
        book_id: i64,
        path: &Path,
    ) -> Result<HighlightImportSummary> {
        named_file(path, &["pdf"], "a PDF")?;
        if self.storage.get_book(book_id).await?.is_none() {
            return Err(EngineError::NotFound(format!("book id {book_id}")));
        }
        let reads = pdf_helper::Operation::interactive();
        let report =
            files::attach_leaving_annotations(&self.storage, book_id, path, &reads).await?;
        if report.book_id != Some(book_id) {
            return Err(EngineError::InvalidInput(format!(
                "{} is already a copy of another book",
                path.display()
            )));
        }
        let at = report
            .stored_path
            .unwrap_or_else(|| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()));
        let copy = self
            .storage
            .copy_for_place(PlaceKind::Path, &at.display().to_string())
            .await?
            .filter(|c| c.book_id == book_id)
            .ok_or_else(|| {
                EngineError::Other(format!("{} was added but holds no copy", at.display()))
            })?;
        let mut summary =
            preview::import_pdf_annotations(&self.storage, book_id, Some(copy.id), &at, &reads)
                .await?;
        let added = summary.inserted + summary.updated > 0;
        if let Some(said) = self.pulled_into(book_id, added, false).await? {
            summary.diagnostics.push(said);
        }
        Ok(summary)
    }

    /// Imports Apple Books from the configured root. No such place gives a report with an
    /// `AppleBooksAbsent` diagnostic, never an error.
    pub async fn import_apple_books(&self, dry_run: bool) -> Result<AppleBooksReport> {
        match &self.apple_books_root {
            Some(root) => self.import_apple_books_from(root, dry_run).await,
            None => Ok(AppleBooksReport {
                dry_run,
                diagnostics: vec![Diagnostic::apple_books_absent(PathBuf::new())],
                ..Default::default()
            }),
        }
    }

    pub async fn import_apple_books_from(
        &self,
        root: &Path,
        dry_run: bool,
    ) -> Result<AppleBooksReport> {
        let mut report = apple_books::import_apple_books(&self.storage, root, dry_run).await?;
        for book in &report.books {
            let (apple_books::AssetOutcome::Matched { book_id, .. }
            | apple_books::AssetOutcome::Created { book_id }) = book.outcome
            else {
                continue;
            };
            let added = book.summary.inserted + book.summary.updated > 0;
            if let Some(said) = self.pulled_into(book_id, added, dry_run).await? {
                report.diagnostics.push(said);
            }
        }
        Ok(report)
    }

    pub async fn link_apple_books_asset(&self, asset_id: &str, book_id: i64) -> Result<i64> {
        apple_books::link_apple_books_asset(&self.storage, asset_id, book_id).await
    }

    /// Whether an import of highlights into this library is waiting for another import or for
    /// the database to be free; it goes on once it is.
    pub fn import_waiting(&self) -> bool {
        self.storage.import_waiting()
    }

    pub fn find_kindle_clippings(&self) -> Vec<PathBuf> {
        device::kindle_clippings_on(&mount_roots())
    }

    pub async fn import_kindle_clippings(
        &self,
        path: &Path,
        dry_run: bool,
    ) -> Result<kindle_clippings::KindleClippingsReport> {
        named_file(path, &["txt"], "a Kindle clippings file")?;
        let mut report =
            kindle_clippings::import_kindle_clippings(&self.storage, path, dry_run).await?;
        self.kindle_pulled(&mut report).await?;
        Ok(report)
    }

    pub async fn import_mounted_kindle_clippings(
        &self,
        dry_run: bool,
    ) -> Result<Vec<(PathBuf, kindle_clippings::KindleClippingsReport)>> {
        let mut out = Vec::new();
        for path in self.find_kindle_clippings() {
            let mut report =
                kindle_clippings::import_kindle_clippings(&self.storage, &path, dry_run).await?;
            self.kindle_pulled(&mut report).await?;
            out.push((path, report));
        }
        Ok(out)
    }

    pub async fn attach_kindle_title(
        &self,
        path: &Path,
        title_line: &str,
        book_id: i64,
        dry_run: bool,
    ) -> Result<kindle_clippings::KindleClippingsReport> {
        named_file(path, &["txt"], "a Kindle clippings file")?;
        let mut report = kindle_clippings::import_kindle_clippings_into(
            &self.storage,
            path,
            title_line,
            book_id,
            dry_run,
        )
        .await?;
        self.kindle_pulled(&mut report).await?;
        Ok(report)
    }

    pub async fn import_kindle_notebook(
        &self,
        path: &Path,
        book_id: Option<i64>,
        dry_run: bool,
    ) -> Result<kindle_notebook::KindleNotebookReport> {
        named_file(path, &["html", "htm"], "a Kindle notebook export")?;
        let mut report =
            kindle_notebook::import_kindle_notebook(&self.storage, path, book_id, dry_run).await?;
        if let Some(id) = report.book_id {
            let added = report.summary.inserted + report.summary.updated > 0;
            if let Some(said) = self.pulled_into(id, added, dry_run).await? {
                report.summary.diagnostics.push(said);
            }
        }
        Ok(report)
    }
}

/// The instant a read finished on a named UTC day (`None` is now): noon, clamped to the read's
/// start and to `now`. A day before the read began, or more than one past UTC today, is refused.
pub fn finish_instant(day_start: Option<i64>, now: i64, started_at: Option<i64>) -> Result<i64> {
    const DAY: i64 = 86_400;
    let Some(start) = day_start else {
        return Ok(match started_at {
            Some(s) if s > now => s,
            _ => now,
        });
    };
    if start > now + DAY {
        return Err(EngineError::InvalidInput(
            "that day has not happened yet".to_string(),
        ));
    }
    if let Some(s) = started_at
        && start + DAY <= s
    {
        return Err(EngineError::InvalidInput(
            "that day is before this read began".to_string(),
        ));
    }
    let noon = (start + DAY / 2).min(now);
    Ok(match started_at {
        Some(s) => noon.max(s),
        None => noon,
    })
}

#[cfg(test)]
mod finish_instant_tests {
    use super::*;

    const DAY: i64 = 86_400;
    const TODAY: i64 = 1_794_355_200;

    #[test]
    fn no_day_is_now() {
        assert_eq!(
            finish_instant(None, TODAY + 100, Some(TODAY - DAY)).unwrap(),
            TODAY + 100
        );
    }

    #[test]
    fn a_past_day_finishes_at_its_noon() {
        let at =
            finish_instant(Some(TODAY - 3 * DAY), TODAY + 100, Some(TODAY - 30 * DAY)).unwrap();
        assert_eq!(at, TODAY - 3 * DAY + DAY / 2);
    }

    #[test]
    fn today_before_noon_is_now_not_a_noon_still_to_come() {
        let now = TODAY + 3_600;
        assert_eq!(finish_instant(Some(TODAY), now, None).unwrap(), now);
    }

    #[test]
    fn tomorrow_is_now_and_the_day_after_is_refused() {
        let now = TODAY + 3_600;
        assert_eq!(finish_instant(Some(TODAY + DAY), now, None).unwrap(), now);
        assert!(matches!(
            finish_instant(Some(TODAY + 2 * DAY), now, None),
            Err(EngineError::InvalidInput(_))
        ));
    }

    #[test]
    fn the_day_it_began_finishes_no_earlier_than_it_began() {
        let began = TODAY - 2 * DAY + 20 * 3_600;
        let at = finish_instant(Some(TODAY - 2 * DAY), TODAY, Some(began)).unwrap();
        assert_eq!(at, began);
    }

    #[test]
    fn a_day_before_the_read_began_is_refused() {
        let began = TODAY - 2 * DAY + 3_600;
        assert!(matches!(
            finish_instant(Some(TODAY - 3 * DAY), TODAY, Some(began)),
            Err(EngineError::InvalidInput(_))
        ));
    }

    mod props {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn an_accepted_instant_is_inside_the_window(
                day in -60i64..3,
                began in proptest::option::of(-90 * DAY..DAY),
                now_off in 0i64..DAY,
            ) {
                let now = TODAY + now_off;
                let start = TODAY + day * DAY;
                let s = began.map(|b| TODAY + b);
                if let Ok(at) = finish_instant(Some(start), now, s) {
                    if let Some(s) = s { prop_assert!(at >= s); }
                    if s.is_none_or(|s| s <= now) { prop_assert!(at <= now); }
                }
            }
        }
    }
}

/// Removes a cover file and its thumbnail, once no book uses it.
pub(crate) fn drop_cover_file(cover: &str) {
    let cover = PathBuf::from(cover);
    std::fs::remove_file(images::thumb_path_of(&cover)).ok();
    std::fs::remove_file(cover).ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Uses `install_plugin_at` so the clock differs between calls; two public calls in one second
    /// agree by accident.
    #[tokio::test]
    async fn reinstalling_the_plugin_keeps_the_pairing_it_already_had() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::open(EngineConfig::in_memory(tmp.path()))
            .await
            .unwrap();

        let mount = tempfile::tempdir().unwrap();
        device::install_fake_reader(mount.path());

        let first = engine
            .install_plugin_at(mount.path(), 1_700_000_000)
            .await
            .unwrap();
        assert_eq!(first.upgraded_from, None);
        let pairing = first.plugin_dir.join("pairing.lua");
        let before = std::fs::read_to_string(&pairing).unwrap();
        assert!(before.contains("paired_at = 1700000000"));

        let again = engine
            .install_plugin_at(mount.path(), 1_700_086_400)
            .await
            .unwrap();
        assert_eq!(again.device_id, first.device_id, "the id is not re-minted");
        assert!(again.upgraded_from.is_some(), "it landed on our own plugin");

        let after = std::fs::read_to_string(&pairing).unwrap();
        assert_eq!(
            before, after,
            "the token and paired_at both survive a reinstall"
        );

        let devices = engine.paired_devices().await.unwrap();
        let device = devices
            .iter()
            .find(|d| d.device_id == first.device_id)
            .expect("paired");
        assert_eq!(
            device.installed_at, 1_700_000_000,
            "pairing.lua and paired_devices.installed_at must not drift"
        );
    }

    async fn engine_at(tmp: &std::path::Path) -> Engine {
        Engine::open(EngineConfig::in_memory(tmp)).await.unwrap()
    }

    #[tokio::test]
    async fn looking_at_a_paired_reader_records_that_we_saw_it() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = engine_at(tmp.path()).await;

        let mount = tempfile::tempdir().unwrap();
        device::install_fake_reader(mount.path());
        engine
            .install_plugin_at(mount.path(), 1_700_000_000)
            .await
            .unwrap();

        let id = engine.paired_devices().await.unwrap()[0].device_id.clone();
        sqlx::query("UPDATE paired_devices SET last_seen_at = NULL, last_mount_path = NULL")
            .execute(engine.storage().pool())
            .await
            .unwrap();

        let status = engine.plugin_status(mount.path()).await.unwrap();
        assert!(status.paired);

        let d = &engine.paired_devices().await.unwrap()[0];
        assert!(d.last_seen_at.is_some(), "seeing a reader is an event");
        assert_eq!(d.last_mount_path.as_deref(), mount.path().to_str());
        assert_eq!(
            d.installed_at, 1_700_000_000,
            "and the pairing did not move"
        );
        assert_eq!(
            d.last_synced_at, None,
            "looking at a reader is not syncing with it"
        );
        assert_eq!(d.device_id, id);
    }

    /// `device_id` is `None` for another install's pairing: it means which computer we are, and none
    /// is.
    #[tokio::test]
    async fn a_reader_paired_with_another_copy_of_bookmole_creates_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = engine_at(tmp.path()).await;

        let mount = tempfile::tempdir().unwrap();
        device::install_fake_reader(mount.path());
        engine.install_plugin(mount.path()).await.unwrap();
        let id = engine.paired_devices().await.unwrap()[0].device_id.clone();
        assert!(engine.forget_device(&id).await.unwrap());
        assert!(!engine.forget_device(&id).await.unwrap());

        let status = engine.plugin_status(mount.path()).await.unwrap();
        assert!(status.installed, "the plugin is still on the reader");
        assert_eq!(
            status.device_id, None,
            "no pairing on this reader is ours any more"
        );
        assert!(!status.paired, "and we no longer know it");
        assert_eq!(
            status
                .pairings
                .iter()
                .map(|p| p.device_id.as_str())
                .collect::<Vec<_>>(),
            vec![id.as_str()],
            "the reader still names the computer it was paired with"
        );
        assert!(engine.paired_devices().await.unwrap().is_empty());

        // Reinstalling appends a fresh identity; the old entry stays, as another computer's.
        engine.install_plugin(mount.path()).await.unwrap();
        let after = engine.plugin_status(mount.path()).await.unwrap();
        assert_eq!(after.pairings.len(), 2);
        assert!(after.paired);
        assert_ne!(after.device_id.as_deref(), Some(id.as_str()));
        assert_eq!(after.pairings[0].device_id, id, "and it kept the first");
    }

    #[tokio::test]
    async fn syncing_a_mount_stamps_the_reader_it_turned_out_to_be() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = engine_at(tmp.path()).await;

        let mount = tempfile::tempdir().unwrap();
        device::install_fake_reader(mount.path());
        engine.install_plugin(mount.path()).await.unwrap();
        let id = engine.paired_devices().await.unwrap()[0].device_id.clone();

        let sync = engine.sync_mount(mount.path()).await.unwrap();
        assert_eq!(sync.device_id.as_deref(), Some(id.as_str()));
        assert_eq!(sync.found, 0);
        assert_eq!(sync.synced, 0);
        assert!(sync.reports.is_empty());

        assert!(
            engine.paired_devices().await.unwrap()[0]
                .last_synced_at
                .is_some()
        );
    }

    #[tokio::test]
    async fn syncing_an_unpaired_tree_is_ordinary() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = engine_at(tmp.path()).await;

        let tree = tempfile::tempdir().unwrap();
        let sync = engine.sync_mount(tree.path()).await.unwrap();
        assert_eq!(sync.device_id, None, "there is no reader here to stamp");
        assert_eq!(sync.found, 0);
        assert!(engine.paired_devices().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn renaming_a_reader_survives_the_next_install() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = engine_at(tmp.path()).await;

        let mount = tempfile::tempdir().unwrap();
        device::install_fake_reader(mount.path());
        engine
            .install_plugin_at(mount.path(), 1_700_000_000)
            .await
            .unwrap();
        let id = engine.paired_devices().await.unwrap()[0].device_id.clone();

        assert!(
            engine
                .rename_device(&id, "  the bedside Kobo  ")
                .await
                .unwrap()
        );
        engine
            .install_plugin_at(mount.path(), 1_700_086_400)
            .await
            .unwrap();

        assert_eq!(
            engine.paired_devices().await.unwrap()[0].label.as_deref(),
            Some("the bedside Kobo"),
            "the mount's directory name is a default, never an override"
        );
        assert!(!engine.rename_device("nobody", "x").await.unwrap());
    }

    #[tokio::test]
    async fn shelf_of_matches_on_either_isbn_and_claims_nothing_without_one() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::open(EngineConfig::in_memory(tmp.path()))
            .await
            .unwrap();

        let kept = engine
            .save_book(&Book {
                title: Some("The Long Country".into()),
                isbn_13: Some("9781447268963".into()),
                isbn_10: Some("1447268962".into()),
                ..Book::default()
            })
            .await
            .unwrap();
        let id = kept.id.unwrap();

        let by_13 = Book {
            isbn_13: Some("9781447268963".into()),
            ..Book::default()
        };
        assert_eq!(engine.shelf_of(&by_13).await.unwrap(), Some(id));

        let by_10 = Book {
            isbn_10: Some("1447268962".into()),
            ..Book::default()
        };
        assert_eq!(engine.shelf_of(&by_10).await.unwrap(), Some(id));

        let same_title_no_isbn = Book {
            title: Some("The Long Country".into()),
            ..Book::default()
        };
        assert_eq!(engine.shelf_of(&same_title_no_isbn).await.unwrap(), None);

        let other = Book {
            isbn_13: Some("9780061054884".into()),
            ..Book::default()
        };
        assert_eq!(engine.shelf_of(&other).await.unwrap(), None);
    }

    #[tokio::test]
    async fn opening_a_library_points_its_covers_into_its_own_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let config = || {
            let mut c = EngineConfig::in_memory(tmp.path());
            c.db_url = format!("sqlite://{}", tmp.path().join("app.db").display());
            c
        };
        let images = config().images_dir;
        let (relative, moved, gone) = {
            let engine = Engine::open(config()).await.unwrap();
            let mut ids = Vec::new();
            for title in ["Relative", "Moved", "Gone"] {
                let b = engine
                    .save_book(&Book {
                        title: Some(title.into()),
                        ..Book::default()
                    })
                    .await
                    .unwrap();
                ids.push(b.id.unwrap());
            }
            let s = engine.storage();
            s.reroot_cover(ids[0], Some("./database/images/a.jpg"), None)
                .await
                .unwrap();
            s.reroot_cover(
                ids[1],
                Some("/old/library/database/images/b.jpg"),
                Some("/old/library/database/images/b.thumb.jpg"),
            )
            .await
            .unwrap();
            s.reroot_cover(ids[2], Some("/old/library/database/images/c.jpg"), None)
                .await
                .unwrap();
            (ids[0], ids[1], ids[2])
        };
        for name in ["a.jpg", "b.jpg", "b.thumb.jpg"] {
            std::fs::write(images.join(name), b"x").unwrap();
        }

        let engine = Engine::open(config()).await.unwrap();
        let here = |n: &str| Some(images.join(n).display().to_string());
        let a = engine.get_book(relative).await.unwrap().unwrap();
        assert_eq!(a.cover_path, here("a.jpg"));
        let b = engine.get_book(moved).await.unwrap().unwrap();
        assert_eq!(b.cover_path, here("b.jpg"));
        assert_eq!(b.cover_thumb_path, here("b.thumb.jpg"));
        let c = engine.get_book(gone).await.unwrap().unwrap();
        assert_eq!(
            c.cover_path.as_deref(),
            Some("/old/library/database/images/c.jpg")
        );
    }

    #[tokio::test]
    async fn providers_are_built_from_the_defaults_the_reader_s_choices_and_the_key() {
        use providers::ProviderAvailability as A;
        let tmp = tempfile::tempdir().unwrap();
        let mut config = EngineConfig::in_memory(tmp.path());
        config.db_url = format!("sqlite://{}", tmp.path().join("app.db").display());
        let engine = Engine::open(config.clone()).await.unwrap();
        let ids = |e: &Engine| e.providers().iter().map(|p| p.id()).collect::<Vec<_>>();
        assert_eq!(
            ids(&engine),
            vec![ProviderId::OpenLibrary],
            "no key, no Google"
        );
        assert_eq!(
            engine.search_providers(),
            vec![
                (ProviderId::OpenLibrary, A::Ready),
                (ProviderId::GoogleBooks, A::NoKey),
                (ProviderId::Crossref, A::Ready),
                (ProviderId::Arxiv, A::Ready),
                (ProviderId::OpenAlex, A::Ready),
            ]
        );
        assert_eq!(
            engine
                .item_providers()
                .iter()
                .map(|p| p.id())
                .collect::<Vec<_>>(),
            vec![
                ProviderId::Crossref,
                ProviderId::Arxiv,
                ProviderId::OpenAlex
            ],
            "built, and kept apart from what a search asks"
        );
        engine.set_google_api_key(Some("k".into()));
        assert_eq!(
            ids(&engine),
            vec![ProviderId::OpenLibrary, ProviderId::GoogleBooks]
        );
        engine
            .set_search_provider_enabled(ProviderId::OpenLibrary, false)
            .await
            .unwrap();
        assert_eq!(ids(&engine), vec![ProviderId::GoogleBooks]);
        engine
            .set_search_provider_enabled(ProviderId::GoogleBooks, false)
            .await
            .unwrap();
        assert!(ids(&engine).is_empty());
        assert_eq!(
            engine.search_providers(),
            vec![
                (ProviderId::OpenLibrary, A::Off),
                (ProviderId::GoogleBooks, A::Off),
                (ProviderId::Crossref, A::Ready),
                (ProviderId::Arxiv, A::Ready),
                (ProviderId::OpenAlex, A::Ready),
            ]
        );
        drop(engine);

        let engine = Engine::open(config).await.unwrap();
        assert!(ids(&engine).is_empty());
        engine
            .set_search_provider_enabled(ProviderId::OpenLibrary, true)
            .await
            .unwrap();
        assert_eq!(ids(&engine), vec![ProviderId::OpenLibrary]);
    }

    #[tokio::test]
    async fn a_search_session_through_the_facade() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = engine_at(tmp.path()).await;
        engine
            .set_search_provider_enabled(ProviderId::OpenLibrary, false)
            .await
            .unwrap();
        let first = engine
            .start_search("dune", SearchScope::Everything, 500)
            .await
            .unwrap();
        assert!(first.done && first.works.is_empty() && !first.offline);
        assert_eq!(
            first
                .providers
                .iter()
                .map(|p| p.state.clone())
                .collect::<Vec<_>>(),
            vec![ProviderState::Off, ProviderState::NoKey]
        );
        let again = engine
            .poll_search(
                &first.session,
                first.revision,
                std::time::Duration::from_secs(60),
            )
            .await
            .unwrap();
        assert_eq!(
            again.revision, first.revision,
            "a finished search answers at once"
        );
        assert!(engine.end_search(&first.session));
        assert!(!engine.end_search(&first.session));
        assert!(matches!(
            engine
                .poll_search(&first.session, 0, std::time::Duration::ZERO)
                .await,
            Err(EngineError::NotFound(_))
        ));
        assert!(!engine.search_cache_status().await.unwrap().anything_kept);
        engine.forget_searches(true).await.unwrap();
    }

    /// Fails the test if anything asks it anything; guards paths that must not leave the machine.
    struct Untouchable;

    #[async_trait::async_trait]
    impl MetadataProvider for Untouchable {
        fn id(&self) -> ProviderId {
            ProviderId::OpenLibrary
        }
        async fn search(&self, _: &SearchRequest) -> Result<Vec<providers::ProviderBook>> {
            panic!("the Library's search asked a provider")
        }
        async fn by_isbn(&self, _: &str) -> Result<Option<providers::ProviderBook>> {
            panic!("the Library's search asked a provider")
        }
    }

    /// A saved book's kind is the reader's and never the providers': the kind it shows writes
    /// nothing, and another, as from a copy held since the reader gave the kind back, is the
    /// reader's say, which giving back once more takes away.
    #[tokio::test]
    async fn a_saved_books_kind_never_reaches_the_providers() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = engine_at(tmp.path()).await;
        let said = async |id: i64| -> i64 {
            sqlx::query_scalar("SELECT count(*) FROM item_reader_values WHERE book_id = ?")
                .bind(id)
                .fetch_one(engine.storage.pool())
                .await
                .unwrap()
        };
        let id = engine
            .save_book(&Book {
                title: Some("Middlemarch".into()),
                ..Book::default()
            })
            .await
            .unwrap()
            .id
            .unwrap();
        engine
            .storage
            .enrich_book(
                id,
                &Book {
                    kind: Some("book".into()),
                    ..Book::default()
                },
                Some(Source::OpenLibrary),
            )
            .await
            .unwrap();
        let shown = engine.get_book(id).await.unwrap().unwrap();
        let saved = engine.save_book(&shown).await.unwrap();
        assert_eq!(
            (saved.kind.as_deref(), saved.shown_kind(), said(id).await),
            (Some("book"), Some("book"), 0)
        );

        let set = engine
            .set_book_fields(
                id,
                &Book {
                    kind: Some("essay".into()),
                    ..Book::default()
                },
            )
            .await
            .unwrap();
        let stale = Book {
            reader_kind: None,
            kind: set.shown_kind().map(str::to_string),
            ..set
        };
        engine.reset_item_kind(id).await.unwrap();
        let saved = engine.save_book(&stale).await.unwrap();
        assert_eq!(
            (saved.kind.as_deref(), saved.shown_kind()),
            (Some("book"), Some("essay"))
        );
        let back = engine.reset_item_kind(id).await.unwrap();
        assert_eq!(back.shown_kind(), Some("book"));

        let new = engine
            .save_book(&Book {
                title: Some("Romola".into()),
                kind: Some("Paper".into()),
                ..Book::default()
            })
            .await
            .unwrap();
        assert_eq!(
            (new.kind.as_deref(), new.shown_kind()),
            (None, Some("paper"))
        );
    }

    #[tokio::test]
    async fn the_library_search_is_local_and_in_the_library_only() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = engine_at(tmp.path()).await;
        *write(&engine.providers) = Arc::new(vec![Box::new(Untouchable)]);
        let save = |title: &str| Book {
            title: Some(title.into()),
            authors: vec!["Ursula K. Le Guin".into()],
            ..Book::default()
        };
        let kept = engine.save_book(&save("The Dispossessed")).await.unwrap();
        let listed = engine
            .save_book(&save("The Left Hand of Darkness"))
            .await
            .unwrap();
        let kept = kept.id.unwrap();
        sqlx::query(
            "INSERT INTO copies (book_id, tenure, learned_from, created_at, updated_at)
             VALUES (?, 'own', 'user', 0, 0)",
        )
        .bind(kept)
        .execute(engine.storage.pool())
        .await
        .unwrap();

        let ids = |m: Vec<BookMatch>| m.into_iter().map(|m| m.book_id).collect::<Vec<_>>();
        assert_eq!(
            ids(engine.search_library("possess", 20).await.unwrap()),
            vec![kept]
        );
        assert_eq!(
            ids(engine.search_library("dispossesed", 20).await.unwrap()),
            vec![kept]
        );
        assert_eq!(
            ids(engine.search_library("le guin", 20).await.unwrap()),
            vec![kept],
            "a book with no copy is not on the shelf"
        );
        assert!(listed.id.is_some());
        assert!(engine.search_library("", 20).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn suggestions_are_local_and_never_ask_a_provider() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = engine_at(tmp.path()).await;
        *write(&engine.providers) = Arc::new(vec![Box::new(Untouchable)]);
        *write(&engine.wellknown) = WellKnownCell::new(search::wellknown::Loader::Works(Arc::new(
            search::wellknown::fixture::works(),
        )));
        let mine = engine
            .save_book(&Book {
                title: Some("Dune Road".into()),
                authors: vec!["A. Neighbour".into()],
                ..Book::default()
            })
            .await
            .unwrap();
        let got = engine.suggest_works("dune", 5).await.unwrap();
        assert!(got.warnings.is_empty());
        let titles: Vec<&str> = got.suggestions.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, vec!["Dune Road", "Dune", "Dune Messiah"]);
        assert_eq!(
            got.suggestions[0].source,
            SuggestionSource::Library {
                book_id: mine.id.unwrap()
            }
        );
        assert_eq!(got.suggestions[1].query, "Dune by Frank Herbert");
        assert!(matches!(
            &got.suggestions[1].source,
            SuggestionSource::WellKnown { wikidata, .. } if wikidata == "Q190192"
        ));
        assert!(
            engine
                .suggest_works("  ", 5)
                .await
                .unwrap()
                .suggestions
                .is_empty()
        );

        *write(&engine.wellknown) = WellKnownCell::new(search::wellknown::Loader::None);
        let got = engine.suggest_works("dune", 5).await.unwrap();
        assert_eq!(got.suggestions.len(), 1);
        assert!(got.warnings.is_empty());
    }

    #[test]
    fn the_offline_index_lives_beside_the_database() {
        use search::wellknown::Loader;
        assert!(matches!(wellknown_loader("sqlite::memory:"), Loader::None));
        match wellknown_loader("sqlite:///data/database/app.db") {
            Loader::Embedded { dir } => assert_eq!(dir, PathBuf::from("/data/database")),
            other => panic!("{other:?}"),
        }
        match wellknown_loader("sqlite://./database/app.db?mode=rwc") {
            Loader::Embedded { dir } => assert_eq!(dir, PathBuf::from("./database")),
            other => panic!("{other:?}"),
        }
    }

    async fn sql(engine: &Engine, statement: &str) {
        sqlx::query(statement)
            .execute(engine.storage.pool())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_body_update_the_index_refuses_leaves_the_index_whole() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = engine_at(tmp.path()).await;
        let created = engine
            .create_note(NewNoteInput {
                body: "Plain.".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let note = engine.get_note(created.id).await.unwrap().unwrap();

        sql(
            &engine,
            "CREATE TRIGGER refuse_links BEFORE INSERT ON note_links
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
        )
        .await;
        let edited = "Now about [[Vocation]].";
        assert!(engine.update_note_body(&note, edited).await.is_err());
        let indexed = engine.storage.indexed_body(note.id).await.unwrap();
        let links = engine.storage.note_links(note.id).await.unwrap();
        assert_eq!(
            (indexed.as_deref().map(str::trim_end), links.len()),
            (Some("Plain."), 0),
            "body and edges are indexed together or not at all"
        );

        sql(&engine, "DROP TRIGGER refuse_links").await;
        engine.update_note_body(&note, edited).await.unwrap();
        assert_eq!(
            engine
                .storage
                .indexed_body(note.id)
                .await
                .unwrap()
                .as_deref(),
            Some(edited)
        );
        assert_eq!(engine.storage.note_links(note.id).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_delete_the_database_refuses_can_be_retried() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = engine_at(tmp.path()).await;
        let created = engine
            .create_note(NewNoteInput {
                body: "Brief.".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let note = engine.get_note(created.id).await.unwrap().unwrap();

        sql(
            &engine,
            "CREATE TRIGGER refuse_delete BEFORE DELETE ON notes
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
        )
        .await;
        assert!(engine.delete_note(&note).await.is_err());
        assert!(!created.file.exists());
        assert!(engine.get_note(note.id).await.unwrap().is_some());

        sql(&engine, "DROP TRIGGER refuse_delete").await;
        engine.delete_note(&note).await.unwrap();
        assert!(engine.get_note(note.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_created_book_whose_copy_is_refused_is_kept_on_retry() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = engine_at(tmp.path()).await;
        let book = Book {
            title: Some("Middlemarch".into()),
            isbn_13: Some("9780141439549".into()),
            ..Default::default()
        };

        sql(
            &engine,
            "CREATE TRIGGER refuse_copies BEFORE INSERT ON copies
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
        )
        .await;
        assert!(engine.save_book_unrecorded(&book).await.is_err());
        let isbn = book.isbn_13.as_deref().unwrap();
        assert!(
            engine
                .storage
                .find_book_by_isbn(isbn)
                .await
                .unwrap()
                .is_none()
        );

        sql(&engine, "DROP TRIGGER refuse_copies").await;
        let saved = engine.save_book_unrecorded(&book).await.unwrap();
        let copies = engine.copies_for_book(saved.id.unwrap()).await.unwrap();
        assert_eq!(copies.len(), 1, "the retry leaves the book in the library");
    }

    /// Two books that came to hold one ISBN in its two forms, one the ISBN-10 and one the
    /// ISBN-13, stay two: each can still be edited while its own column is unchanged, and
    /// neither takes the other's column of it, which is refused naming the other.
    #[tokio::test]
    async fn two_books_holding_one_isbn_in_its_two_forms_stay_two() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = engine_at(tmp.path()).await;
        let titled = |title: &str, isbn_10: Option<&str>| Book {
            title: Some(title.into()),
            isbn_10: isbn_10.map(Into::into),
            ..Default::default()
        };
        let save = |book: Book| {
            let engine = &engine;
            async move { engine.save_book(&book).await.unwrap().id.unwrap() }
        };
        let ten = save(titled("Middlemarch", Some("1900000172"))).await;
        let thirteen = save(titled("Romola", None)).await;
        sqlx::query("UPDATE books SET isbn_13 = '978-1-900000-17-8' WHERE id = ?")
            .bind(thirteen)
            .execute(engine.storage().pool())
            .await
            .unwrap();

        let edit = titled("Middlemarch, a Study", Some("1-900000-17-2"));
        let edited = engine.set_book_fields(ten, &edit).await.unwrap();
        assert_eq!(edited.title.as_deref(), Some("Middlemarch, a Study"));
        let takes = |book: i64, other: i64, isbn: Book| {
            let engine = &engine;
            async move {
                match engine.set_book_fields(book, &isbn).await {
                    Err(EngineError::InvalidInput(m)) => {
                        assert!(m.contains(&format!("#{other}")), "{m}");
                    }
                    r => panic!("{r:?}"),
                }
            }
        };
        let isbn_13 = Book {
            isbn_13: Some("9781900000178".into()),
            ..Default::default()
        };
        takes(ten, thirteen, isbn_13).await;
        takes(thirteen, ten, titled("Romola", Some("1-900000-17-2"))).await;
    }

    /// Two books that came to hold one ISBN in two spellings before that was refused stay two:
    /// each can still be edited while its ISBN is unchanged, giving one the other's spelling is
    /// refused naming the other, a lookup finds the one spelt as asked, else the older, and a
    /// provider's book merges into that one.
    #[tokio::test]
    async fn two_books_holding_one_isbn_in_two_spellings_stay_two() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = engine_at(tmp.path()).await;
        let saved = |title: &str, isbn: &str| Book {
            title: Some(title.into()),
            isbn_13: Some(isbn.into()),
            ..Default::default()
        };
        let older = engine
            .save_book(&saved("Middlemarch", "9781900000178"))
            .await
            .unwrap()
            .id
            .unwrap();
        let newer = engine
            .save_book(&saved("Romola", "9780316769488"))
            .await
            .unwrap()
            .id
            .unwrap();
        sqlx::query("UPDATE books SET isbn_13 = '978-1-900000-17-8' WHERE id = ?")
            .bind(newer)
            .execute(engine.storage().pool())
            .await
            .unwrap();

        let edit = saved("Romola, a Novel", "978-1-900000-17-8");
        let edited = engine.set_book_fields(newer, &edit).await.unwrap();
        assert_eq!(edited.title.as_deref(), Some("Romola, a Novel"));
        match engine
            .set_book_fields(newer, &saved("Romola", "9781900000178"))
            .await
        {
            Err(EngineError::InvalidInput(m)) => {
                assert!(m.contains(&format!("#{older}")), "{m}");
            }
            r => panic!("{r:?}"),
        }
        let find = |isbn: &'static str| {
            let engine = &engine;
            async move {
                engine
                    .storage
                    .find_book_by_isbn(isbn)
                    .await
                    .unwrap()
                    .and_then(|b| b.id)
            }
        };
        assert_eq!(find("9781900000178").await, Some(older));
        assert_eq!(find("978-1-900000-17-8").await, Some(newer));
        assert_eq!(find("978 1900000178").await, Some(older));
        let merged = engine
            .storage
            .upsert_book(
                &saved("Middlemarch", "978 1900000178"),
                Some(Source::OpenLibrary),
            )
            .await
            .unwrap();
        assert_eq!(merged, older);
    }
}
