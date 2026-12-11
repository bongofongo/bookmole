//! Sync across the seam: two libraries, each its own data directory, syncing through a server on
//! a loopback port, driven by typed methods and by dispatch as a frontend would.

use bookmole::test_server::{HttpServer, RefusalCode, TestServer};
use bookmole::test_site::TestSite;
use bookmole_api::{
    Api, ApiError, BookDto, BookQueryDto, BooksAlikeDto, Call, CopyFormDto, DuplicateKindDto,
    EntitlementDto, EntryShowDto, EntrySortDto, ErrorCode, HostedLinkAbandonedDto, HostedLinkDto,
    HostedLinkStageDto, NewCopyDto, NewNoteDto, NoteFileNoticeKindDto, Outcome,
    PossibleDuplicatesDto, ReadingsAlikeDto, RecoveryCodeDto, Reply, Request, Response,
    SyncDevicesDto, SyncLibraryStatusDto, SyncRemovalDto, SyncStatusDto, TenureDto,
};

struct Device {
    api: Api,
    _dir: tempfile::TempDir,
}

async fn device() -> Device {
    let dir = tempfile::tempdir().unwrap();
    let api = Api::open(dir.path()).await.unwrap();
    Device { api, _dir: dir }
}

/// A call as a transport carries it: one line of JSON each way.
async fn wire(d: &Device, request: Request) -> Result<Response, ApiError> {
    let line = serde_json::to_string(&Call { id: 1, request }).unwrap();
    let reply = d.api.call(serde_json::from_str(&line).unwrap()).await;
    let reply: Reply = serde_json::from_str(reply.to_line().trim_end()).unwrap();
    match reply.outcome {
        Outcome::Ok { response } => Ok(response),
        Outcome::Error { error } => Err(error),
    }
}

async fn save(d: &Device, title: &str, isbn_13: &str) -> i64 {
    shelve(
        d,
        BookDto {
            title: Some(title.into()),
            authors: vec!["George Eliot".into()],
            isbn_13: Some(isbn_13.into()),
            ..Default::default()
        },
    )
    .await
}

/// A book with a copy of it, so the library's listing shows it.
async fn shelve(d: &Device, book: BookDto) -> i64 {
    let id = d.api.save_book(book).await.unwrap().id.unwrap();
    d.api
        .add_copy(NewCopyDto {
            book_id: id,
            form: Some(CopyFormDto::Print),
            tenure: TenureDto::Own,
            have_now: None,
            from_whom: None,
            app: None,
            location: None,
            started_at: None,
            due_at: None,
            note: None,
        })
        .await
        .unwrap();
    id
}

async fn titles(d: &Device) -> Vec<String> {
    let books = d
        .api
        .list_books(BookQueryDto {
            sort: Default::default(),
            filter: None,
            limit: 100,
            offset: 0,
        })
        .await
        .unwrap();
    let mut titles: Vec<String> = books.into_iter().filter_map(|b| b.title).collect();
    titles.sort();
    titles
}

async fn page_count(d: &Device, title: &str) -> Option<i64> {
    let found = d.api.resolve_books(title).await.unwrap();
    assert_eq!(found.len(), 1, "{title}: {found:?}");
    found[0].page_count
}

async fn converge(devices: &[&Device]) {
    let held = converge_holding(devices).await;
    assert!(held.is_empty(), "held: {held:?}");
}

/// Every device syncs in turn until a whole round moves nothing; what the last round held.
async fn converge_holding(devices: &[&Device]) -> Vec<String> {
    for _ in 0..6 {
        let (mut moved, mut held) = (false, Vec::new());
        for d in devices {
            let outcome = d.api.sync_now().await.unwrap();
            held.extend(outcome.held.into_iter().map(|row| row.collection));
            moved |= outcome.sent || outcome.received;
        }
        if !moved {
            return held;
        }
    }
    panic!("the devices kept sending changes");
}

fn code_of(result: Result<Response, ApiError>) -> ErrorCode {
    result.unwrap_err().code
}

fn recovery_code(result: Result<Response, ApiError>) -> RecoveryCodeDto {
    match result.unwrap() {
        Response::RecoveryCode(code) => code,
        other => panic!("{other:?}"),
    }
}

async fn set_pages(d: &Device, title: &str, pages: i64) {
    let id = d.api.resolve_books(title).await.unwrap()[0].id.unwrap();
    d.api
        .set_book_fields(
            id,
            BookDto {
                page_count: Some(pages),
                ..Default::default()
            },
        )
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_libraries_sync_through_the_api_and_one_leaves_and_joins_again() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let url = http.url();
    let (a, b) = (device().await, device().await);
    save(&a, "Middlemarch", "9780141439549").await;
    save(&b, "Romola", "9780140434705").await;

    assert_eq!(
        a.api.sync_status().await.unwrap(),
        SyncStatusDto::Off {
            hosted: None,
            keychain_items_left: None
        }
    );
    assert_eq!(
        code_of(wire(&a, Request::SyncNow).await),
        ErrorCode::SyncOff
    );
    let code = recovery_code(
        wire(
            &a,
            Request::CreateSyncLibrary {
                server: format!("{url}/"),
                device_label: "Study".into(),
            },
        )
        .await,
    );
    let SyncStatusDto::On {
        server: origin,
        device_label,
        last_problem,
        ..
    } = a.api.sync_status().await.unwrap()
    else {
        panic!("not on");
    };
    assert_eq!(
        (origin.as_str(), device_label.as_str()),
        (url.as_str(), "Study")
    );
    assert_eq!(last_problem, None);
    assert_eq!(
        code_of(
            wire(
                &a,
                Request::CreateSyncLibrary {
                    server: url.clone(),
                    device_label: "Study".into(),
                },
            )
            .await
        ),
        ErrorCode::SyncAlreadyOn
    );

    let joined = wire(
        &b,
        Request::JoinSyncLibrary {
            server: url.clone(),
            recovery_code: code.clone(),
            device_label: "Reading chair".into(),
        },
    )
    .await;
    assert_eq!(joined.unwrap(), Response::Unit);
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        assert_eq!(titles(d).await, ["Middlemarch", "Romola"]);
    }

    set_pages(&a, "Middlemarch", 880).await;
    set_pages(&b, "Romola", 592).await;
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        assert_eq!(page_count(d, "Middlemarch").await, Some(880));
        assert_eq!(page_count(d, "Romola").await, Some(592));
    }

    let requests = server.requests();
    assert_eq!(
        wire(&b, Request::LeaveSyncLibrary).await.unwrap(),
        Response::Unit
    );
    assert_eq!(server.requests(), requests);
    assert_eq!(
        wire(&b, Request::SyncStatus).await.unwrap(),
        Response::SyncStatus(SyncStatusDto::Off {
            hosted: None,
            keychain_items_left: None
        })
    );
    assert_eq!(titles(&b).await, ["Middlemarch", "Romola"]);
    for refused in [Request::SyncNow, Request::SyncRecoveryCode] {
        assert_eq!(code_of(wire(&b, refused).await), ErrorCode::SyncOff);
    }
    assert_eq!(
        wire(&b, Request::LeaveSyncLibrary).await.unwrap(),
        Response::Unit
    );

    save(&a, "Silas Marner", "9780141439754").await;
    converge(&[&a]).await;
    assert_eq!(titles(&b).await, ["Middlemarch", "Romola"]);

    let again = recovery_code(wire(&a, Request::SyncRecoveryCode).await);
    assert_eq!(again, code);
    b.api
        .join_sync_library(&url, &again, "Reading chair")
        .await
        .unwrap();
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        assert_eq!(titles(d).await, ["Middlemarch", "Romola", "Silas Marner"]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dispatch_and_the_typed_method_agree_on_sync_status() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let a = device().await;
    a.api
        .create_sync_library(&http.url(), "Study")
        .await
        .unwrap();
    a.api.sync_now().await.unwrap();
    let typed = a.api.sync_status().await.unwrap();
    assert!(matches!(typed, SyncStatusDto::On { log_position, .. } if log_position > 0));
    assert_eq!(
        a.api.dispatch(Request::SyncStatus).await.unwrap(),
        Response::SyncStatus(typed)
    );
}

/// The code crosses the wire where it must, and no `Debug` of a request, a response or a reply
/// that carries it shows it, nor any error about it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recovery_code_is_on_the_wire_only_where_it_must_be_and_never_in_debug() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let (a, b) = (device().await, device().await);
    let code = a
        .api
        .create_sync_library(&http.url(), "Study")
        .await
        .unwrap();
    let secret = code.expose().to_owned();
    let groups: Vec<&str> = secret.split('-').collect();
    assert!(groups.len() > 5, "{secret}");
    let shown = |text: &str| text.contains(&secret) || groups.iter().any(|g| text.contains(g));

    let join = Request::JoinSyncLibrary {
        server: http.url(),
        recovery_code: code.clone(),
        device_label: "Reading chair".into(),
    };
    let call = Call {
        id: 3,
        request: join.clone(),
    };
    let answer = Reply::ok(4, Response::RecoveryCode(code.clone()));
    for debug in [
        format!("{code:?}"),
        format!("{join:?}"),
        format!("{call:?}"),
        format!("{answer:?}"),
        format!("{:?}", a.api.sync_status().await.unwrap()),
    ] {
        assert!(!shown(&debug), "{debug}");
    }
    assert!(serde_json::to_string(&call).unwrap().contains(&secret));
    assert!(answer.to_line().contains(&secret));
    assert_eq!(
        serde_json::from_str::<RecoveryCodeDto>(&format!("\"{secret}\"")).unwrap(),
        code
    );

    let mistyped = RecoveryCodeDto::new(secret.replacen(groups[1], "UUUUU", 1));
    let refused = b
        .api
        .join_sync_library(&http.url(), &mistyped, "Reading chair")
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::SyncCodeInvalid);
    assert!(!shown(&refused.message), "{}", refused.message);
    assert!(!shown(&format!("{refused:?}")));
    assert_eq!(
        b.api.sync_status().await.unwrap(),
        SyncStatusDto::Off {
            hosted: None,
            keychain_items_left: None
        }
    );
}

/// Each failure a reader can act on arrives as its own code, and no message names the server's
/// address, a library or a device.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sync_failure_arrives_as_a_code_a_frontend_can_act_on() {
    let a = device().await;

    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let nowhere = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let unreachable = a
        .api
        .create_sync_library(&nowhere, "Study")
        .await
        .unwrap_err();
    assert_eq!(unreachable.code, ErrorCode::SyncUnreachable);
    assert!(
        !unreachable.message.contains("127.0.0.1"),
        "{unreachable:?}"
    );

    let with_password = "https://reader:hunter2@sync.example.test";
    let refused = a
        .api
        .create_sync_library(with_password, "Study")
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::InvalidInput);
    assert!(!refused.message.contains("hunter2"), "{refused:?}");

    let elsewhere = TestServer::default();
    let elsewhere = elsewhere.serve().unwrap();
    let here = TestServer::default();
    let here = here.serve().unwrap();
    let b = device().await;
    let code = b
        .api
        .create_sync_library(&elsewhere.url(), "Study")
        .await
        .unwrap();
    let SyncStatusDto::On { library_id, .. } = b.api.sync_status().await.unwrap() else {
        panic!("not on");
    };
    let unknown = a
        .api
        .join_sync_library(&here.url(), &code, "Reading chair")
        .await
        .unwrap_err();
    assert_eq!(unknown.code, ErrorCode::SyncNoSuchLibrary);
    for named in [library_id.as_str(), code.expose(), "127.0.0.1"] {
        assert!(!unknown.message.contains(named), "{unknown:?}");
    }
    assert_eq!(
        a.api.sync_status().await.unwrap(),
        SyncStatusDto::Off {
            hosted: None,
            keychain_items_left: None
        }
    );

    drop(elsewhere);
    let gone = b.api.sync_now().await.unwrap_err();
    assert_eq!(gone.code, ErrorCode::SyncUnreachable);
    let SyncStatusDto::On { last_problem, .. } = b.api.sync_status().await.unwrap() else {
        panic!("not on");
    };
    assert_eq!(
        last_problem.map(|p| p.code),
        Some(ErrorCode::SyncUnreachable)
    );

    b.api.leave_sync_library().await.unwrap();
    b.api
        .create_sync_library(&here.url(), "Study")
        .await
        .unwrap();
    let SyncStatusDto::On { last_problem, .. } = b.api.sync_status().await.unwrap() else {
        panic!("not on");
    };
    assert_eq!(last_problem, None, "a problem outlived leaving");
}

/// What one library holds, by kind of row.
#[derive(Debug, PartialEq, Eq)]
struct Counts {
    books: usize,
    copies: usize,
    readings: usize,
    highlights: usize,
    lists: usize,
    entries: usize,
    notes: usize,
    scales: usize,
}

async fn counts(d: &Device) -> Counts {
    let books = d.api.resolve_books("").await.unwrap();
    let (mut copies, mut readings, mut highlights) = (0, 0, 0);
    for book in &books {
        let id = book.id.unwrap();
        copies += d.api.copies_for_book(id).await.unwrap().len();
        readings += d.api.list_readings(id).await.unwrap().len();
        highlights += d.api.list_highlights(id).await.unwrap().len();
    }
    let lists = d.api.list_lists(Default::default(), 0).await.unwrap();
    let mut entries = 0;
    for list in &lists {
        entries += d
            .api
            .list_entries(list.id, EntryShowDto::All, EntrySortDto::Yours)
            .await
            .unwrap()
            .len();
    }
    Counts {
        books: books.len(),
        copies,
        readings,
        highlights,
        lists: lists.len(),
        entries,
        notes: d.api.list_notes(None, None, None).await.unwrap().len(),
        scales: d.api.rating_scales().await.unwrap().len(),
    }
}

/// Recorded behaviour, not wanted behaviour: a device that leaves and joins the same library
/// again is a new device whose rows the others have never seen, so every row with no natural
/// identity arrives twice, on every device. Books with an ISBN, their highlights, notes and
/// rating scales match up. A fix flips these counts.
/// Unlike leaving and joining again, moving to a library made anew keeps one copy of a book
/// without an ISBN on each device, and sends what the deleted library never took.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn devices_that_move_from_a_deleted_library_to_one_made_anew_double_nothing() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let (a, b) = (device().await, device().await);
    save(&a, "Middlemarch", "9780141439549").await;
    let felix = BookDto {
        title: Some("Felix Holt".into()),
        authors: vec!["George Eliot".into()],
        ..Default::default()
    };
    shelve(&a, felix).await;
    let code = a
        .api
        .create_sync_library(&http.url(), "Study")
        .await
        .unwrap();
    b.api
        .join_sync_library(&http.url(), &code, "Reading chair")
        .await
        .unwrap();
    converge(&[&a, &b]).await;
    let old = server.libraries();
    server.refuse_library(Some((old[0], RefusalCode::LibraryDeleted)));
    save(&b, "Romola", "9780140434705").await;
    assert_eq!(
        code_of(wire(&b, Request::SyncNow).await),
        ErrorCode::SyncLibraryDeleted
    );

    let code = recovery_code(
        wire(
            &a,
            Request::RemakeSyncLibrary {
                server: http.url(),
                device_label: "Study".into(),
                library_id: old[0].to_hex(),
                entitlement: None,
            },
        )
        .await,
    );
    let follow = |library_id: String| Request::FollowSyncLibrary {
        server: http.url(),
        recovery_code: code.clone(),
        device_label: "Reading chair".into(),
        library_id,
    };
    assert_eq!(
        wire(&b, follow(old[0].to_hex())).await.unwrap(),
        Response::Unit
    );
    assert_eq!(
        code_of(wire(&b, follow(old[0].to_hex())).await),
        ErrorCode::SyncLibraryChanged
    );
    let SyncStatusDto::On { library_id, .. } = b.api.sync_status().await.unwrap() else {
        panic!("b does not sync");
    };
    assert_eq!(
        code_of(wire(&b, follow(library_id)).await),
        ErrorCode::SyncAlreadyOn
    );
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        assert_eq!(titles(d).await, ["Felix Holt", "Middlemarch", "Romola"]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn known_rejoining_the_same_library_duplicates_rows_without_identity() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let (a, b) = (device().await, device().await);
    let middlemarch = save(&a, "Middlemarch", "9780141439549").await;
    let felix = a
        .api
        .save_book(BookDto {
            title: Some("Felix Holt".into()),
            authors: vec!["George Eliot".into()],
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap();
    for (book, text) in [
        (
            middlemarch,
            "Who can quit young lives after being long in company?",
        ),
        (
            felix,
            "There is no private life which has not been determined.",
        ),
    ] {
        a.api
            .create_highlight(book, text, None, None)
            .await
            .unwrap();
    }
    a.api
        .update_progress(middlemarch, Some(40), None)
        .await
        .unwrap();
    let list = a.api.create_list("To read", None).await.unwrap();
    a.api.add_to_list(list.id, middlemarch, None).await.unwrap();
    a.api.add_to_list(list.id, felix, None).await.unwrap();
    a.api
        .create_note(NewNoteDto {
            book_id: Some(middlemarch),
            body: "Dorothea and the key to all mythologies.".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let romola = save(&b, "Romola", "9780140434705").await;
    b.api.update_progress(romola, Some(12), None).await.unwrap();

    let code = a
        .api
        .create_sync_library(&http.url(), "Study")
        .await
        .unwrap();
    b.api
        .join_sync_library(&http.url(), &code, "Reading chair")
        .await
        .unwrap();
    converge(&[&a, &b]).await;
    let before = counts(&a).await;
    assert_eq!(counts(&b).await, before);

    b.api.leave_sync_library().await.unwrap();
    b.api
        .join_sync_library(&http.url(), &code, "Reading chair")
        .await
        .unwrap();
    converge(&[&a, &b]).await;
    let after = counts(&a).await;
    assert_eq!(counts(&b).await, after);
    assert_eq!(
        before,
        Counts {
            books: 3,
            copies: 2,
            readings: 2,
            highlights: 2,
            lists: 1,
            entries: 2,
            notes: 1,
            scales: 2,
        }
    );
    assert_eq!(
        after,
        Counts {
            books: 4,
            copies: 4,
            readings: 4,
            highlights: 3,
            lists: 2,
            entries: 4,
            notes: 1,
            scales: 2,
        }
    );
}

async fn duplicates(d: &Device) -> PossibleDuplicatesDto {
    match wire(d, Request::PossibleDuplicates).await.unwrap() {
        Response::PossibleDuplicates(found) => found,
        other => panic!("{other:?}"),
    }
}

fn is_empty(found: &PossibleDuplicatesDto) -> bool {
    found.copies.is_empty() && found.readings.is_empty() && found.books.is_empty()
}

/// After a rejoin, everything the notice lists is something the reader can fold away, and the
/// other device applies each fold with nothing held.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_rejoin_every_possible_duplicate_can_be_folded_away() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let (a, b) = (device().await, device().await);
    let middlemarch = save(&a, "Middlemarch", "9780141439549").await;
    a.api
        .update_progress(middlemarch, None, Some(true))
        .await
        .unwrap();
    let felix = a
        .api
        .save_book(BookDto {
            title: Some("Felix Holt".into()),
            authors: vec!["George Eliot".into()],
            openlibrary_key: Some("/works/OL1W".into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap();
    a.api
        .create_highlight(felix, "There is no private life.", None, None)
        .await
        .unwrap();

    let code = a
        .api
        .create_sync_library(&http.url(), "Study")
        .await
        .unwrap();
    b.api
        .join_sync_library(&http.url(), &code, "Reading chair")
        .await
        .unwrap();
    converge(&[&a, &b]).await;
    assert!(is_empty(&duplicates(&b).await));
    b.api.leave_sync_library().await.unwrap();
    b.api
        .join_sync_library(&http.url(), &code, "Reading chair")
        .await
        .unwrap();
    let first = b.api.sync_now().await.unwrap();
    assert_eq!(first.duplicates_arrived, Some(true));
    converge(&[&a, &b]).await;

    let found = duplicates(&a).await;
    assert_eq!(found.copies.len(), 1, "{found:?}");
    assert_eq!(found.readings.len(), 1, "{found:?}");
    assert_eq!(found.readings[0].alike, ReadingsAlikeDto::FinishedSameDay);
    assert_eq!(found.books.len(), 1, "{found:?}");
    assert_eq!(
        found.books[0].alike,
        [BooksAlikeDto::TitleAndAuthor, BooksAlikeDto::OpenLibraryId]
    );

    for _ in 0..4 {
        let found = duplicates(&a).await;
        if is_empty(&found) {
            break;
        }
        for g in &found.copies {
            let [keep, other] = g.copy_ids[..] else {
                panic!("{g:?}")
            };
            wire(&a, Request::MergeCopies { keep, other })
                .await
                .unwrap();
        }
        for g in &found.readings {
            let [keep, other] = g.reading_ids[..] else {
                panic!("{g:?}")
            };
            wire(&a, Request::MergeReadings { keep, other })
                .await
                .unwrap();
        }
        for g in &found.books {
            let [dst, src] = g.book_ids[..] else {
                panic!("{g:?}")
            };
            wire(&a, Request::MergeBooks { src, dst }).await.unwrap();
        }
        converge(&[&a, &b]).await;
    }
    for d in [&a, &b] {
        assert!(is_empty(&duplicates(d).await));
    }
    let folded = counts(&a).await;
    assert_eq!(counts(&b).await, folded);
    assert_eq!(
        (
            folded.books,
            folded.copies,
            folded.readings,
            folded.highlights
        ),
        (2, 1, 1, 1)
    );
}

/// A Felix Holt without an ISBN, told apart by `description`, with a finished reading, a
/// highlight, a reflection on that reading, a print copy and an entry in `list`.
async fn furnished_felix(d: &Device, description: &str, list: i64) -> i64 {
    let id = d
        .api
        .save_book(BookDto {
            title: Some("Felix Holt".into()),
            authors: vec!["George Eliot".into()],
            description: Some(description.into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap();
    d.api.update_progress(id, None, Some(true)).await.unwrap();
    d.api
        .create_highlight(id, &format!("Marked {description}."), None, None)
        .await
        .unwrap();
    d.api.open_reflection(id, None).await.unwrap();
    d.api
        .add_copy(NewCopyDto {
            book_id: id,
            form: Some(CopyFormDto::Print),
            tenure: TenureDto::Own,
            have_now: None,
            from_whom: None,
            app: None,
            location: None,
            started_at: None,
            due_at: None,
            note: None,
        })
        .await
        .unwrap();
    d.api.add_to_list(list, id, None).await.unwrap();
    id
}

/// The book on `d` whose description is `description`.
async fn felix_on(d: &Device, description: &str) -> i64 {
    let found = d.api.resolve_books("Felix Holt").await.unwrap();
    found
        .iter()
        .find(|b| b.description.as_deref() == Some(description))
        .and_then(|b| b.id)
        .unwrap_or_else(|| panic!("{description}: {found:?}"))
}

/// Two synced devices holding two Felix Holts, each furnished, and the list both are in.
async fn two_felixes(server: &TestServer) -> (HttpServer, Device, Device) {
    let http = server.serve().unwrap();
    let (a, b) = (device().await, device().await);
    let list = a.api.create_list("Eliot", None).await.unwrap().id;
    furnished_felix(&a, "the one", list).await;
    furnished_felix(&a, "the other", list).await;
    let code = a
        .api
        .create_sync_library(&http.url(), "Study")
        .await
        .unwrap();
    b.api
        .join_sync_library(&http.url(), &code, "Reading chair")
        .await
        .unwrap();
    converge(&[&a, &b]).await;
    (http, a, b)
}

async fn merge(d: &Device, src: i64, dst: i64) -> i64 {
    match wire(d, Request::MergeBooks { src, dst }).await.unwrap() {
        Response::MergeReport(report) => report.remains.unwrap(),
        other => panic!("{other:?}"),
    }
}

/// Both books' readings, highlights, reflections and copies under one book, and the book once in
/// the list. Both readings, finished the same day, and both copies stay and are listed as
/// possible duplicates: the reader folds those on their own.
async fn one_felix_with_everything(d: &Device) {
    let c = counts(d).await;
    assert_eq!(
        (
            c.books,
            c.readings,
            c.highlights,
            c.copies,
            c.entries,
            c.notes
        ),
        (1, 2, 2, 2, 1, 2),
        "{c:?}"
    );
    let found = duplicates(d).await;
    assert_eq!(
        (found.readings.len(), found.copies.len(), found.books.len()),
        (1, 1, 0),
        "{found:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_devices_folding_the_same_two_books_either_way_round_keep_one() {
    let server = TestServer::default();
    let (_http, a, b) = two_felixes(&server).await;
    let kept_on_a = merge(
        &a,
        felix_on(&a, "the other").await,
        felix_on(&a, "the one").await,
    )
    .await;
    let kept_on_b = merge(
        &b,
        felix_on(&b, "the one").await,
        felix_on(&b, "the other").await,
    )
    .await;
    let kept_on_a = a.api.get_book(kept_on_a).await.unwrap().unwrap();
    let kept_on_b = b.api.get_book(kept_on_b).await.unwrap().unwrap();
    assert_eq!(kept_on_a.description.as_deref(), Some("the one"));
    assert_eq!(kept_on_b.description.as_deref(), Some("the other"));
    converge(&[&a, &b]).await;
    let mut shown = Vec::new();
    for d in [&a, &b] {
        one_felix_with_everything(d).await;
        shown.push(
            d.api.resolve_books("Felix Holt").await.unwrap()[0]
                .description
                .clone(),
        );
    }
    assert_eq!(shown[0], shown[1], "one book, shown alike");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_devices_folding_the_same_two_books_the_same_way_round_keep_one() {
    let server = TestServer::default();
    let (_http, a, b) = two_felixes(&server).await;
    for d in [&a, &b] {
        merge(
            d,
            felix_on(d, "the other").await,
            felix_on(d, "the one").await,
        )
        .await;
    }
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        one_felix_with_everything(d).await;
        assert_eq!(
            d.api.resolve_books("Felix Holt").await.unwrap()[0]
                .description
                .as_deref(),
            Some("the one")
        );
    }
}

/// While one device folds, the other, not yet synced, sets the page count of the book folded
/// away and marks a passage in each book. All of it stays, on the one book, on both devices,
/// which shows the details the fold kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fold_on_one_device_while_the_other_edits_the_book_it_removes() {
    let server = TestServer::default();
    let (_http, a, b) = two_felixes(&server).await;
    merge(
        &a,
        felix_on(&a, "the other").await,
        felix_on(&a, "the one").await,
    )
    .await;
    set_pages_of(&b, felix_on(&b, "the other").await, 500).await;
    for description in ["the one", "the other"] {
        b.api
            .create_highlight(
                felix_on(&b, description).await,
                &format!("Marked later in {description}."),
                None,
                None,
            )
            .await
            .unwrap();
    }
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        let books = d.api.resolve_books("Felix Holt").await.unwrap();
        assert_eq!(books.len(), 1, "{books:?}");
        assert_eq!(books[0].description.as_deref(), Some("the one"));
        assert_eq!(books[0].page_count, Some(500));
        let mut marked: Vec<String> = d
            .api
            .list_highlights(books[0].id.unwrap())
            .await
            .unwrap()
            .into_iter()
            .map(|h| h.text)
            .filter(|t| t.starts_with("Marked later"))
            .collect();
        marked.sort();
        assert_eq!(
            marked,
            ["Marked later in the one.", "Marked later in the other."]
        );
    }
}

async fn set_pages_of(d: &Device, id: i64, pages: i64) {
    d.api
        .set_book_fields(
            id,
            BookDto {
                page_count: Some(pages),
                ..Default::default()
            },
        )
        .await
        .unwrap();
}

async fn borrow(d: &Device, book_id: i64) -> i64 {
    d.api
        .add_copy(NewCopyDto {
            book_id,
            form: Some(CopyFormDto::Print),
            tenure: TenureDto::Borrowed,
            have_now: None,
            from_whom: None,
            app: None,
            location: None,
            started_at: None,
            due_at: None,
            note: None,
        })
        .await
        .unwrap()
        .id
}

async fn copies_of_romola(d: &Device) -> Vec<i64> {
    let book = d.api.resolve_books("Romola").await.unwrap()[0].id.unwrap();
    let mut ids: Vec<i64> = d
        .api
        .copies_for_book(book)
        .await
        .unwrap()
        .into_iter()
        .filter(|c| c.tenure == TenureDto::Borrowed)
        .map(|c| c.id)
        .collect();
    ids.sort_unstable();
    ids
}

async fn marked(d: &Device) -> PossibleDuplicatesDto {
    match wire(d, Request::MarkedNotDuplicates).await.unwrap() {
        Response::PossibleDuplicates(found) => found,
        other => panic!("{other:?}"),
    }
}

async fn mark(d: &Device, ids: Vec<i64>) {
    let marked = wire(
        d,
        Request::MarkNotDuplicates {
            kind: DuplicateKindDto::Copies,
            ids,
        },
    )
    .await;
    assert_eq!(marked.unwrap(), Response::Unit);
}

/// Romola borrowed twice is two borrowings, not one recorded twice. Marked so on one device, the
/// pair leaves the listing on both; a third borrowing made elsewhere brings the whole group back,
/// and the device it arrives on is told; both devices marking the three at once keep them out;
/// taking the marks back lists them again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn copies_marked_as_not_duplicates_stay_out_of_the_listing_on_every_device() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let (a, b) = (device().await, device().await);
    let romola = save(&a, "Romola", "9780140434705").await;
    borrow(&a, romola).await;
    borrow(&a, romola).await;
    let code = a
        .api
        .create_sync_library(&http.url(), "Study")
        .await
        .unwrap();
    b.api
        .join_sync_library(&http.url(), &code, "Reading chair")
        .await
        .unwrap();
    converge(&[&a, &b]).await;
    assert_eq!(duplicates(&b).await.copies.len(), 1);

    mark(&a, copies_of_romola(&a).await).await;
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        assert!(is_empty(&duplicates(d).await));
        assert_eq!(marked(d).await.copies.len(), 1);
    }

    let on_b = b.api.resolve_books("Romola").await.unwrap()[0].id.unwrap();
    borrow(&b, on_b).await;
    b.api.sync_now().await.unwrap();
    assert_eq!(
        a.api.sync_now().await.unwrap().duplicates_arrived,
        Some(true)
    );
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        let found = duplicates(d).await;
        assert_eq!(found.copies.len(), 1, "{found:?}");
        assert_eq!(found.copies[0].copy_ids.len(), 3);
    }

    for d in [&a, &b] {
        mark(d, copies_of_romola(d).await).await;
    }
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        assert!(is_empty(&duplicates(d).await));
    }

    let taken_back = wire(
        &b,
        Request::UnmarkNotDuplicates {
            kind: DuplicateKindDto::Copies,
            ids: copies_of_romola(&b).await,
        },
    )
    .await;
    assert_eq!(taken_back.unwrap(), Response::Bool(true));
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        assert_eq!(duplicates(d).await.copies[0].copy_ids.len(), 3);
        assert!(is_empty(&marked(d).await));
    }
}

/// A book's file across the seam: it goes up with a sync, arrives only when asked for, and a copy
/// is let go only where the server holds it. A server asking to wait arrives as `rate_limited`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_book_file_moves_between_libraries_through_the_api() {
    use bookmole_api::{
        DropOutcomeDto, FileHomeDto, FileTransferKindDto, FilesPausedDto, PresenceDto,
    };

    let server = TestServer::default();
    server.offer_files(true);
    let http = server.serve().unwrap();
    let url = http.url();
    let (a, b) = (device().await, device().await);
    let Ok(Response::FileSync(off)) = wire(&a, Request::StoredFileSync { book_id: None }).await
    else {
        panic!("a file listing");
    };
    assert_eq!(off.paused, Some(FilesPausedDto::SyncOff));
    let book = save(&a, "Middlemarch", "9780141439549").await;
    for d in [&a, &b] {
        wire(
            d,
            Request::SetFileHome {
                home: FileHomeDto::Bookmole,
            },
        )
        .await
        .unwrap();
    }
    let code = recovery_code(
        wire(
            &a,
            Request::CreateSyncLibrary {
                server: url.clone(),
                device_label: "Study".into(),
            },
        )
        .await,
    );
    wire(
        &b,
        Request::JoinSyncLibrary {
            server: url.clone(),
            recovery_code: code,
            device_label: "Reading chair".into(),
        },
    )
    .await
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("Middlemarch.epub");
    std::fs::write(&src, b"Middlemarch").unwrap();
    wire(
        &a,
        Request::AddStoredFile {
            book_id: book,
            path: src.display().to_string(),
        },
    )
    .await
    .unwrap();

    server.refuse_files(Some((429, "rate_limited")));
    let Ok(Response::SyncOutcome(waited)) = wire(&a, Request::SyncNow).await else {
        panic!("a sync outcome");
    };
    let files = waited.files.expect("files move here");
    assert_eq!(
        files.failed.map(|e| e.code),
        Some(ErrorCode::RateLimited),
        "a request to wait is temporary"
    );
    assert_eq!(files.stopped, None);
    server.refuse_files(None);
    let Ok(Response::SyncOutcome(sent)) = wire(&a, Request::SyncNow).await else {
        panic!("a sync outcome");
    };
    assert!(sent.files.unwrap().sent);

    wire(&b, Request::SyncNow).await.unwrap();
    let Ok(Response::FileSync(listed)) = wire(&b, Request::StoredFileSync { book_id: None }).await
    else {
        panic!("a file listing");
    };
    assert_eq!(listed.paused, None);
    let [elsewhere] = listed.files.as_slice() else {
        panic!("{listed:?}");
    };
    assert_eq!(elsewhere.file.presence, PresenceDto::NotHere);
    assert_eq!(elsewhere.transfer.kind, FileTransferKindDto::Idle);

    let Ok(Response::FetchedFile(fetched)) = wire(
        &b,
        Request::FetchStoredFile {
            file_id: elsewhere.file.id,
        },
    )
    .await
    else {
        panic!("a fetch");
    };
    let here = fetched.file.expect("fetched now");
    assert_eq!(std::fs::read(here.path.unwrap()).unwrap(), b"Middlemarch");

    let Ok(Response::DroppedCopy(dropped)) = wire(
        &b,
        Request::DropStoredFileCopy {
            file_id: elsewhere.file.id,
        },
    )
    .await
    else {
        panic!("a drop");
    };
    assert_eq!(dropped, DropOutcomeDto::Dropped);
    assert_eq!(
        code_of(wire(&b, Request::FetchStoredFile { file_id: 9_999 }).await),
        ErrorCode::NotFound
    );
}

async fn devices_of(d: &Device) -> SyncDevicesDto {
    match wire(d, Request::SyncDevices).await.unwrap() {
        Response::SyncDevices(devices) => devices,
        other => panic!("{other:?}"),
    }
}

/// A library created with an entitlement, its devices listed by name, renamed from another
/// device, and one removed: the removed device's syncs say so, and rejoining sends what it wrote.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_library_created_with_an_entitlement_lists_names_and_removes_its_devices() {
    let token = "bme1.a-token-the-operator-issued";
    let server = TestServer::default();
    server.require_entitlement(token);
    server.offer_removal(true);
    let http = server.serve().unwrap();
    let url = http.url();
    let (a, b) = (device().await, device().await);
    save(&a, "Middlemarch", "9780141439549").await;

    let create = |entitlement: &str| Request::CreateSyncLibraryWithEntitlement {
        server: url.clone(),
        device_label: "Study".into(),
        entitlement: EntitlementDto::new(entitlement),
    };
    assert_eq!(
        code_of(wire(&a, create("bme1.not-one")).await),
        ErrorCode::SyncEntitlementRefused
    );
    let code = recovery_code(wire(&a, create(token)).await);
    assert!(
        !format!("{:?}", create(token)).contains(token),
        "a request's Debug never shows the token"
    );
    assert_eq!(
        wire(
            &b,
            Request::JoinSyncLibrary {
                server: url.clone(),
                recovery_code: code.clone(),
                device_label: "Reading chair".into(),
            },
        )
        .await
        .unwrap(),
        Response::Unit
    );
    converge(&[&a, &b]).await;

    let listed = devices_of(&a).await;
    let chair = listed
        .devices
        .iter()
        .find(|d| d.name.as_deref() == Some("Reading chair"))
        .unwrap()
        .clone();
    assert!(!chair.this_device && !chair.removed);
    assert_eq!(
        wire(
            &a,
            Request::RenameSyncDevice {
                device: chair.id.clone(),
                name: "Armchair".into(),
            },
        )
        .await
        .unwrap(),
        Response::Unit
    );
    converge(&[&a, &b]).await;
    let SyncStatusDto::On { device_label, .. } = b.api.sync_status().await.unwrap() else {
        panic!("not on");
    };
    assert_eq!(device_label, "Armchair");

    save(&b, "Romola", "9780140434705").await;
    let Response::SyncRemoval(SyncRemovalDto::Other { devices }) = wire(
        &a,
        Request::RemoveSyncDevice {
            device: chair.id.clone(),
        },
    )
    .await
    .unwrap() else {
        panic!("another device is removed");
    };
    assert!(
        devices
            .devices
            .iter()
            .any(|d| d.id == chair.id && d.removed)
    );
    assert_eq!(
        code_of(wire(&b, Request::SyncNow).await),
        ErrorCode::SyncDeviceRemoved
    );
    assert_eq!(
        code_of(
            wire(
                &a,
                Request::RemoveSyncDevice {
                    device: "0123456789abcdef0123456789abcdef".into(),
                },
            )
            .await
        ),
        ErrorCode::NotFound
    );
    assert_eq!(
        wire(
            &b,
            Request::RejoinSyncLibrary {
                recovery_code: code.clone(),
            },
        )
        .await
        .unwrap(),
        Response::Unit
    );
    converge(&[&a, &b]).await;
    assert_eq!(titles(&a).await, ["Middlemarch", "Romola"]);
    let Response::Text(name) = wire(&a, Request::DefaultSyncDeviceName).await.unwrap() else {
        panic!("a name");
    };
    assert!(!name.trim().is_empty());
}

/// A server that does not tell a library's status answers so, and takes no renewal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_without_status_says_so() {
    let token = "bme1.a-token-the-operator-issued";
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let a = device().await;
    recovery_code(
        wire(
            &a,
            Request::CreateSyncLibrary {
                server: http.url(),
                device_label: "Study".into(),
            },
        )
        .await,
    );
    assert_eq!(
        wire(&a, Request::SyncLibraryStatus).await.unwrap(),
        Response::SyncLibraryStatus(SyncLibraryStatusDto::NotOffered)
    );
    assert_eq!(
        code_of(
            wire(
                &a,
                Request::PresentSyncEntitlement {
                    entitlement: EntitlementDto::new(token),
                },
            )
            .await
        ),
        ErrorCode::SyncNotOffered
    );
}

/// A note too long for the server is listed with its book, the sync that held it back says when
/// it ended, and the note is sent once shortened.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_note_too_long_to_sync_is_listed_with_its_book() {
    let server = TestServer::default();
    server.max_batch_bytes(8 << 10);
    let http = server.serve().unwrap();
    let a = device().await;
    let middlemarch = save(&a, "Middlemarch", "9780141439549").await;
    let note = a
        .api
        .create_note(NewNoteDto {
            book_id: Some(middlemarch),
            title: Some("Prelude".into()),
            body: "Who that cares much to know the history of man. ".repeat(400),
            ..Default::default()
        })
        .await
        .unwrap()
        .id;
    a.api
        .create_sync_library(&http.url(), "Study")
        .await
        .unwrap();
    let outcome = a.api.sync_now().await.unwrap();
    assert!(outcome.sent, "{outcome:?}");

    let Response::SyncRowsTooLarge(rows) = wire(&a, Request::SyncRowsTooLarge).await.unwrap()
    else {
        panic!("not the held rows");
    };
    assert_eq!(Some(rows.clone()), outcome.too_large);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].field, "body");
    assert_eq!(rows[0].note.as_ref().map(|n| n.id), Some(note));
    let book = rows[0].book.clone().unwrap();
    assert_eq!(
        (book.id, book.title.as_deref()),
        (middlemarch, Some("Middlemarch"))
    );
    let SyncStatusDto::On {
        last_sync_at,
        last_sync_succeeded,
        last_succeeded_at,
        ..
    } = a.api.sync_status().await.unwrap()
    else {
        panic!("sync is not on");
    };
    assert!(last_sync_at.is_some());
    assert_eq!(last_sync_succeeded, Some(true));
    assert_eq!(last_succeeded_at, last_sync_at);

    a.api
        .update_note_body(note, "Who that cares much")
        .await
        .unwrap();
    let outcome = a.api.sync_now().await.unwrap();
    assert!(outcome.sent, "{outcome:?}");
    assert_eq!(outcome.too_large, Some(Vec::new()));
    assert_eq!(
        wire(&a, Request::SyncRowsTooLarge).await.unwrap(),
        Response::SyncRowsTooLarge(Vec::new())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_note_s_file_kept_over_another_device_s_text_is_listed_until_dismissed() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let url = format!("{}/", http.url());
    let (a, b) = (device().await, device().await);
    let code = a.api.create_sync_library(&url, "Study").await.unwrap();
    b.api
        .join_sync_library(&url, &code, "Reading chair")
        .await
        .unwrap();
    let made = a
        .api
        .create_note(NewNoteDto {
            title: Some("Prelude".into()),
            body: "Who that cares much to know the history of man".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    a.api.sync_now().await.unwrap();
    let got = b.api.sync_now().await.unwrap();
    let written = got.note_files.expect("a file was written").written;
    assert_eq!(written.len(), 1);
    let path = b.api.note_path(written[0]).await.unwrap();
    std::fs::write(&path, "an edit made in another editor\n").unwrap();

    a.api
        .update_note_body(made.id, "Here and there is born a Saint Theresa")
        .await
        .unwrap();
    a.api.sync_now().await.unwrap();
    let got = b.api.sync_now().await.unwrap();
    let attention = got.note_files.expect("a file was kept").attention;
    assert_eq!(attention.len(), 1);
    assert_eq!(attention[0].kind, NoteFileNoticeKindDto::Conflict);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "an edit made in another editor\n"
    );

    let Ok(Response::NoteFileNotices(listed)) = wire(&b, Request::NoteFileNotices).await else {
        panic!("not listed");
    };
    assert_eq!(listed, attention);
    assert_eq!(b.api.note_file_notices().await.unwrap(), listed);
    assert_eq!(
        wire(&b, Request::DismissNoteFileNotice { id: listed[0].id })
            .await
            .unwrap(),
        Response::Unit
    );
    assert!(b.api.note_file_notices().await.unwrap().is_empty());
    assert_eq!(
        code_of(wire(&b, Request::DismissNoteFileNotice { id: listed[0].id }).await),
        ErrorCode::NotFound
    );
}

/// Automatic sync across the wire: due at open, then not due until the schedule says, and off
/// for this device alone once turned off.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sync_if_due_runs_once_and_then_says_when() {
    use bookmole_api::{SyncDueDto, SyncIfDueDto, SyncScheduleDto};

    let server = TestServer::default();
    let http = server.serve().unwrap();
    let a = device().await;
    assert_eq!(
        wire(&a, Request::SyncIfDue).await.unwrap(),
        Response::SyncIfDue(SyncIfDueDto::Off)
    );
    assert_eq!(
        wire(&a, Request::SyncSchedule).await.unwrap_err().code,
        ErrorCode::SyncOff
    );
    save(&a, "Middlemarch", "9780141439549").await;
    a.api
        .create_sync_library(&http.url(), "Study")
        .await
        .unwrap();
    let Response::SyncIfDue(SyncIfDueDto::Ran { outcome }) =
        wire(&a, Request::SyncIfDue).await.unwrap()
    else {
        panic!("due at open");
    };
    assert!(outcome.sent);
    let Response::SyncIfDue(SyncIfDueDto::NotDue { next_at, why }) =
        wire(&a, Request::SyncIfDue).await.unwrap()
    else {
        panic!("not due again at once");
    };
    assert_eq!(why, SyncDueDto::Idle);
    let Response::SyncSchedule(schedule) = wire(&a, Request::SyncSchedule).await.unwrap() else {
        panic!("a schedule");
    };
    assert_eq!(schedule, a.api.sync_schedule().await.unwrap());
    assert!(schedule.automatic && schedule.next_at == next_at && schedule.stopped_by.is_none());

    assert_eq!(
        wire(&a, Request::SetAutomaticSync { on: false })
            .await
            .unwrap(),
        Response::Unit
    );
    assert_eq!(
        wire(&a, Request::SyncIfDue).await.unwrap(),
        Response::SyncIfDue(SyncIfDueDto::Off)
    );
    let SyncScheduleDto {
        automatic, next_at, ..
    } = a.api.sync_schedule().await.unwrap();
    assert!(!automatic && next_at.is_none());
}

/// A frontend learns that a sync brought something in from a mark that moved, also when it was
/// not the one that asked for the sync.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_arrivals_mark_crosses_the_wire_and_moves_when_rows_arrive() {
    use bookmole_api::SyncArrivalsDto;

    let arrivals = async |d: &Device| match wire(d, Request::SyncArrivals).await.unwrap() {
        Response::SyncArrivals(arrivals) => arrivals,
        other => panic!("{other:?}"),
    };
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let (a, b) = (device().await, device().await);
    assert_eq!(
        arrivals(&a).await,
        SyncArrivalsDto {
            mark: None,
            at: None
        }
    );
    let code = a
        .api
        .create_sync_library(&http.url(), "Study")
        .await
        .unwrap();
    b.api
        .join_sync_library(&http.url(), &code, "Reading chair")
        .await
        .unwrap();
    converge(&[&a, &b]).await;
    let before = arrivals(&b).await;

    save(&a, "Middlemarch", "9780141439549").await;
    a.api.sync_now().await.unwrap();
    assert_eq!(arrivals(&b).await, before);
    assert!(b.api.sync_now().await.unwrap().received);
    let after = arrivals(&b).await;
    assert!(after.mark.is_some() && after.mark != before.mark);
    assert_eq!(after, b.api.sync_arrivals());
    b.api.sync_now().await.unwrap();
    assert_eq!(arrivals(&b).await, after);
}

/// A hosted link across the seam: the frontend gets the code and the page, polls until linked,
/// is answered the recovery code, and renews through the link; no polling code, grant or token
/// crosses the wire, and each refusal arrives as its own code.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hosted_link_crosses_the_wire_without_its_secrets() {
    let site = TestSite::default();
    site.pace(1, 600);
    let site_served = site.serve().unwrap();
    let server = TestServer::default();
    server.require_entitlement(&site.token());
    server.offer_files(true);
    let http = server.serve().unwrap();
    let a = device().await;
    let mut lines = Vec::new();
    let mut call = async |request: Request| {
        let line = serde_json::to_string(&Call { id: 1, request }).unwrap();
        let reply = a
            .api
            .call(serde_json::from_str(&line).unwrap())
            .await
            .to_line();
        lines.push(reply.clone());
        let reply: Reply = serde_json::from_str(reply.trim_end()).unwrap();
        match reply.outcome {
            Outcome::Ok { response } => Ok(response),
            Outcome::Error { error } => Err(error),
        }
    };

    assert_eq!(
        code_of(call(Request::PollHostedLink).await),
        ErrorCode::HostedNotLinked
    );
    assert_eq!(
        code_of(call(Request::RenewHostedLibrary).await),
        ErrorCode::SyncOff
    );
    assert_eq!(
        code_of(
            call(Request::StartHostedLink {
                device_label: "Study".into(),
                site: Some("http://site.example.test".into()),
                server: Some(http.url()),
            })
            .await
        ),
        ErrorCode::SyncNeedsHttps
    );
    let Response::HostedLinkStarted(started) = call(Request::StartHostedLink {
        device_label: "Study".into(),
        site: Some(site_served.url()),
        server: Some(http.url()),
    })
    .await
    .unwrap() else {
        panic!("not started");
    };
    assert_eq!(
        started.verification_uri,
        format!("{}/link", site_served.url())
    );
    assert_eq!(
        call(Request::PollHostedLink).await.unwrap(),
        Response::HostedLink(HostedLinkDto::Pending)
    );
    site.approve();
    let Response::HostedLink(HostedLinkDto::Linked { recovery_code }) =
        call(Request::PollHostedLink).await.unwrap()
    else {
        panic!("not linked");
    };
    assert_eq!(
        recovery_code.expose(),
        a.api.sync_recovery_code().await.unwrap().expose()
    );
    server.lapse();
    let Response::SyncStanding(standing) = call(Request::RenewHostedLibrary).await.unwrap() else {
        panic!("no standing");
    };
    assert!(standing.entitled);
    site.revoke();
    assert_eq!(
        code_of(call(Request::RenewHostedLibrary).await),
        ErrorCode::HostedLinkRevoked
    );
    for line in &lines {
        for secret in site.secrets() {
            assert!(!line.contains(&secret), "{secret} in {line}");
        }
    }
}

/// A status from a build without hosted links reads as one with none, and one with none is
/// written as before.
#[test]
fn a_status_without_a_hosted_link_reads_and_writes_as_before() {
    let off: SyncStatusDto = serde_json::from_str(r#"{"state":"off"}"#).unwrap();
    assert_eq!(
        off,
        SyncStatusDto::Off {
            hosted: None,
            keychain_items_left: None
        }
    );
    assert_eq!(serde_json::to_string(&off).unwrap(), r#"{"state":"off"}"#);
}

/// The sync status tells a hosted link before, during and after it, with the site's account
/// page; a second start is refused while one is under way; a relink with no site named goes to
/// the stored one, and abandoning it keeps the earlier link.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sync_status_tells_the_hosted_link_and_a_link_is_abandoned() {
    let site = TestSite::default();
    site.pace(1, 600);
    let site_served = site.serve().unwrap();
    let server = TestServer::default();
    server.require_entitlement(&site.token());
    let http = server.serve().unwrap();
    let a = device().await;
    let account_page = format!("{}/account", site_served.url());
    let start = || Request::StartHostedLink {
        device_label: "Study".into(),
        site: None,
        server: Some(http.url()),
    };
    let status = async || match wire(&a, Request::SyncStatus).await.unwrap() {
        Response::SyncStatus(
            SyncStatusDto::Off { hosted, .. } | SyncStatusDto::On { hosted, .. },
        ) => hosted,
        other => panic!("{other:?}"),
    };

    assert_eq!(status().await, None);
    assert_eq!(
        code_of(wire(&a, start()).await),
        ErrorCode::HostedSiteNeeded
    );
    let Response::HostedLinkStarted(started) = wire(
        &a,
        Request::StartHostedLink {
            device_label: "Study".into(),
            site: Some(site_served.url()),
            server: Some(http.url()),
        },
    )
    .await
    .unwrap() else {
        panic!("not started");
    };
    let hosted = status().await.unwrap();
    assert_eq!(hosted.site, site_served.url());
    assert_eq!(hosted.server, http.url());
    assert_eq!(hosted.account_page, account_page);
    assert_eq!(
        wire(&a, Request::HostedLinkDeviceLabel).await.unwrap(),
        Response::HostedLinkDeviceLabel(Some("Study".into()))
    );
    assert!(matches!(
        hosted.stage,
        Some(HostedLinkStageDto::Waiting { ref user_code, .. }) if *user_code == started.user_code
    ));
    assert_eq!(
        code_of(wire(&a, start()).await),
        ErrorCode::HostedLinkUnderWay
    );

    site.approve();
    for _ in 0..20 {
        match wire(&a, Request::PollHostedLink).await.unwrap() {
            Response::HostedLink(HostedLinkDto::Pending) => {}
            Response::HostedLink(HostedLinkDto::Linked { .. }) => break,
            other => panic!("{other:?}"),
        }
    }
    let Response::SyncStatus(SyncStatusDto::On {
        hosted: Some(hosted),
        ..
    }) = wire(&a, Request::SyncStatus).await.unwrap()
    else {
        panic!("not linked");
    };
    assert_eq!(hosted.stage, Some(HostedLinkStageDto::Linked));
    assert_eq!(hosted.account_page, account_page);

    site.revoke();
    let Response::HostedLinkStarted(_) = wire(&a, start()).await.unwrap() else {
        panic!("not started at the stored site");
    };
    assert_eq!(
        wire(&a, Request::AbandonHostedLink).await.unwrap(),
        Response::HostedLinkAbandoned(HostedLinkAbandonedDto {
            was_confirmed: false,
            account_page: Some(account_page),
        })
    );
    assert_eq!(
        status().await.and_then(|h| h.stage),
        Some(HostedLinkStageDto::Linked)
    );

    wire(&a, Request::LeaveSyncLibrary).await.unwrap();
    assert_eq!(status().await, None);
}

/// A paper on `d` with a print copy and a passage marked in it, given `doi` when there is one.
async fn paper(d: &Device, title: &str, isbn_13: Option<&str>, doi: Option<&str>) -> i64 {
    let id = d
        .api
        .save_book(BookDto {
            title: Some(title.into()),
            authors: vec!["George Eliot".into()],
            isbn_13: isbn_13.map(Into::into),
            ..Default::default()
        })
        .await
        .unwrap()
        .id
        .unwrap();
    // A provider's kind: one sent with the save would be the reader's say.
    d.api
        .engine()
        .storage()
        .enrich_book(
            id,
            &bookmole::Book {
                kind: Some("paper".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    d.api
        .add_copy(NewCopyDto {
            book_id: id,
            form: Some(CopyFormDto::Print),
            tenure: TenureDto::Own,
            have_now: None,
            from_whom: None,
            app: None,
            location: None,
            started_at: None,
            due_at: None,
            note: None,
        })
        .await
        .unwrap();
    d.api
        .create_highlight(id, &format!("Marked in {title}."), None, None)
        .await
        .unwrap();
    if let Some(doi) = doi {
        link(d, id, "doi", doi).await;
    }
    id
}

async fn link(d: &Device, book_id: i64, scheme: &str, value: &str) -> i64 {
    d.api
        .engine()
        .link_item_identifier(book_id, scheme, value)
        .await
        .unwrap()
}

/// Every identifier every book on `d` holds, as `scheme value`, sorted.
async fn identifiers_on(d: &Device) -> Vec<String> {
    let mut out = Vec::new();
    for book in d.api.resolve_books("").await.unwrap() {
        for i in d
            .api
            .engine()
            .item_identifiers(book.id.unwrap())
            .await
            .unwrap()
        {
            out.push(format!("{} {}", i.scheme, i.value));
        }
    }
    out.sort();
    out
}

/// `a` makes a library and `b`, holding what it holds already, joins it.
async fn join(http: &HttpServer, a: &Device, b: &Device) {
    let code = a
        .api
        .create_sync_library(&http.url(), "Study")
        .await
        .unwrap();
    b.api
        .join_sync_library(&http.url(), &code, "Reading chair")
        .await
        .unwrap();
}

/// The same paper made on two devices before they joined one library, found by its DOI as
/// written on each, is one book on both: both copies, both passages, the DOI once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_doi_on_two_devices_is_one_book_once_they_sync() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let (a, b) = (device().await, device().await);
    paper(&a, "Middlemarch", None, Some("10.5555/Middlemarch.1871")).await;
    paper(
        &b,
        "MIDDLEMARCH.",
        None,
        Some("https://doi.org/10.5555/middlemarch.1871"),
    )
    .await;
    join(&http, &a, &b).await;
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        let c = counts(d).await;
        assert_eq!((c.books, c.copies, c.highlights), (1, 2, 2), "{c:?}");
        assert_eq!(identifiers_on(d).await, ["doi 10.5555/middlemarch.1871"]);
        let book = &d.api.resolve_books("").await.unwrap()[0];
        assert_eq!(book.kind.as_deref(), Some("paper"));
        let found = duplicates(d).await;
        assert!(found.books.is_empty(), "{found:?}");
        assert_eq!(
            found.copies.len(),
            1,
            "two print copies of one book: {found:?}"
        );
    }
    assert_eq!(
        a.api.resolve_books("").await.unwrap()[0].title,
        b.api.resolve_books("").await.unwrap()[0].title
    );

    // Nothing more to do: another pass and another round of syncs change nothing.
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        assert!(!d.api.sync_now().await.unwrap().sent);
        assert_eq!(counts(d).await.books, 1);
    }
}

/// The same DOI given by the reader on two devices to books whose titles differ is not enough
/// to make them one: both stay, with everything they hold, listed as possible duplicates.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_doi_linked_on_two_devices_to_differently_titled_books_leaves_two_listed() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let (a, b) = (device().await, device().await);
    paper(&a, "Middlemarch", None, Some("10.5555/middlemarch.1871")).await;
    paper(
        &b,
        "Middlemarch, a study",
        None,
        Some("10.5555/middlemarch.1871"),
    )
    .await;
    join(&http, &a, &b).await;
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        let c = counts(d).await;
        assert_eq!((c.books, c.copies, c.highlights), (2, 2, 2), "{c:?}");
        assert_eq!(
            identifiers_on(d).await,
            [
                "doi 10.5555/middlemarch.1871",
                "doi 10.5555/middlemarch.1871"
            ]
        );
        let found = duplicates(d).await;
        assert_eq!(found.books.len(), 1, "{found:?}");
        assert!(
            found.books[0]
                .alike
                .contains(&BooksAlikeDto::SameIdentifier),
            "{found:?}"
        );
        assert_eq!(found.books[0].book_ids.len(), 2);
    }
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        assert!(!d.api.sync_now().await.unwrap().sent);
        assert_eq!(counts(d).await.books, 2);
    }
}

/// Two devices each save a provider's record of a paper whose DOI the reader gave a book under
/// another title. Each saved book is the record's, so once they sync they are one; the reader's
/// book stays apart and is listed beside it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_record_saved_on_two_devices_is_one_book_beside_the_reader_s_other_title() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let (a, b) = (device().await, device().await);
    let held = paper(
        &a,
        "Bulstrode's Bank and Its Failure",
        None,
        Some("10.5555/flag"),
    )
    .await;
    join(&http, &a, &b).await;
    converge(&[&a, &b]).await;
    let record = bookmole::ItemRecord::of(
        bookmole::ProviderId::Crossref,
        "doi:10.5555/flag".into(),
        bookmole::Book {
            title: Some("Provincial Life in Middlemarch".into()),
            kind: Some("paper".into()),
            ..Default::default()
        },
        Vec::new(),
        vec![("doi".into(), "10.5555/flag".into())],
    );
    for d in [&a, &b] {
        d.api.engine().save_item_record(&record).await.unwrap();
        assert_eq!(counts(d).await.books, 2);
    }
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        assert_eq!(
            titles(d).await,
            [
                "Bulstrode's Bank and Its Failure",
                "Provincial Life in Middlemarch"
            ]
        );
        assert_eq!(counts(d).await.books, 2);
        let found = duplicates(d).await;
        assert_eq!(found.books.len(), 1, "{found:?}");
        assert_eq!(found.books[0].alike, [BooksAlikeDto::SameIdentifier]);
    }
    assert!(a.api.get_book(held).await.unwrap().is_some());
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        assert!(!d.api.sync_now().await.unwrap().sent);
    }
}

/// The reader links one DOI on a book under one title and on a third book with the main title
/// alone on one device, and under another title on the other. Once they sync, the two titles
/// the reader gave stay apart on both devices: no book joins another through the third.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reader_linked_books_seen_on_two_devices_do_not_join_through_a_third() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let (a, b) = (device().await, device().await);
    paper(&a, "Middlemarch", None, None).await;
    join(&http, &a, &b).await;
    converge(&[&a, &b]).await;

    for (d, title) in [
        (&a, "Middlemarch: A Study of Provincial Life"),
        (&b, "Middlemarch: Bulstrode's Bank"),
    ] {
        let own = paper(d, title, None, None).await;
        link(d, own, "doi", "10.5555/chain").await;
        link(d, titled(d, "Middlemarch").await, "doi", "10.5555/chain").await;
        assert_eq!(counts(d).await.books, 2, "{title}");
    }
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        assert_eq!(
            titles(d).await,
            [
                "Middlemarch",
                "Middlemarch: A Study of Provincial Life",
                "Middlemarch: Bulstrode's Bank"
            ]
        );
        let found = duplicates(d).await;
        assert!(
            found
                .books
                .iter()
                .any(|g| g.book_ids.len() == 3 && g.alike.contains(&BooksAlikeDto::SameIdentifier)),
            "{found:?}"
        );
    }
}

/// Two books carrying ISBNs of different books stay two whatever DOI they share, and are listed
/// as possible duplicates on both devices.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_doi_on_books_with_different_isbns_is_left_as_two_and_listed() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let (a, b) = (device().await, device().await);
    paper(
        &a,
        "Middlemarch",
        Some("9780141439549"),
        Some("10.5555/one"),
    )
    .await;
    paper(&b, "Romola", Some("9780140434705"), Some("10.5555/one")).await;
    join(&http, &a, &b).await;
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        let c = counts(d).await;
        assert_eq!((c.books, c.copies, c.highlights), (2, 2, 2), "{c:?}");
        assert_eq!(
            identifiers_on(d).await,
            ["doi 10.5555/one", "doi 10.5555/one"]
        );
        let found = duplicates(d).await;
        assert_eq!(found.books.len(), 1, "{found:?}");
        assert_eq!(found.books[0].alike, [BooksAlikeDto::SameIdentifier]);
        assert_eq!(found.books[0].book_ids.len(), 2);
    }

    let ids = duplicates(&a).await.books[0].book_ids.clone();
    let marked = wire(
        &a,
        Request::MarkNotDuplicates {
            kind: DuplicateKindDto::Books,
            ids,
        },
    )
    .await;
    assert_eq!(marked.unwrap(), Response::Unit);
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        assert!(is_empty(&duplicates(d).await));
        assert_eq!(counts(d).await.books, 2);
    }
}

/// A book given the DOI another device's book already has becomes that book at the next sync.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_doi_given_later_makes_the_book_one_with_the_book_that_had_it() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let (a, b) = (device().await, device().await);
    paper(&a, "Middlemarch", None, Some("10.5555/middlemarch")).await;
    let on_b = paper(&b, "Middlemarch.", None, None).await;
    join(&http, &a, &b).await;
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        assert_eq!(counts(d).await.books, 2);
    }

    let remains = link(&b, on_b, "doi", "doi:10.5555/MIDDLEMARCH").await;
    assert_eq!(counts(&b).await.books, 1, "joined where it was linked");
    assert!(b.api.get_book(remains).await.unwrap().is_some());
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        let c = counts(d).await;
        assert_eq!((c.books, c.copies, c.highlights), (1, 2, 2), "{c:?}");
        assert_eq!(identifiers_on(d).await, ["doi 10.5555/middlemarch"]);
    }
}

/// One book has an arXiv id; the other has a DOI and that arXiv id. They are one book, holding
/// both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_arxiv_id_joins_books_and_keeps_every_identifier() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let (a, b) = (device().await, device().await);
    let on_a = paper(&a, "Middlemarch", None, None).await;
    link(&a, on_a, "arxiv", "arXiv:2401.00001v2").await;
    let on_b = paper(&b, "Middlemarch", None, Some("10.5555/middlemarch")).await;
    link(&b, on_b, "arxiv", "2401.00001").await;
    join(&http, &a, &b).await;
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        let c = counts(d).await;
        assert_eq!((c.books, c.copies, c.highlights), (1, 2, 2), "{c:?}");
        assert_eq!(
            identifiers_on(d).await,
            ["arxiv 2401.00001", "doi 10.5555/middlemarch"]
        );
    }
}

/// Both devices find the same pair at once, each before hearing of the other's finding: they
/// agree on one book and settle with nothing held, and linking the identifier again changes
/// nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_devices_joining_the_same_pair_agree_and_settle() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let (a, b) = (device().await, device().await);
    let on_a = paper(&a, "Middlemarch", None, None).await;
    let on_b = paper(&b, "MIDDLEMARCH", None, None).await;
    join(&http, &a, &b).await;
    converge(&[&a, &b]).await;
    let (b_on_a, a_on_b) = (other_than(&a, on_a).await, other_than(&b, on_b).await);
    for (d, x, y) in [(&a, on_a, b_on_a), (&b, a_on_b, on_b)] {
        link(d, x, "doi", "10.5555/same").await;
        link(d, y, "doi", "10.5555/same").await;
        assert_eq!(counts(d).await.books, 1);
    }
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        let c = counts(d).await;
        assert_eq!((c.books, c.copies, c.highlights), (1, 2, 2), "{c:?}");
        assert_eq!(identifiers_on(d).await, ["doi 10.5555/same"]);
        let id = d.api.resolve_books("").await.unwrap()[0].id.unwrap();
        assert_eq!(link(d, id, "doi", "10.5555/SAME").await, id);
    }
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        assert!(!d.api.sync_now().await.unwrap().sent);
    }
}

/// The one book on `d` that is not `id`.
async fn other_than(d: &Device, id: i64) -> i64 {
    let ids: Vec<i64> = d
        .api
        .resolve_books("")
        .await
        .unwrap()
        .iter()
        .filter_map(|b| b.id)
        .filter(|&other| other != id)
        .collect();
    assert_eq!(ids.len(), 1, "{ids:?}");
    ids[0]
}

/// The book on `d` titled `title`.
async fn titled(d: &Device, title: &str) -> i64 {
    let found = d.api.resolve_books(title).await.unwrap();
    found
        .iter()
        .find(|b| b.title.as_deref() == Some(title))
        .and_then(|b| b.id)
        .unwrap_or_else(|| panic!("{title}: {found:?}"))
}

/// Two books, each read, on one list with a note, written about and marked, are made one where
/// the reader links their DOI, at once and with nothing held: what the reader gave either book
/// wins over a provider's, the list keeps the earlier place and both notes, and both devices end
/// alike.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_join_keeps_the_readers_values_and_everything_of_both_books() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let (a, b) = (device().await, device().await);
    join(&http, &a, &b).await;
    let list = a.api.create_list("Eliot", None).await.unwrap().id;
    let x = paper(&a, "Middlemarch", None, None).await;
    a.api
        .set_book_fields(
            x,
            BookDto {
                title: Some("Middlemarch".into()),
                kind: Some("book".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    a.api.update_progress(x, Some(10), None).await.unwrap();
    a.api.add_to_list(list, x, Some("first")).await.unwrap();
    a.api
        .create_note(NewNoteDto {
            book_id: Some(x),
            body: "Dorothea's ardour.".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    converge(&[&a, &b]).await;

    let y = paper(&b, "MIDDLEMARCH", None, None).await;
    b.api
        .engine()
        .storage()
        .enrich_book(
            y,
            &bookmole::Book {
                kind: Some("paper".into()),
                page_count: Some(12),
                ..Default::default()
            },
            Some(bookmole::Source::OpenLibrary),
        )
        .await
        .unwrap();
    b.api.update_progress(y, Some(20), None).await.unwrap();
    b.api.add_to_list(list, y, Some("second")).await.unwrap();
    b.api
        .create_note(NewNoteDto {
            book_id: Some(y),
            body: "Lydgate's ambition.".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    converge(&[&a, &b]).await;

    let x_on_b = titled(&b, "Middlemarch").await;
    link(&b, y, "doi", "10.5555/middlemarch").await;
    let remains = link(&b, x_on_b, "doi", "10.5555/middlemarch").await;
    let c = counts(&b).await;
    assert_eq!(
        (
            c.books,
            c.copies,
            c.readings,
            c.highlights,
            c.entries,
            c.notes
        ),
        (1, 2, 2, 2, 1, 2),
        "made one where it was linked: {c:?}"
    );
    let readings = b.api.list_readings(remains).await.unwrap();
    let open = |r: &&bookmole_api::ReadingDto| r.status == bookmole_api::ReadingStateDto::Reading;
    assert_eq!(readings.iter().filter(open).count(), 1, "one open reading");
    assert!(b.api.sync_now().await.unwrap().held.is_empty());

    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        let c = counts(d).await;
        assert_eq!(
            (
                c.books,
                c.copies,
                c.readings,
                c.highlights,
                c.entries,
                c.notes
            ),
            (1, 2, 2, 2, 1, 2),
            "{c:?}"
        );
        let book = &d.api.resolve_books("").await.unwrap()[0];
        assert_eq!(book.title.as_deref(), Some("Middlemarch"));
        assert_eq!(book.kind.as_deref(), Some("book"));
        assert_eq!(book.page_count, Some(12));
        let id = book.id.unwrap();
        let sources = d.api.field_provenance(id).await.unwrap();
        for field in ["title", "kind"] {
            assert!(
                sources
                    .iter()
                    .any(|f| f.field == field && f.source == "user"),
                "{field}: {sources:?}"
            );
        }
        let entries = d
            .api
            .list_entries(list, EntryShowDto::All, EntrySortDto::Yours)
            .await
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            (entries[0].position, entries[0].note.as_deref()),
            (0, Some("first\n\nsecond")),
            "the earlier place, and both notes as a fold by hand keeps them"
        );
    }
}

/// One device removes a book while the other, not yet told, makes it one with another by their
/// DOI: the book that remains stays in the library on both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_crossing_a_join_leaves_the_joined_book_in_the_library() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let (a, b) = (device().await, device().await);
    paper(&a, "Middlemarch", None, None).await;
    let y = paper(&a, "MIDDLEMARCH", None, None).await;
    join(&http, &a, &b).await;
    converge(&[&a, &b]).await;

    a.api.remove_book(y).await.unwrap();
    for title in ["Middlemarch", "MIDDLEMARCH"] {
        let id = titled(&b, title).await;
        link(&b, id, "doi", "10.5555/middlemarch").await;
    }
    assert_eq!(counts(&b).await.books, 1);
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        let c = counts(d).await;
        assert_eq!((c.books, c.copies, c.highlights), (1, 2, 2), "{c:?}");
    }
}

/// Recorded behaviour, not wanted behaviour: one device sees two books share a DOI and the other
/// sees one of them share an arXiv id with a third, each before hearing of the other. Each join
/// is right on what its device saw, but the joins chain into one book, though the first and the
/// third carry different ISBNs, and one of the ISBNs is lost. Folds a reader makes by hand on
/// two devices meet the same way. A fix flips these counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn known_joins_made_apart_on_two_devices_chain_books_with_different_isbns() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let (a, b) = (device().await, device().await);
    paper(&a, "Middlemarch", Some("9780141439549"), None).await;
    paper(&a, "Middlemarch.", None, None).await;
    paper(&a, "MIDDLEMARCH", Some("9780140434705"), None).await;
    join(&http, &a, &b).await;
    converge(&[&a, &b]).await;

    for title in ["Middlemarch", "Middlemarch."] {
        let id = titled(&a, title).await;
        link(&a, id, "doi", "10.5555/middlemarch").await;
    }
    for title in ["Middlemarch.", "MIDDLEMARCH"] {
        let id = titled(&b, title).await;
        link(&b, id, "arxiv", "2401.00001").await;
    }
    assert_eq!((counts(&a).await.books, counts(&b).await.books), (2, 2));
    converge(&[&a, &b]).await;
    let mut isbns = Vec::new();
    for d in [&a, &b] {
        let books = d.api.resolve_books("").await.unwrap();
        assert_eq!(books.len(), 1, "{books:?}");
        isbns.push(books[0].isbn_13.clone());
        assert_eq!(counts(d).await.highlights, 3);
    }
    assert_eq!(isbns[0], isbns[1]);
    assert!(isbns[0].is_some());
}

/// Recorded behaviour, not wanted behaviour: the same race as
/// `known_joins_made_apart_on_two_devices_chain_books_with_different_isbns`, with folds the
/// reader makes by hand. A fix flips these counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn known_folds_made_apart_on_two_devices_chain_books_with_different_isbns() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let (a, b) = (device().await, device().await);
    paper(&a, "Middlemarch", Some("9780141439549"), None).await;
    paper(&a, "Middlemarch, a study", None, None).await;
    paper(&a, "Romola", Some("9780140434705"), None).await;
    join(&http, &a, &b).await;
    converge(&[&a, &b]).await;

    merge(
        &a,
        titled(&a, "Middlemarch, a study").await,
        titled(&a, "Middlemarch").await,
    )
    .await;
    merge(
        &b,
        titled(&b, "Romola").await,
        titled(&b, "Middlemarch, a study").await,
    )
    .await;
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        let books = d.api.resolve_books("").await.unwrap();
        assert_eq!(books.len(), 1, "{books:?}");
        assert_eq!(counts(d).await.highlights, 3);
    }
}

/// One device joins a book it made, with a note, into one both devices hold, by their DOI;
/// the other, not yet told, removes the book they both held. The joined book stays in the
/// library on both, with the note, whichever device syncs first; removed again by a reader who
/// knows of the join, it stays removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_not_knowing_of_a_join_never_hides_the_book_joined_into_it() {
    for remover_first in [true, false] {
        let server = TestServer::default();
        let http = server.serve().unwrap();
        let (a, b) = (device().await, device().await);
        let on_a = paper(&a, "Middlemarch", None, None).await;
        join(&http, &a, &b).await;
        converge(&[&a, &b]).await;

        let g = paper(&b, "MIDDLEMARCH", None, None).await;
        b.api
            .create_note(NewNoteDto {
                book_id: Some(g),
                body: "Dorothea's ardour.".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        link(
            &b,
            titled(&b, "Middlemarch").await,
            "doi",
            "10.5555/middlemarch",
        )
        .await;
        link(&b, g, "doi", "10.5555/middlemarch").await;
        a.api.remove_book(on_a).await.unwrap();
        let order: [&Device; 2] = if remover_first { [&a, &b] } else { [&b, &a] };
        converge(&order).await;
        for d in [&a, &b] {
            let c = counts(d).await;
            assert_eq!(
                (c.books, c.notes, c.highlights),
                (1, 1, 2),
                "remover first {remover_first}: {c:?}"
            );
        }

        let joined = a.api.resolve_books("").await.unwrap()[0].id.unwrap();
        a.api.remove_book(joined).await.unwrap();
        converge(&order).await;
        converge(&order).await;
        for d in [&a, &b] {
            assert_eq!(counts(d).await.books, 0, "removed knowing of the join");
        }
    }
}

/// The same with a fold a reader makes by hand on a third device.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_not_knowing_of_a_fold_on_a_third_device_is_undone() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let (a, b, c) = (device().await, device().await, device().await);
    let on_a = paper(&a, "Middlemarch", None, None).await;
    let code = a
        .api
        .create_sync_library(&http.url(), "Study")
        .await
        .unwrap();
    for (d, name) in [(&b, "Reading chair"), (&c, "Garden")] {
        d.api
            .join_sync_library(&http.url(), &code, name)
            .await
            .unwrap();
    }
    converge(&[&a, &b, &c]).await;

    let g = paper(&c, "Middlemarch, notes", None, None).await;
    merge(&c, g, titled(&c, "Middlemarch").await).await;
    a.api.remove_book(on_a).await.unwrap();
    converge(&[&a, &b, &c]).await;
    for d in [&a, &b, &c] {
        let n = counts(d).await;
        assert_eq!((n.books, n.highlights), (1, 2), "{n:?}");
    }
    let joined = b.api.resolve_books("").await.unwrap()[0].id.unwrap();
    b.api.remove_book(joined).await.unwrap();
    converge(&[&a, &b, &c]).await;
    converge(&[&a, &b, &c]).await;
    for d in [&a, &b, &c] {
        assert_eq!(counts(d).await.books, 0);
    }
}

/// Recorded behaviour, not wanted behaviour: one device removes two books; the other, not yet
/// told, joins them by a DOI. The joined book comes back to the library once, on both devices;
/// removed again, it stays removed. The rule cannot tell one half removed from both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn known_a_join_of_books_both_removed_elsewhere_brings_them_back_once() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let (a, b) = (device().await, device().await);
    let one = paper(&a, "Middlemarch", None, None).await;
    let other = paper(&a, "MIDDLEMARCH", None, None).await;
    join(&http, &a, &b).await;
    converge(&[&a, &b]).await;

    a.api.remove_book(one).await.unwrap();
    a.api.remove_book(other).await.unwrap();
    for title in ["Middlemarch", "MIDDLEMARCH"] {
        let id = titled(&b, title).await;
        link(&b, id, "doi", "10.5555/middlemarch").await;
    }
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        assert_eq!(counts(d).await.books, 1, "back in the library");
    }
    let joined = a.api.resolve_books("").await.unwrap()[0].id.unwrap();
    a.api.remove_book(joined).await.unwrap();
    converge(&[&a, &b]).await;
    converge(&[&a, &b]).await;
    for d in [&a, &b] {
        assert_eq!(counts(d).await.books, 0, "removed again, it stays removed");
    }
}

/// Devices of one library, the first making it, each holding what it holds already.
async fn library_of(http: &HttpServer, devices: &[&Device]) {
    let code = devices[0]
        .api
        .create_sync_library(&http.url(), "Study")
        .await
        .unwrap();
    for (n, d) in devices[1..].iter().enumerate() {
        d.api
            .join_sync_library(&http.url(), &code, &format!("Device {n}"))
            .await
            .unwrap();
    }
}

/// Every highlight's text on the books `d` shows, sorted.
async fn marked_texts(d: &Device) -> Vec<String> {
    let mut texts = Vec::new();
    for book in d.api.resolve_books("").await.unwrap() {
        for h in d.api.list_highlights(book.id.unwrap()).await.unwrap() {
            texts.push(h.text);
        }
    }
    texts.sort();
    texts
}

/// One device folds a book into Middlemarch, a second has heard of it and a third has not and
/// folds another into it. The second folds a fourth into a fifth, removes both books, and folds
/// them together. Middlemarch is in the library on all three, holding every book's passages.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folds_and_removals_on_three_devices_never_hide_a_book_kept() {
    for keep_k in [true, false] {
        let server = TestServer::default();
        let http = server.serve().unwrap();
        let (d1, d2, d3) = (device().await, device().await, device().await);
        for title in ["K", "X", "Z", "W", "Y"] {
            paper(&d1, title, None, None).await;
        }
        library_of(&http, &[&d1, &d2, &d3]).await;
        converge(&[&d1, &d2, &d3]).await;

        merge(&d1, titled(&d1, "X").await, titled(&d1, "K").await).await;
        converge(&[&d1, &d2]).await;
        merge(&d3, titled(&d3, "Z").await, titled(&d3, "K").await).await;
        merge(&d2, titled(&d2, "W").await, titled(&d2, "Y").await).await;
        let (y, k) = (titled(&d2, "Y").await, titled(&d2, "K").await);
        d2.api.remove_book(y).await.unwrap();
        d2.api.remove_book(k).await.unwrap();
        if keep_k {
            merge(&d2, y, k).await;
        } else {
            merge(&d2, k, y).await;
        }
        converge(&[&d1, &d2, &d3]).await;
        for d in [&d1, &d2, &d3] {
            assert_eq!(counts(d).await.books, 1, "keep K {keep_k}");
            assert_eq!(
                marked_texts(d).await,
                [
                    "Marked in K.",
                    "Marked in W.",
                    "Marked in X.",
                    "Marked in Y.",
                    "Marked in Z."
                ],
                "keep K {keep_k}"
            );
        }
    }
}

/// One device folds a book into Middlemarch; the other, not yet told, folds a third book into a
/// fourth, removes the fourth and Middlemarch in either order, and folds those two in either
/// direction. Middlemarch is in the library on both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fold_of_books_removed_elsewhere_never_hides_a_book_kept() {
    for (k_first, keep_k) in [(true, true), (true, false), (false, true), (false, false)] {
        let server = TestServer::default();
        let http = server.serve().unwrap();
        let (a, b) = (device().await, device().await);
        for title in ["K", "X", "W", "Y"] {
            paper(&a, title, None, None).await;
        }
        library_of(&http, &[&a, &b]).await;
        converge(&[&a, &b]).await;

        merge(&a, titled(&a, "X").await, titled(&a, "K").await).await;
        merge(&b, titled(&b, "W").await, titled(&b, "Y").await).await;
        let (y, k) = (titled(&b, "Y").await, titled(&b, "K").await);
        let order = if k_first { [k, y] } else { [y, k] };
        for id in order {
            b.api.remove_book(id).await.unwrap();
        }
        if keep_k {
            merge(&b, y, k).await;
        } else {
            merge(&b, k, y).await;
        }
        converge(&[&a, &b]).await;
        for d in [&a, &b] {
            assert_eq!(
                (counts(d).await.books, marked_texts(d).await.len()),
                (1, 4),
                "K first {k_first}, keep K {keep_k}"
            );
        }
    }
}

/// Two books removed on both devices; one device brings one back, and the other, not yet told,
/// folds the two together. The book is in the library on both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fold_crossing_a_restore_leaves_the_book_shown() {
    for keep_k in [true, false] {
        let server = TestServer::default();
        let http = server.serve().unwrap();
        let (a, b) = (device().await, device().await);
        let (k, y) = (
            paper(&a, "K", None, None).await,
            paper(&a, "Y", None, None).await,
        );
        library_of(&http, &[&a, &b]).await;
        a.api.remove_book(k).await.unwrap();
        a.api.remove_book(y).await.unwrap();
        converge(&[&a, &b]).await;

        assert!(a.api.restore_book(k).await.unwrap());
        let removed = b.api.removed_books().await.unwrap();
        assert_eq!(removed.len(), 2);
        let on_b = |title: &str| {
            removed
                .iter()
                .find(|r| r.book.title.as_deref() == Some(title))
                .and_then(|r| r.book.id)
                .unwrap()
        };
        let (k_on_b, y_on_b) = (on_b("K"), on_b("Y"));
        if keep_k {
            merge(&b, y_on_b, k_on_b).await;
        } else {
            merge(&b, k_on_b, y_on_b).await;
        }
        converge(&[&a, &b]).await;
        for d in [&a, &b] {
            assert_eq!(
                (counts(d).await.books, marked_texts(d).await.len()),
                (1, 2),
                "keep K {keep_k}"
            );
        }
    }
}

/// Two devices fold a book each into Middlemarch, each before hearing of the other's; a third
/// hears of one of the two folds only and removes Middlemarch. Middlemarch is in the library on
/// every device, with both folded books' passages, whichever fold the third heard of and
/// whichever was made, and so written, last: its removal did not know of the other fold.
async fn a_removal_knowing_one_of_two_concurrent_folds(first_heard: bool, d1_first: bool) {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let (d1, d2, d3) = (device().await, device().await, device().await);
    for title in ["K", "X", "Z"] {
        paper(&d1, title, None, None).await;
    }
    library_of(&http, &[&d1, &d2, &d3]).await;
    converge(&[&d1, &d2, &d3]).await;

    let folds = if d1_first {
        [(&d1, "X"), (&d3, "Z")]
    } else {
        [(&d3, "Z"), (&d1, "X")]
    };
    for (d, title) in folds {
        merge(d, titled(d, title).await, titled(d, "K").await).await;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let heard = if first_heard { &d1 } else { &d3 };
    converge(&[heard, &d2]).await;
    d2.api.remove_book(titled(&d2, "K").await).await.unwrap();
    converge(&[&d1, &d2, &d3]).await;
    for d in [&d1, &d2, &d3] {
        assert_eq!(
            marked_texts(d).await,
            ["Marked in K.", "Marked in X.", "Marked in Z."],
            "heard d1's {first_heard}, d1 folded first {d1_first}"
        );
    }
}

// One test for each order: the four together ran past the time a test is given on a busy machine.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_knowing_the_first_of_two_concurrent_folds_never_hides_the_other() {
    a_removal_knowing_one_of_two_concurrent_folds(true, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_knowing_the_later_of_two_concurrent_folds_never_hides_the_other() {
    a_removal_knowing_one_of_two_concurrent_folds(true, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_knowing_the_other_devices_later_fold_never_hides_the_first() {
    a_removal_knowing_one_of_two_concurrent_folds(false, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_knowing_the_other_devices_earlier_fold_never_hides_the_later() {
    a_removal_knowing_one_of_two_concurrent_folds(false, false).await;
}

/// One device folds a book into Middlemarch; the other, not yet told, folds a third book into
/// the one folded in, then removes it. Middlemarch is in the library on both with everything:
/// no one removed it knowing of the first fold.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_of_a_book_folded_elsewhere_never_hides_the_book_it_went_into() {
    for keep_k in [true, false] {
        let server = TestServer::default();
        let http = server.serve().unwrap();
        let (a, b) = (device().await, device().await);
        for title in ["K", "Y", "W"] {
            paper(&a, title, None, None).await;
        }
        library_of(&http, &[&a, &b]).await;
        converge(&[&a, &b]).await;

        let (y, k) = (titled(&a, "Y").await, titled(&a, "K").await);
        if keep_k {
            merge(&a, y, k).await;
        } else {
            merge(&a, k, y).await;
        }
        let y_on_b = titled(&b, "Y").await;
        let into = merge(&b, titled(&b, "W").await, y_on_b).await;
        b.api.remove_book(into).await.unwrap();
        converge(&[&a, &b]).await;
        for d in [&a, &b] {
            assert_eq!(
                marked_texts(d).await,
                ["Marked in K.", "Marked in W.", "Marked in Y."],
                "keep K {keep_k}"
            );
        }
    }
}

/// Two devices remove Middlemarch at once. Where neither had heard of a fold a third made into
/// it, it is in the library on all three; where both knew of every fold, it stays removed on all
/// three, through further syncs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removals_crossing_stand_only_where_both_knew_every_fold() {
    for knew in [false, true] {
        let server = TestServer::default();
        let http = server.serve().unwrap();
        let (d1, d2, d3) = (device().await, device().await, device().await);
        for title in ["K", "X"] {
            paper(&d1, title, None, None).await;
        }
        library_of(&http, &[&d1, &d2, &d3]).await;
        converge(&[&d1, &d2, &d3]).await;

        merge(&d3, titled(&d3, "X").await, titled(&d3, "K").await).await;
        if knew {
            converge(&[&d1, &d2, &d3]).await;
        }
        for d in [&d1, &d2] {
            d.api.remove_book(titled(d, "K").await).await.unwrap();
        }
        converge(&[&d1, &d2, &d3]).await;
        converge(&[&d1, &d2, &d3]).await;
        for d in [&d1, &d2, &d3] {
            let books = counts(d).await.books;
            assert_eq!(books, usize::from(!knew), "both knew every fold: {knew}");
        }
    }
}
