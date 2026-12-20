//! The event feed over every request that writes: each one is run against a library and the
//! events it wrote are compared with `events_expected.txt`, which says, request by request,
//! exactly what each emits. Re-record it with `UPDATE_GOLDEN=1` and read the difference: it is
//! the contract a consumer of the feed relies on.
//!
//! Every request is accounted for: run here, read-only, or not run here with the reason.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bookmole::providers::{MetadataProvider, ProviderBook, ProviderId, SearchRequest};
use bookmole::{Book, Engine, EngineConfig};
use bookmole_api::{
    Api, ApiError, BookDto, CopyFormDto, DuplicateKindDto, ErrorCode, EventDto, EventKindDto,
    FieldClaimDto, ItemRecordDto, NewNoteDto, NoteKindDto, ProviderIdDto, RefKindDto, Request,
    Response, TenureDto,
};

const GOLDEN: &str = "tests/events_expected.txt";

/// Requests that write nothing a reader could point at, so they emit nothing.
const READ_ONLY: &[&str] = &[
    "ApiVersion",
    "Paths",
    "LibraryLocation",
    "GoogleApiKey",
    "VerifyGoogleKey",
    "Search",
    "LookupIsbn",
    "LookupIsbnResult",
    "ListBooks",
    "CountBooks",
    "BookSummaries",
    "GetBook",
    "ResolveBooks",
    "BookTags",
    "FieldProvenance",
    "CurrentlyReading",
    "ListReadings",
    "ListReadingRows",
    "CountReadings",
    "ReadingYears",
    "GetReading",
    "ActiveReading",
    "ListHighlights",
    "HighlightsForReading",
    "CardPassage",
    "CardPassageCandidates",
    "AnnotationAlternatives",
    "BookAnnotationAlternatives",
    "IdentifyFile",
    "ExpandBookPaths",
    "BookFiles",
    "TableOfContents",
    "FilePath",
    "SidecarCandidates",
    "CandidateMounts",
    "IsKoreaderMount",
    "ScanDevice",
    "PluginStatus",
    "PairedDevices",
    "ListenerStatus",
    "ReadingEvents",
    "ActivitySummary",
    "ActivityByDay",
    "ActivityByMonth",
    "PendingMoments",
    "ListNotes",
    "SearchMarks",
    "GetNote",
    "ResurfaceNote",
    "ResurfacePassage",
    "NoteForReading",
    "NotePath",
    "NoteBody",
    "OutgoingLinks",
    "Backlinks",
    "LinkContexts",
    "ListNoteRows",
    "NotePeriods",
    "ThreadsFor",
    "LinksFromNotes",
    "NoteGraph",
    "NoteParts",
    "UnlinkedMentions",
    "PreviewLinks",
    "ListNoteRowsAfter",
    "GetHighlight",
    "BookFaces",
    "NoteBooks",
    "ReadMarks",
    "GetSetting",
    "ListSettings",
    "HistoryTimeline",
    "HistoryFigures",
    "HistoryRecords",
    "HistorySeries",
    "HistoryKept",
    "ExportHistorySeries",
    "LibraryTable",
    "MatchedParts",
    "NotePeriodsIn",
    "HistoryReadingNow",
    "ReviewRating",
    "GoodreadsRating",
    "RatingScales",
    "ActiveRatingScale",
    "RatingScaleByName",
    "RatingMap",
    "CitationsFor",
    "CitationsForNotes",
    "ExportGoodreads",
    "CalibreStatus",
    "CalibreLibrary",
    "ListFlashcards",
    "ListFlashcardsForBook",
    "ListLists",
    "GetList",
    "ListEntries",
    "ListsForBook",
    "ListTimeline",
    "ShelfSuggestions",
    "CopiesForBook",
    "HighlightOrigins",
    "SamePassages",
    "BookStanding",
    "LibraryCopies",
    "FindKindleClippings",
    "ResolveLibraryBooks",
    "CopyFiles",
    "CopyHighlightSources",
    "SyncStatus",
    "SyncRecoveryCode",
    "SyncLibraryStatus",
    "SyncDevices",
    "DefaultSyncDeviceName",
    "PossibleDuplicates",
    "MarkedNotDuplicates",
    "FileHome",
    "StoreLocation",
    "StoredFiles",
    "UnreferencedStoredFiles",
    "StoredFileSync",
    "SyncRowsTooLarge",
    "NoteFileNotices",
    "AllStoredFiles",
    "CheckStoreLocation",
    "SyncSchedule",
    "RemovedBooks",
    "BookRemoval",
    "RemovalNotices",
    "LeftBookFiles",
    "SyncNotices",
    "NoteBodyBased",
    "LookupIdentifier",
    "ItemIdentifiers",
    "ItemFields",
    "ListBooksOfKind",
    "ItemSuggestions",
    "HighlightPositions",
    "CountBooksOfKind",
    "LiteratureNoteFor",
    "Query",
    "ParseQuery",
    "RefOf",
    "ResolveRef",
    "Passage",
    "PassageByRef",
    "NoteLinksOut",
    "BacklinksTo",
    "EventsAfter",
    "EventCursorNow",
    "WaitForEvents",
    "BooksCitedAs",
    "CitationKey",
    "ExportBibliography",
    "ExportQuotes",
    "ItemParts",
    "ItemWholes",
    "HostedLinkDeviceLabel",
    "SyncArrivals",
    "StoredFilesProblemsFirst",
];

/// Requests that write but are not run here, and why. What they write is told by the same
/// triggers as everything else.
const NOT_RUN: &[(&str, &str)] = &[
    (
        "FetchCover",
        "downloads a cover, and covers come only over https from a public host",
    ),
    ("ConvertEbook", "runs calibre's ebook-convert"),
    (
        "ImportCalibreLibrary",
        "reads a calibre library through calibre",
    ),
    (
        "ImportAppleBooks",
        "reads the Apple Books app's own database",
    ),
    (
        "ImportMountedKindleClippings",
        "looks for a Kindle among the volumes this computer has mounted",
    ),
    ("StartListening", "opens a port for readers on the network"),
    ("PullFromReader", "fetches from a reader on the network"),
    ("PairWithReader", "pairs with a reader on the network"),
];

const ISBN: &str = "9780141439549";

/// Tables whose events name the row written itself, so two alike are one change told twice.
/// The others name the row they belong to: moving an entry of a list renumbers two entries,
/// each told as a change of the list.
const OWN_ROWS: &[&str] = &[
    "books",
    "readings",
    "highlights",
    "notes",
    "book_lists",
    "copies",
    "flashcards",
    "rating_scales",
    "not_duplicates",
    "store_files",
];

/// Answers one ISBN with the book a provider would give for it.
struct ByIsbn;

#[async_trait::async_trait]
impl MetadataProvider for ByIsbn {
    fn id(&self) -> ProviderId {
        ProviderId::OpenLibrary
    }
    async fn search(&self, _: &SearchRequest) -> bookmole::Result<Vec<ProviderBook>> {
        Ok(Vec::new())
    }
    async fn by_isbn(&self, isbn: &str) -> bookmole::Result<Option<ProviderBook>> {
        Ok((isbn == ISBN).then(|| ProviderBook {
            book: Book {
                title: Some("Middlemarch".into()),
                authors: vec!["George Eliot".into()],
                isbn_13: Some(ISBN.into()),
                publisher: Some("Penguin Classics".into()),
                page_count: Some(880),
                ..Default::default()
            },
            provider: ProviderId::OpenLibrary,
            position: 0,
        }))
    }
}

fn line(e: &EventDto) -> String {
    let kind = serde_json::to_value(e.kind).unwrap();
    let change = serde_json::to_value(e.change).unwrap();
    // A device's key is the random id it was given.
    let key = e.key.as_ref().map(|k| {
        if e.entity == "device" {
            "(its id)".to_owned()
        } else {
            k.clone()
        }
    });
    let id =
        e.id.map(|i| i.to_string())
            .or(key)
            .unwrap_or_else(|| "-".to_owned());
    let mut out = format!(
        "{} {}#{id} {}.{}",
        kind.as_str().unwrap(),
        e.entity,
        e.table,
        change.as_str().unwrap()
    );
    if !e.fields.is_empty() {
        out.push_str(&format!(" [{}]", e.fields.join(" ")));
    }
    if e.remote {
        out.push_str(" remote");
    }
    out
}

/// One line per kind of event with how many there were, for a request that writes many rows.
fn counted(events: &[EventDto]) -> Vec<String> {
    let mut by: BTreeMap<String, usize> = BTreeMap::new();
    for e in events {
        let kind = serde_json::to_value(e.kind).unwrap();
        let change = serde_json::to_value(e.change).unwrap();
        *by.entry(format!(
            "{} {} {}.{}",
            kind.as_str().unwrap(),
            e.entity,
            e.table,
            change.as_str().unwrap()
        ))
        .or_default() += 1;
    }
    by.into_iter().map(|(k, n)| format!("{n} x {k}")).collect()
}

/// The first `id` anywhere in a response.
fn id(r: &Response) -> i64 {
    fn find(v: &serde_json::Value) -> Option<i64> {
        match v {
            serde_json::Value::Object(m) => m
                .get("id")
                .and_then(serde_json::Value::as_i64)
                .or_else(|| m.values().find_map(find)),
            serde_json::Value::Array(a) => a.iter().find_map(find),
            serde_json::Value::Number(n) => n.as_i64(),
            _ => None,
        }
    }
    find(&serde_json::to_value(r).unwrap()).unwrap_or_else(|| panic!("no id in {r:?}"))
}

struct Run {
    api: Api,
    engine: Arc<Engine>,
    tmp: tempfile::TempDir,
    cursor: String,
    golden: String,
    ran: BTreeSet<String>,
}

impl Run {
    async fn new() -> Run {
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::open(EngineConfig::in_memory(tmp.path()))
            .await
            .unwrap();
        engine.replace_providers(vec![Box::new(ByIsbn)]);
        let engine = Arc::new(engine);
        let api = Api::new(engine.clone());
        let cursor = api.event_cursor_now().await.unwrap();
        Run {
            api,
            engine,
            tmp,
            cursor,
            golden: String::new(),
            ran: BTreeSet::new(),
        }
    }

    /// Carries on against another library.
    async fn on(&mut self, api: Api) {
        self.cursor = api.event_cursor_now().await.unwrap();
        self.api = api;
    }

    fn path(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    async fn since(&mut self) -> Vec<EventDto> {
        let page = self
            .api
            .events_after(Some(&self.cursor), 1_000)
            .await
            .unwrap();
        assert!(page.events.len() < 1_000, "a page did not hold the events");
        self.cursor = page.next;
        page.events
    }

    async fn call(&mut self, request: &Request) -> Result<Response, ApiError> {
        self.api.dispatch(request.clone()).await
    }

    fn name(request: &Request) -> String {
        let v = serde_json::to_value(request).unwrap();
        let method = v["method"].as_str().unwrap().to_owned();
        method
            .split('_')
            .map(|w| {
                let mut c = w.chars();
                c.next()
                    .map(|f| f.to_uppercase().chain(c).collect())
                    .unwrap_or_default()
            })
            .collect::<Vec<String>>()
            .join("")
    }

    fn record(&mut self, request: &Request, what: &str, lines: Vec<String>) {
        let name = Self::name(request);
        self.golden.push_str(&format!("{name}{what}\n"));
        if lines.is_empty() {
            self.golden.push_str("  (none)\n");
        }
        for l in lines {
            self.golden.push_str(&format!("  {l}\n"));
        }
        self.ran.insert(name);
    }

    /// Runs `request`, which must succeed, and records each event it wrote. `what` tells two
    /// runs of one request apart.
    async fn step(&mut self, what: &str, request: Request) -> Response {
        self.since().await;
        let response = self
            .call(&request)
            .await
            .unwrap_or_else(|e| panic!("{request:?}: {e:?}"));
        let events = self.since().await;
        let lines: Vec<String> = events.iter().map(line).collect();
        let own: Vec<&String> = events
            .iter()
            .zip(&lines)
            .filter(|(e, _)| OWN_ROWS.contains(&e.table.as_str()))
            .map(|(_, l)| l)
            .collect();
        let distinct: BTreeSet<&&String> = own.iter().collect();
        assert_eq!(
            distinct.len(),
            own.len(),
            "{request:?} told one change twice: {lines:#?}"
        );
        self.record(&request, what, lines);
        response
    }

    /// [`Run::step`] for a request that writes many rows: records how many of each kind.
    async fn bulk(&mut self, what: &str, request: Request) -> Response {
        self.since().await;
        let response = self
            .call(&request)
            .await
            .unwrap_or_else(|e| panic!("{request:?}: {e:?}"));
        let events = self.since().await;
        self.record(&request, &format!("{what} (counted)"), counted(&events));
        response
    }

    /// [`Run::step`] for a request refused with `code`, which must write nothing.
    async fn refused(&mut self, what: &str, request: Request, code: ErrorCode) {
        self.since().await;
        let e = self.call(&request).await.unwrap_err();
        assert_eq!(e.code, code, "{request:?}: {e:?}");
        let events = self.since().await;
        self.record(
            &request,
            &format!("{what} (refused)"),
            events.iter().map(line).collect(),
        );
    }

    /// Runs `request` to set something up, telling nothing.
    async fn quietly(&mut self, request: Request) -> Response {
        let r = self
            .call(&request)
            .await
            .unwrap_or_else(|e| panic!("{request:?}: {e:?}"));
        self.since().await;
        r
    }
}

fn book(title: &str) -> BookDto {
    BookDto {
        title: Some(title.into()),
        authors: vec!["George Eliot".into()],
        ..Default::default()
    }
}

fn fixture(rel: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../engine/tests/fixtures")
        .join(rel);
    assert!(p.exists(), "committed fixture {} is missing", p.display());
    p.display().to_string()
}

fn copy_of(book_id: i64) -> Request {
    Request::AddCopy {
        book_id,
        form: Some(CopyFormDto::Print),
        tenure: TenureDto::Own,
        have_now: None,
        from_whom: None,
        app: None,
        location: None,
        started_at: None,
        due_at: None,
        note: None,
    }
}

fn pdf(dir: &Path, name: &str, title: &str) -> String {
    use bookmole::pdf::{SyntheticPdf, SyntheticText};
    let bytes = SyntheticPdf {
        pages: 2,
        info: vec![("Title".into(), title.as_bytes().to_vec())],
        text: vec![vec![SyntheticText::at(72.0, 700.0, 10.0, title)]],
        ..Default::default()
    }
    .build();
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path.display().to_string()
}

/// A 1x1 PNG.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x60, 0x60, 0x60, 0xf8,
    0x0f, 0x00, 0x01, 0x04, 0x01, 0x00, 0x5f, 0xe5, 0xc3, 0x4b, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

#[allow(clippy::too_many_lines)]
async fn items_copies_and_readings(r: &mut Run) {
    let middlemarch = id(&r
        .step(
            "",
            Request::SaveBook {
                book: BookDto {
                    isbn_13: Some(ISBN.into()),
                    ..book("Middlemarch")
                },
            },
        )
        .await);
    r.step("", copy_of(middlemarch)).await;
    r.step(
        "",
        Request::EnsureRef {
            kind: RefKindDto::Item,
            id: middlemarch,
        },
    )
    .await;
    let romola = id(&r
        .step(
            "",
            Request::SaveSearchResult {
                book: book("Romola"),
                claims: vec![FieldClaimDto {
                    field: "title".into(),
                    provider: ProviderIdDto::OpenLibrary,
                }],
            },
        )
        .await);
    r.step(
        "",
        Request::SetBookFields {
            book_id: middlemarch,
            fields: BookDto {
                series: Some("Penguin Classics".into()),
                ..Default::default()
            },
        },
    )
    .await;
    r.step(
        "",
        Request::EnrichBook {
            book_id: middlemarch,
        },
    )
    .await;
    r.step(
        "",
        Request::SetItemField {
            book_id: romola,
            field: "edition".into(),
            value: "Second".into(),
        },
    )
    .await;
    r.step(
        "",
        Request::SetItemKind {
            book_id: romola,
            kind: "paper".into(),
        },
    )
    .await;
    r.step(
        "",
        Request::ClearItemField {
            book_id: romola,
            field: "edition".into(),
        },
    )
    .await;
    r.step(
        "",
        Request::ResetItemField {
            book_id: romola,
            field: "edition".into(),
        },
    )
    .await;
    r.step("", Request::ClearItemKind { book_id: romola }).await;
    r.step("", Request::ResetItemKind { book_id: romola }).await;
    r.quietly(Request::SetItemKind {
        book_id: romola,
        kind: "paper".into(),
    })
    .await;
    r.step(
        "",
        Request::SetItemPartOf {
            part_id: romola,
            whole_id: middlemarch,
            position: Some(1),
            locator: None,
        },
    )
    .await;
    r.step(
        "",
        Request::RemoveItemPartOf {
            part_id: romola,
            whole_id: middlemarch,
        },
    )
    .await;
    r.step(
        "",
        Request::LinkItemIdentifier {
            book_id: romola,
            scheme: "doi".into(),
            value: "10.5555/romola".into(),
        },
    )
    .await;
    r.step(
        "",
        Request::SaveIdentified {
            record: ItemRecordDto {
                provider: ProviderIdDto::Crossref,
                key: "doi:10.5555/middlemarch.1".into(),
                book: BookDto {
                    title: Some("Provincial Life in Middlemarch".into()),
                    authors: vec!["Dorothea Brooke".into()],
                    kind: Some("paper".into()),
                    ..Default::default()
                },
                claims: Vec::new(),
                fields: vec![bookmole_api::ItemDetailDto {
                    field: "container-title".into(),
                    value: "Journal of Provincial Studies".into(),
                }],
                identifiers: vec![bookmole_api::IdentifierDto {
                    scheme: "doi".into(),
                    value: "10.5555/middlemarch.1".into(),
                }],
                related: Vec::new(),
            },
        },
    )
    .await;
    let cover = r.path("cover.png");
    std::fs::write(&cover, PNG).unwrap();
    r.step(
        "",
        Request::SetBookCover {
            book_id: middlemarch,
            path: cover.display().to_string(),
        },
    )
    .await;
    r.step(
        "",
        Request::ClearBookCover {
            book_id: middlemarch,
        },
    )
    .await;

    // Readings.
    r.step(
        " (opens a reading)",
        Request::UpdateProgress {
            book_id: middlemarch,
            page: Some(40),
            finished: None,
        },
    )
    .await;
    r.step(
        "",
        Request::SetPageCount {
            book_id: middlemarch,
            page_count: 900,
        },
    )
    .await;
    r.step(
        "",
        Request::PutDownReading {
            book_id: middlemarch,
        },
    )
    .await;
    r.step(
        "",
        Request::PickUpReading {
            book_id: middlemarch,
        },
    )
    .await;
    r.step(
        "",
        Request::FinishReading {
            book_id: middlemarch,
            finished_on: None,
        },
    )
    .await;
    r.step(
        "",
        Request::Reread {
            book_id: middlemarch,
        },
    )
    .await;
    r.step(
        " (finished)",
        Request::UpdateProgress {
            book_id: middlemarch,
            page: Some(900),
            finished: Some(true),
        },
    )
    .await;
    r.step("", Request::RefillReadingEvents).await;

    // Copies.
    let second = id(&r.step(" (another)", copy_of(middlemarch)).await);
    let first = r
        .api
        .copies_for_book(middlemarch)
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.id)
        .find(|c| *c != second)
        .unwrap();
    r.step(
        "",
        Request::UpdateCopy {
            copy_id: second,
            form: Some(CopyFormDto::Print),
            tenure: TenureDto::Borrowed,
            from_whom: Some("the lending library".into()),
            app: None,
            location: None,
            started_at: None,
            due_at: None,
            ended_at: None,
            lent_to: None,
            unreadable: false,
            note: None,
        },
    )
    .await;
    r.step(
        "",
        Request::EndCopy {
            copy_id: second,
            ended_at: None,
        },
    )
    .await;
    r.step("", Request::ResumeCopy { copy_id: second }).await;
    r.step(
        "",
        Request::MarkNotDuplicates {
            kind: DuplicateKindDto::Copies,
            ids: vec![first, second],
        },
    )
    .await;
    r.step(
        "",
        Request::UnmarkNotDuplicates {
            kind: DuplicateKindDto::Copies,
            ids: vec![first, second],
        },
    )
    .await;
    r.step(
        "",
        Request::MergeCopies {
            keep: first,
            other: second,
        },
    )
    .await;
    let third = id(&r.step(" (a third)", copy_of(middlemarch)).await);
    r.refused(
        " (no file here)",
        Request::KeepCopyHere { copy_id: third },
        ErrorCode::InvalidInput,
    )
    .await;
    r.step("", Request::DeleteCopy { copy_id: third }).await;

    let readings: Vec<i64> = r
        .api
        .list_readings(middlemarch)
        .await
        .unwrap()
        .into_iter()
        .map(|x| x.id)
        .collect();
    r.step(
        "",
        Request::MergeReadings {
            keep: readings[0],
            other: readings[1],
        },
    )
    .await;

    // Removal and merging.
    r.step("", Request::RemoveBook { id: romola }).await;
    r.step("", Request::RestoreBook { id: romola }).await;
    r.quietly(Request::RemoveBook { id: romola }).await;
    r.step("", Request::RemoveForGood { book_id: romola }).await;
    let adam = id(&r
        .quietly(Request::SaveBook {
            book: book("Adam Bede"),
        })
        .await);
    r.step("", Request::DeleteBook { id: adam }).await;
    let felix = id(&r
        .quietly(Request::SaveBook {
            book: book("Felix Holt"),
        })
        .await);
    let felix_again = id(&r
        .quietly(Request::SaveBook {
            book: book("Felix Holt, the Radical"),
        })
        .await);
    r.quietly(copy_of(felix_again)).await;
    r.step(
        "",
        Request::MergeBooks {
            src: felix_again,
            dst: felix,
        },
    )
    .await;
}

#[allow(clippy::too_many_lines)]
async fn passages_notes_and_cards(r: &mut Run) {
    let middlemarch = id(&r
        .quietly(Request::SaveBook {
            book: book("Middlemarch, again"),
        })
        .await);
    r.quietly(copy_of(middlemarch)).await;
    let passage = id(&r
        .step(
            "",
            Request::CreateHighlight {
                book_id: middlemarch,
                text: "Who can quit young lives after being long in company with them?".into(),
                page: Some(838),
                chapter: Some("Finale".into()),
            },
        )
        .await);
    r.step(
        "",
        Request::SetAnnotation {
            highlight_id: passage,
            annotation: Some("the last chapter".into()),
        },
    )
    .await;
    r.step(
        "",
        Request::SetAnnotationFrom {
            highlight_id: passage,
            was: Some("the last chapter".into()),
            annotation: Some("the Finale".into()),
        },
    )
    .await;
    r.engine
        .storage()
        .write_as_newer_build(&format!(
            "INSERT INTO annotation_alternatives (highlight_id, text, set_aside_at)
             VALUES ({passage}, 'what the reader wrote on another device', 0)"
        ))
        .await
        .unwrap();
    r.step(
        "",
        Request::PromoteAnnotationAlternative {
            highlight_id: passage,
            text: "what the reader wrote on another device".into(),
        },
    )
    .await;
    r.step(
        "",
        Request::RemoveAnnotationAlternative {
            highlight_id: passage,
            text: "the Finale".into(),
        },
    )
    .await;
    r.quietly(Request::UpdateProgress {
        book_id: middlemarch,
        page: Some(10),
        finished: None,
    })
    .await;
    let reading = r.api.list_readings(middlemarch).await.unwrap()[0].id;
    r.step(
        "",
        Request::SetCardPassage {
            reading_id: reading,
            highlight_id: Some(passage),
        },
    )
    .await;

    // Notes.
    let note = id(&r
        .step(
            "",
            Request::CreateNote {
                note: NewNoteDto {
                    book_id: Some(middlemarch),
                    title: Some("Dorothea".into()),
                    body: "Dorothea marries Casaubon.".into(),
                    ..Default::default()
                },
            },
        )
        .await);
    let other = id(&r
        .quietly(Request::CreateNote {
            note: NewNoteDto {
                title: Some("Casaubon".into()),
                body: "Mr Casaubon, the scholar.".into(),
                ..Default::default()
            },
        })
        .await);
    r.step(
        "",
        Request::UpdateNoteBody {
            note_id: note,
            body: "Dorothea marries Casaubon, and regrets it.".into(),
        },
    )
    .await;
    let base = match r
        .api
        .dispatch(Request::NoteBodyBased { note_id: note })
        .await
    {
        Ok(Response::BasedBody(b)) => b.base,
        other => panic!("{other:?}"),
    };
    r.step(
        "",
        Request::UpdateNoteBodyFrom {
            note_id: note,
            base,
            body: "Dorothea marries Casaubon and regrets it.".into(),
        },
    )
    .await;
    r.step(
        "",
        Request::ContinueNote {
            note_id: note,
            body: "Later: Will Ladislaw.".into(),
            page: None,
        },
    )
    .await;
    r.step(
        "",
        Request::UpdateNotePart {
            note_id: note,
            n: 2,
            body: "Later: Will Ladislaw returns.".into(),
        },
    )
    .await;
    let base = match r
        .api
        .dispatch(Request::NoteBodyBased { note_id: note })
        .await
    {
        Ok(Response::BasedBody(b)) => b.base,
        other => panic!("{other:?}"),
    };
    r.step(
        "",
        Request::UpdateNotePartFrom {
            note_id: note,
            n: 2,
            base,
            body: "Later: Will Ladislaw comes back.".into(),
        },
    )
    .await;
    r.step(
        "",
        Request::LinkMention {
            from_note_id: note,
            to_note_id: other,
        },
    )
    .await;
    r.step(
        "",
        Request::SetNoteKind {
            note_id: note,
            kind: NoteKindDto::Question,
        },
    )
    .await;
    r.step(
        "",
        Request::Cite {
            note_id: note,
            highlight_id: passage,
        },
    )
    .await;
    r.step(
        "",
        Request::Uncite {
            note_id: note,
            highlight_id: passage,
        },
    )
    .await;
    let path = match r.api.dispatch(Request::NotePath { note_id: other }).await {
        Ok(Response::Text(p)) => p,
        other => panic!("{other:?}"),
    };
    std::fs::write(&path, "Mr Casaubon, the scholar, writing his Key.").unwrap();
    r.step("", Request::RefreshNoteFromDisk { note_id: other })
        .await;
    r.step(
        "",
        Request::OpenLiteratureNote {
            book_id: middlemarch,
        },
    )
    .await;
    r.step(
        "",
        Request::OpenReflection {
            book_id: middlemarch,
            reading_id: None,
        },
    )
    .await;
    let review = id(&r
        .step(
            "",
            Request::OpenReview {
                book_id: middlemarch,
                reading_id: None,
            },
        )
        .await);
    let scale = id(&r
        .step(
            "",
            Request::PutRatingScale {
                name: "Ten".into(),
                min: 1.0,
                max: 10.0,
                step: 1.0,
            },
        )
        .await);
    r.step(
        "",
        Request::MapRating {
            scale_id: scale,
            value: 8.0,
            goodreads: 4.0,
        },
    )
    .await;
    r.step(
        "",
        Request::SetRating {
            note_id: review,
            value: 4.0,
        },
    )
    .await;
    r.step("", Request::ClearReviewRating { note_id: review })
        .await;
    r.step("", Request::DeleteNote { note_id: other }).await;

    // Flashcards.
    r.step(
        "",
        Request::CreateFlashcard {
            book_id: middlemarch,
            highlight_id: Some(passage),
            word: "epithet".into(),
            context: None,
        },
    )
    .await;
    r.step(
        "",
        Request::ExportFlashcards {
            include_exported: true,
        },
    )
    .await;
    r.step(
        "",
        Request::ExportAnki {
            book_id: None,
            include_exported: false,
        },
    )
    .await;
    r.step(
        "",
        Request::SaveAnkiExport {
            book_id: None,
            include_exported: true,
        },
    )
    .await;
}

async fn lists(r: &mut Run) {
    let a = id(&r
        .quietly(Request::SaveBook {
            book: book("Silas Marner"),
        })
        .await);
    let b = id(&r
        .quietly(Request::SaveBook {
            book: book("Romola"),
        })
        .await);
    let list = id(&r
        .step(
            "",
            Request::CreateList {
                name: "Eliot".into(),
                description: None,
            },
        )
        .await);
    r.step(
        "",
        Request::UpdateList {
            id: list,
            name: "George Eliot".into(),
            description: Some("All of her".into()),
        },
    )
    .await;
    r.step(
        "",
        Request::AddToList {
            list_id: list,
            book_id: a,
            note: None,
        },
    )
    .await;
    r.quietly(Request::AddToList {
        list_id: list,
        book_id: b,
        note: None,
    })
    .await;
    r.step(
        "",
        Request::MoveInList {
            list_id: list,
            book_id: b,
            to: 0,
        },
    )
    .await;
    r.step(
        "",
        Request::SetListNote {
            list_id: list,
            book_id: a,
            note: Some("read first".into()),
        },
    )
    .await;
    r.step(
        "",
        Request::RemoveFromList {
            list_id: list,
            book_id: a,
        },
    )
    .await;
    r.step(
        "",
        Request::AddCandidateToList {
            list_id: list,
            book: book("Daniel Deronda"),
            note: None,
        },
    )
    .await;
    r.step(
        "",
        Request::AddSearchResultToList {
            list_id: list,
            book: book("Scenes of Clerical Life"),
            claims: Vec::new(),
            note: None,
        },
    )
    .await;
    r.step("", Request::DeleteList { id: list }).await;
}

async fn imports_and_files(r: &mut Run) {
    let middlemarch = id(&r
        .quietly(Request::SaveBook {
            book: book("Middlemarch"),
        })
        .await);
    r.quietly(copy_of(middlemarch)).await;
    r.bulk(
        "",
        Request::ImportKoreader {
            path: fixture("koreader/synthetic/Middlemarch.sdr"),
            dry_run: false,
        },
    )
    .await;
    r.bulk(
        "",
        Request::PullBookFromSidecar {
            path: fixture("koreader/synthetic/Gen-Summary.sdr/metadata.epub.lua"),
        },
    )
    .await;
    let trial = id(&r
        .quietly(Request::SaveBook {
            book: book("The Trial"),
        })
        .await);
    r.bulk(
        "",
        Request::LinkSidecar {
            path: fixture("koreader/synthetic/Unmatched.sdr/metadata.epub.lua"),
            book_id: trial,
        },
    )
    .await;
    r.bulk(
        "",
        Request::ImportEpub {
            path: fixture("koreader/synthetic/Gen-Isbn-Match.epub"),
        },
    )
    .await;
    let report = r
        .bulk(
            "",
            Request::ImportFile {
                path: pdf(r.tmp.path(), "lydgate.pdf", "Notes on Lydgate"),
                new: true,
            },
        )
        .await;
    let pdf_book = id(&report);
    let extra = pdf(r.tmp.path(), "dorothea.pdf", "Notes on Dorothea");
    r.step(
        "",
        Request::AddFileToBook {
            book_id: pdf_book,
            path: extra,
        },
    )
    .await;
    let copy = r.api.copies_for_book(pdf_book).await.unwrap()[0].id;
    r.step("", Request::KeepCopyHere { copy_id: copy }).await;
    let files = r.api.book_files(pdf_book).await.unwrap();
    r.step(
        "",
        Request::RemoveFile {
            sha256: files[0].sha256.clone(),
        },
    )
    .await;
    r.bulk(
        "",
        Request::ImportGoodreads {
            path: fixture("goodreads/generated/library.csv"),
            dry_run: false,
            create_ambiguous: true,
        },
    )
    .await;
    r.bulk(
        "",
        Request::ImportKindleClippings {
            path: fixture("kindle/clippings/lf/My Clippings.txt"),
            dry_run: false,
        },
    )
    .await;
    r.bulk(
        "",
        Request::ImportKindleNotebook {
            path: fixture("kindle/notebook/remains.html"),
            book_id: Some(middlemarch),
            dry_run: false,
        },
    )
    .await;
}

/// A reader's folder as a mounted KOReader device shows it, with one book's sidecar.
fn reader_mount(r: &Run, sidecar: &str) -> (PathBuf, PathBuf) {
    let mount = r.path(&format!("reader-{sidecar}"));
    let koreader = mount.join(".adds/koreader");
    std::fs::create_dir_all(koreader.join("frontend")).unwrap();
    std::fs::create_dir_all(koreader.join("plugins")).unwrap();
    std::fs::write(koreader.join("reader.lua"), "-- KOReader\n").unwrap();
    let sdr = mount.join(sidecar);
    std::fs::create_dir_all(&sdr).unwrap();
    let from =
        Path::new(&fixture(&format!("koreader/synthetic/{sidecar}"))).join("metadata.epub.lua");
    std::fs::copy(from, sdr.join("metadata.epub.lua")).unwrap();
    (mount, sdr.join("metadata.epub.lua"))
}

async fn readers_and_previews(r: &mut Run) {
    let (mount, _) = reader_mount(r, "Unicode.sdr");
    let mount = mount.display().to_string();
    r.bulk(
        "",
        Request::SyncMount {
            mount: mount.clone(),
        },
    )
    .await;
    let (_, sidecar) = reader_mount(r, "Multi-Chapter.sdr");
    r.bulk(
        "",
        Request::SyncDevice {
            paths: vec![sidecar.display().to_string()],
        },
    )
    .await;
    r.step(
        " (no statistics on the reader)",
        Request::ImportDeviceStatistics {
            mount: mount.clone(),
        },
    )
    .await;
    r.step(
        "",
        Request::InstallPlugin {
            mount: mount.clone(),
        },
    )
    .await;
    r.step("", Request::UninstallPlugin { mount }).await;
    r.step(" (not listening)", Request::StopListening).await;
    r.engine
        .storage()
        .write_as_newer_build(
            "INSERT INTO paired_devices (device_id, label, token, plugin_version, installed_at)
             VALUES ('d41d8cd9', 'Kobo', 'secret', 1, 0)",
        )
        .await
        .unwrap();
    r.step(
        "",
        Request::RenameDevice {
            device_id: "d41d8cd9".into(),
            label: "Kobo Clara".into(),
        },
    )
    .await;
    r.step(
        "",
        Request::ForgetDevice {
            device_id: "d41d8cd9".into(),
        },
    )
    .await;

    let felix = id(&r
        .quietly(Request::SaveBook {
            book: book("Felix Holt"),
        })
        .await);
    r.step(
        "",
        Request::ImportPreviewFile {
            book_id: felix,
            path: pdf(r.tmp.path(), "felix.pdf", "Felix Holt"),
        },
    )
    .await;
    r.step(
        " (unchanged)",
        Request::ImportPreviewAnnotations { book_id: felix },
    )
    .await;
    r.step(" (unchanged)", Request::RescanPreviewFiles).await;

    let storage = r.engine.storage();
    let offered = storage
        .suggest_for_item(
            felix,
            "crossref",
            "doi:10.5555/felix",
            r#"{"title":"Felix Holt, the Radical","publisher":"Blackwood"}"#,
        )
        .await
        .unwrap();
    let declined = storage
        .suggest_for_item(
            felix,
            "crossref",
            "doi:10.5555/radical",
            r#"{"title":"Felix Holt"}"#,
        )
        .await
        .unwrap();
    r.step("", Request::AcceptItemSuggestion { id: offered })
        .await;
    r.step("", Request::DismissItemSuggestion { id: declined })
        .await;
}

async fn shelves_and_attachments(r: &mut Run) {
    let shelves = match r
        .api
        .dispatch(Request::ShelfSuggestions { preview: 0 })
        .await
    {
        Ok(Response::ShelfSuggestions(s)) => s,
        other => panic!("{other:?}"),
    };
    assert!(shelves.len() >= 2, "{shelves:?}");
    r.bulk(
        "",
        Request::KeepShelf {
            source: shelves[0].source.clone(),
            tag: shelves[0].tag.clone(),
        },
    )
    .await;
    r.step(
        "",
        Request::DismissShelf {
            source: shelves[1].source.clone(),
            tag: shelves[1].tag.clone(),
        },
    )
    .await;
    let other = id(&r
        .quietly(Request::SaveBook {
            book: book("The Mill on the Floss"),
        })
        .await);
    r.step(
        "",
        Request::LinkGoodreadsRow {
            external_id: "1000000".into(),
            book_id: other,
        },
    )
    .await;
    let kindred = id(&r
        .quietly(Request::SaveBook {
            book: book("Kindred"),
        })
        .await);
    r.bulk(
        "",
        Request::AttachKindleTitle {
            path: fixture("kindle/clippings/lf/My Clippings.txt"),
            title_line: "Kindred (Butler, Octavia E.)".into(),
            book_id: kindred,
        },
    )
    .await;
    r.bulk("", Request::IdentifyPending).await;
}

async fn settings_and_notices(r: &mut Run) {
    r.step(
        "",
        Request::SetSetting {
            key: "reader.theme".into(),
            value: "\"dark\"".into(),
        },
    )
    .await;
    let moments = match r
        .api
        .dispatch(Request::PendingMoments { limit: None })
        .await
    {
        Ok(Response::Moments(m)) => m,
        other => panic!("{other:?}"),
    };
    assert!(
        !moments.is_empty(),
        "the finished reading surfaces a moment"
    );
    r.step(
        "",
        Request::AcknowledgeMoment {
            id: moments[0].id.clone(),
        },
    )
    .await;
    let notices = match r.api.dispatch(Request::RemovalNotices).await {
        Ok(Response::RemovalNotices(n)) => n,
        other => panic!("{other:?}"),
    };
    r.step(
        "",
        Request::DismissRemovalNotice {
            id: notices.first().map_or(1, |n| n.id),
        },
    )
    .await;
    r.engine
        .storage()
        .write_as_newer_build(
            "INSERT INTO note_file_notices (id, kind, title, path, at)
             VALUES (7, 'deleted', 'On Dorothea', 'notes/On Dorothea.md', 0)",
        )
        .await
        .unwrap();
    r.step("", Request::DismissNoteFileNotice { id: 7 }).await;
    r.step(
        "",
        Request::MarkSyncNoticesSeen {
            notices: Vec::new(),
        },
    )
    .await;
    r.step("", Request::MarkAllSyncNoticesSeen { up_to: 0 })
        .await;
    r.step("", Request::SetGoogleApiKey { key: None }).await;
    r.engine.replace_providers(vec![Box::new(ByIsbn)]);
}

async fn the_book_store(r: &mut Run) {
    let left_book = id(&r
        .quietly(Request::SaveBook {
            book: book("Brother Jacob"),
        })
        .await);
    r.quietly(Request::AddFileToBook {
        book_id: left_book,
        path: pdf(r.tmp.path(), "jacob.pdf", "Brother Jacob"),
    })
    .await;
    let copy = r.api.copies_for_book(left_book).await.unwrap()[0].id;
    r.quietly(Request::KeepCopyHere { copy_id: copy }).await;
    r.quietly(Request::RemoveBook { id: left_book }).await;
    r.quietly(Request::RemoveForGood { book_id: left_book })
        .await;
    let left = match r.api.dispatch(Request::LeftBookFiles).await {
        Ok(Response::LeftBookFiles(l)) => l,
        other => panic!("{other:?}"),
    };
    assert!(!left.is_empty());
    r.step(
        "",
        Request::RemoveLeftBookFile {
            sha256: left[0].sha256.clone(),
        },
    )
    .await;

    let book_id = id(&r
        .quietly(Request::SaveBook {
            book: book("Daniel Deronda, stored"),
        })
        .await);
    let elsewhere = tempfile::tempdir().unwrap();
    let store = elsewhere.path().join("store");
    std::fs::create_dir_all(&store).unwrap();
    r.step(
        "",
        Request::SetStoreLocation {
            path: Some(store.display().to_string()),
            adopt: false,
        },
    )
    .await;
    r.step(
        "",
        Request::SetFileHome {
            home: bookmole_api::FileHomeDto::Bookmole,
        },
    )
    .await;
    let file = pdf(r.tmp.path(), "deronda.pdf", "Daniel Deronda");
    let added = r
        .step(
            "",
            Request::AddStoredFile {
                book_id,
                path: file,
            },
        )
        .await;
    let file_id = id(&added);
    r.step("", Request::VerifyStoredFiles { book_id: None })
        .await;
    r.quietly(Request::SetBookFields {
        book_id,
        fields: BookDto {
            title: Some("Daniel Deronda".into()),
            ..Default::default()
        },
    })
    .await;
    r.step("", Request::TidyStoredFiles { dry_run: false })
        .await;
    r.quietly(Request::DeleteBook { id: book_id }).await;
    r.step("", Request::RemoveFileOfNoBook { file_id }).await;

    let placed = id(&r
        .quietly(Request::SaveBook {
            book: book("Impressions of Theophrastus Such"),
        })
        .await);
    let at = pdf(r.tmp.path(), "such.pdf", "Theophrastus Such");
    r.quietly(Request::AddFileToBook {
        book_id: placed,
        path: at.clone(),
    })
    .await;
    let copy = r.api.copies_for_book(placed).await.unwrap()[0].id;
    let moved = r.path("such-moved.pdf");
    std::fs::rename(&at, &moved).unwrap();
    r.step(
        "",
        Request::RelocateCopyFile {
            copy_id: copy,
            path: moved.display().to_string(),
        },
    )
    .await;
}

/// Links to calibre and Apple Books, and a copy out of calibre's recorded files into a store of
/// its own, all offline; after [`the_book_store`], which makes Bookmole the home of files.
async fn calibre_and_apple_books(r: &mut Run) {
    let elsewhere = tempfile::tempdir().unwrap();
    let store = elsewhere.path().join("store");
    std::fs::create_dir_all(&store).unwrap();
    r.quietly(Request::SetStoreLocation {
        path: Some(store.display().to_string()),
        adopt: false,
    })
    .await;
    let veil = id(&r
        .quietly(Request::SaveBook {
            book: book("The Lifted Veil"),
        })
        .await);
    let uuid = "6f1c0a3e-5b2d-4c8e-9a71-0liftedveil0";
    r.step(
        "",
        Request::LinkCalibreBook {
            uuid: uuid.into(),
            book_id: veil,
        },
    )
    .await;
    r.step(
        "",
        Request::LinkAppleBooksAsset {
            asset_id: "A1B2C3D4E5F6".into(),
            book_id: veil,
        },
    )
    .await;
    // What a calibre scan records: a copy in calibre and the file it found there.
    let in_calibre = pdf(r.tmp.path(), "veil.pdf", "The Lifted Veil");
    for sql in [
        format!(
            "INSERT INTO copies (book_id, form, tenure, learned_from, created_at, updated_at)
             VALUES ({veil}, 'file', 'own', 'calibre', 0, 0)"
        ),
        format!(
            "INSERT INTO copy_places (copy_id, kind, ref)
             SELECT max(id), 'calibre', '{uuid}' FROM copies WHERE learned_from = 'calibre'"
        ),
        format!(
            "INSERT INTO copy_place_files (kind, ref, format, path)
             VALUES ('calibre', '{uuid}', 'PDF', '{in_calibre}')"
        ),
    ] {
        r.engine.storage().write_as_newer_build(&sql).await.unwrap();
    }
    r.cursor = r.api.event_cursor_now().await.unwrap();
    match r
        .step("", Request::CopyFromCalibre { dry_run: false })
        .await
    {
        Response::CalibreCopy(report) => assert_eq!(report.total_files, Some(1), "{report:?}"),
        other => panic!("{other:?}"),
    }
}

/// Migrations seed the rating scales at the second each library is made, which would differ.
async fn same_seeds(apis: &[&Api]) {
    for api in apis {
        api.engine()
            .storage()
            .write_as_newer_build("UPDATE rating_scales SET created_at = 0")
            .await
            .unwrap();
    }
}

/// Two libraries syncing through a server on a loopback port.
#[allow(clippy::too_many_lines)]
async fn sync_requests(r: &mut Run) {
    use bookmole::test_server::TestServer;

    let server = TestServer::default();
    server.offer_files(true);
    server.offer_removal(true);
    let http = server.serve().unwrap();
    let url = http.url();
    let (dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let a = Api::open(dir_a.path()).await.unwrap();
    let b = Api::open(dir_b.path()).await.unwrap();
    same_seeds(&[&a, &b]).await;
    a.save_book(book("Middlemarch")).await.unwrap();

    r.on(a.clone()).await;
    let code = match r
        .step(
            "",
            Request::CreateSyncLibrary {
                server: url.clone(),
                device_label: "Study".into(),
            },
        )
        .await
    {
        Response::RecoveryCode(c) => c,
        other => panic!("{other:?}"),
    };
    r.on(b.clone()).await;
    r.step(
        "",
        Request::JoinSyncLibrary {
            server: url.clone(),
            recovery_code: code.clone(),
            device_label: "Reading chair".into(),
        },
    )
    .await;
    r.on(a.clone()).await;
    r.step(" (sends)", Request::SyncNow).await;
    r.on(b.clone()).await;
    r.step(" (receives)", Request::SyncNow).await;
    r.step("", Request::SetAutomaticSync { on: true }).await;
    r.on(a.clone()).await;
    a.save_book(book("Romola")).await.unwrap();
    r.on(b.clone()).await;
    let a_api = a.clone();
    a_api.sync_now().await.unwrap();
    r.step(" (not due)", Request::SyncIfDue).await;
    let devices = match b.dispatch(Request::SyncDevices).await {
        Ok(Response::SyncDevices(d)) => d,
        other => panic!("{other:?}"),
    };
    let chair = devices.devices.iter().find(|d| d.this_device).unwrap();
    r.step(
        "",
        Request::RenameSyncDevice {
            device: chair.id.clone(),
            name: "Armchair".into(),
        },
    )
    .await;

    // A stored file of a's, fetched by b, then let go of on a, which sync can give back.
    let stores = tempfile::tempdir().unwrap();
    for (api, name) in [(&a, "a"), (&b, "b")] {
        let store = stores.path().join(name);
        std::fs::create_dir_all(&store).unwrap();
        api.dispatch(Request::SetStoreLocation {
            path: Some(store.display().to_string()),
            adopt: false,
        })
        .await
        .unwrap();
        api.set_file_home(bookmole_api::FileHomeDto::Bookmole)
            .await
            .unwrap();
    }
    r.on(a.clone()).await;
    let silas = a.save_book(book("Silas Marner")).await.unwrap().id.unwrap();
    let file = a
        .dispatch(Request::AddStoredFile {
            book_id: silas,
            path: pdf(r.tmp.path(), "silas.pdf", "Silas Marner"),
        })
        .await
        .unwrap();
    let on_a = id(&file);
    a.sync_now().await.unwrap();
    r.on(b.clone()).await;
    b.sync_now().await.unwrap();
    let on_b = match b.dispatch(Request::StoredFileSync { book_id: None }).await {
        Ok(Response::FileSync(sync)) => sync.files[0].file.id,
        other => panic!("{other:?}"),
    };
    r.step("", Request::FetchStoredFile { file_id: on_b }).await;
    b.sync_now().await.unwrap();
    r.on(a.clone()).await;
    a.sync_now().await.unwrap();
    r.step("", Request::DropStoredFileCopy { file_id: on_a })
        .await;

    // Both move to a library made anew from the one they share.
    let old = server.libraries()[0].to_hex();
    let code = match r
        .step(
            "",
            Request::RemakeSyncLibrary {
                server: url.clone(),
                device_label: "Study".into(),
                library_id: old.clone(),
                entitlement: None,
            },
        )
        .await
    {
        Response::RecoveryCode(c) => c,
        other => panic!("{other:?}"),
    };
    r.on(b.clone()).await;
    r.step(
        "",
        Request::FollowSyncLibrary {
            server: url.clone(),
            recovery_code: code.clone(),
            device_label: "Reading chair".into(),
            library_id: old,
        },
    )
    .await;
    r.on(a.clone()).await;

    let chair = b.sync_devices().await.unwrap();
    let chair = chair.devices.iter().find(|d| d.this_device).unwrap();
    r.step(
        "",
        Request::RemoveSyncDevice {
            device: chair.id.clone(),
        },
    )
    .await;
    r.on(b.clone()).await;
    r.step(
        "",
        Request::RejoinSyncLibrary {
            recovery_code: code,
        },
    )
    .await;
    r.step("", Request::LeaveSyncLibrary).await;
}

/// Entitlements and a hosted link, against a hosted site and a sync server on loopback ports.
async fn hosted_requests(r: &mut Run) {
    use bookmole::test_server::TestServer;
    use bookmole::test_site::TestSite;

    let site = TestSite::default();
    site.pace(0, 600);
    let site_http = site.serve().unwrap();
    let server = TestServer::default();
    server.require_entitlement(&site.token());
    server.offer_files(true);
    let server_http = server.serve().unwrap();
    let entitlement = || bookmole_api::EntitlementDto::new(site.token());
    let dirs = [(); 3].map(|()| tempfile::tempdir().unwrap());

    r.on(Api::open(dirs[0].path()).await.unwrap()).await;
    r.step(
        "",
        Request::CreateSyncLibraryWithEntitlement {
            server: server_http.url(),
            device_label: "Study".into(),
            entitlement: entitlement(),
        },
    )
    .await;
    r.step(
        "",
        Request::PresentSyncEntitlement {
            entitlement: entitlement(),
        },
    )
    .await;

    r.on(Api::open(dirs[1].path()).await.unwrap()).await;
    r.step(
        "",
        Request::StartHostedLink {
            device_label: "Reading chair".into(),
            site: Some(site_http.url()),
            server: Some(server_http.url()),
        },
    )
    .await;
    site.approve();
    r.step(" (confirmed)", Request::PollHostedLink).await;
    r.step("", Request::RenewHostedLibrary).await;
    let bookmole_api::SyncStatusDto::On { library_id, .. } = r.api.sync_status().await.unwrap()
    else {
        panic!("not syncing");
    };
    r.step(
        "",
        Request::StartHostedRemake {
            device_label: "Reading chair".into(),
            site: None,
            library_id,
        },
    )
    .await;
    site.approve();
    r.step(" (made anew)", Request::PollHostedLink).await;

    r.on(Api::open(dirs[2].path()).await.unwrap()).await;
    r.quietly(Request::StartHostedLink {
        device_label: "Kitchen".into(),
        site: Some(site_http.url()),
        server: Some(server_http.url()),
    })
    .await;
    r.step("", Request::AbandonHostedLink).await;
}

#[tokio::test]
async fn every_request_that_writes_emits_exactly_its_events() {
    let mut r = Run::new().await;
    items_copies_and_readings(&mut r).await;
    passages_notes_and_cards(&mut r).await;
    lists(&mut r).await;
    imports_and_files(&mut r).await;
    readers_and_previews(&mut r).await;
    shelves_and_attachments(&mut r).await;
    settings_and_notices(&mut r).await;
    the_book_store(&mut r).await;
    calibre_and_apple_books(&mut r).await;
    let reads = reads_tell_nothing(&mut r).await;
    assert!(reads > 100, "only {reads} read-only requests could be run");
    sync_requests(&mut r).await;
    hosted_requests(&mut r).await;

    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(GOLDEN);
    if std::env::var("UPDATE_GOLDEN").is_ok() {
        std::fs::write(&path, &r.golden).unwrap();
    } else {
        let recorded = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            recorded == r.golden,
            "the events requests emit changed; read the difference and re-record {GOLDEN} \
             with UPDATE_GOLDEN=1:\n{}",
            r.golden
        );
    }

    let names: BTreeSet<String> = request_names();
    let not_run: BTreeSet<&str> = NOT_RUN.iter().map(|(n, _)| *n).collect();
    let read_only: BTreeSet<&str> = READ_ONLY.iter().copied().collect();
    let mut unplaced = Vec::new();
    for name in &names {
        let places = [
            r.ran.contains(name),
            not_run.contains(name.as_str()),
            read_only.contains(name.as_str()),
        ];
        if places.iter().filter(|p| **p).count() != 1 {
            unplaced.push(format!(
                "{name} (run: {}, not run: {}, read-only: {})",
                places[0], places[1], places[2]
            ));
        }
    }
    assert!(
        unplaced.is_empty(),
        "each request must be run here, listed as not run with a reason, or listed as \
         read-only, and only one of these:\n{}",
        unplaced.join("\n")
    );
    for listed in r
        .ran
        .iter()
        .map(String::as_str)
        .chain(not_run)
        .chain(read_only)
    {
        assert!(names.contains(listed), "`{listed}` is not a request");
    }
    let _ = EventKindDto::Other;
}

/// Read-only requests too slow, or reaching outside the library, to run blind.
const NOT_READ_HERE: &[&str] = &[
    "VerifyGoogleKey",
    "Search",
    "CalibreLibrary",
    "WaitForEvents",
];

/// A value for a field of a read-only request, by its name, for a library of a few rows.
fn filler(field: &str, dir: &Path) -> Option<serde_json::Value> {
    use serde_json::json;
    Some(match field {
        "id" | "book_id" | "reading_id" | "note_id" | "highlight_id" | "list_id" | "copy_id"
        | "scale_id" | "file_id" => json!(1),
        "book_ids" | "note_ids" | "ids" => json!([1, 2]),
        "limit" => json!(10),
        "offset" | "preview" | "utc_offset_minutes" => json!(0),
        "since" | "until" | "after" | "filter" | "source" | "kind" | "library" | "cursor" => {
            serde_json::Value::Null
        }
        "query" | "selector" | "text" | "body" | "isbn" => json!("middlemarch"),
        "title" => json!("Middlemarch"),
        "key" | "prefix" => json!("reader.theme"),
        "name" => json!("Ten"),
        "today" | "from" => json!("2026-01-01"),
        "to" => json!("2026-12-31"),
        "sha256" => json!("0".repeat(64)),
        "path" | "root" | "mount" => json!(dir.display().to_string()),
        "paths" => json!([dir.display().to_string()]),
        "include_exported" => json!(true),
        "sort" => json!("title"),
        "scope" => json!("items"),
        "kinds" => serde_json::Value::Null,
        "timeout_ms" => json!(0),
        _ => return None,
    })
}

/// Runs every read-only request it can build, and checks that none writes an event.
async fn reads_tell_nothing(r: &mut Run) -> usize {
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/request_fields.txt"),
    )
    .unwrap();
    let mut ran = 0;
    for l in text.lines().skip(1) {
        let mut words = l.split_whitespace();
        let Some(name) = words.next() else { continue };
        if !READ_ONLY.contains(&name) || NOT_READ_HERE.contains(&name) {
            continue;
        }
        let mut params = serde_json::Map::new();
        let mut built = true;
        for field in words {
            match filler(field, r.tmp.path()) {
                Some(v) => {
                    params.insert(field.to_owned(), v);
                }
                None => built = false,
            }
        }
        let method: String = name
            .chars()
            .enumerate()
            .flat_map(|(i, c)| {
                let lower = c.to_ascii_lowercase();
                if c.is_ascii_uppercase() && i > 0 {
                    vec!['_', lower]
                } else {
                    vec![lower]
                }
            })
            .collect();
        let json = if params.is_empty() && built {
            serde_json::json!({ "method": method })
        } else {
            serde_json::json!({ "method": method, "params": params })
        };
        let Ok(request) = serde_json::from_value::<Request>(json) else {
            continue;
        };
        r.since().await;
        let _ = r.call(&request).await;
        let events = r.since().await;
        assert!(
            events.is_empty(),
            "{name} is listed as read-only but wrote {:#?}",
            events.iter().map(line).collect::<Vec<_>>()
        );
        ran += 1;
    }
    ran
}

/// Every request's name, from the recorded request fields.
fn request_names() -> BTreeSet<String> {
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/request_fields.txt"),
    )
    .unwrap();
    text.lines()
        .skip(1)
        .filter_map(|l| l.split_whitespace().next())
        .map(str::to_owned)
        .collect()
}

/// The feed as a frontend reads it: a cursor from `EventCursorNow`, a page after it, a wait that
/// ends with nothing, and an expired cursor answered with its own code and the oldest cursor.
#[tokio::test]
async fn the_feed_crosses_the_seam() {
    let r = Run::new().await;
    let now = match r.api.dispatch(Request::EventCursorNow).await {
        Ok(Response::Text(c)) => c,
        other => panic!("{other:?}"),
    };
    r.api.save_book(book("Middlemarch")).await.unwrap();
    let page = match r
        .api
        .dispatch(Request::EventsAfter {
            cursor: Some(now.clone()),
            limit: 10,
        })
        .await
    {
        Ok(Response::Events(p)) => p,
        other => panic!("{other:?}"),
    };
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0].kind, EventKindDto::ItemAdded);
    let json = serde_json::to_value(&page.events[0]).unwrap();
    assert_eq!(json["kind"], "item_added");
    assert_eq!(json["entity"], "item");
    assert!(json["ref"].is_null(), "{json}");
    assert_eq!(json["remote"], false);

    let waited = match r
        .api
        .dispatch(Request::WaitForEvents {
            cursor: Some(page.next.clone()),
            timeout_ms: 50,
        })
        .await
    {
        Ok(Response::Events(p)) => p,
        other => panic!("{other:?}"),
    };
    assert!(waited.events.is_empty());
    assert_eq!(waited.next, page.next);

    let (epoch, _) = now.split_once('.').unwrap();
    let ahead = format!("{epoch}.999999");
    let e = r
        .api
        .dispatch(Request::EventsAfter {
            cursor: Some(ahead),
            limit: 10,
        })
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::CursorExpired);
    let json = serde_json::to_value(&e).unwrap();
    assert_eq!(json["code"], "cursor_expired");
    assert!(
        json["detail"]["oldest"]
            .as_str()
            .is_some_and(|o| o.starts_with(epoch)),
        "{json}"
    );
    let e = r
        .api
        .dispatch(Request::EventsAfter {
            cursor: Some(now),
            limit: 0,
        })
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidInput);
}
