use std::sync::Arc;

use bookmole::{Engine, EngineConfig};
use bookmole_api::{Api, BookDto, ErrorCode, ProgressDto, Request, Response};

async fn api() -> (Api, tempfile::TempDir) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let config = EngineConfig::in_memory(tmp.path());
    let engine = Engine::open(config).await.expect("engine");
    (Api::new(Arc::new(engine)), tmp)
}

async fn seed(api: &Api) -> i64 {
    api.save_book(BookDto {
        title: Some("Station Eleven".into()),
        authors: vec!["Emily St. John Mandel".into()],
        ..Default::default()
    })
    .await
    .expect("save")
    .id
    .expect("saved book has an id")
}

fn book(r: Response) -> BookDto {
    match r {
        Response::Book(Some(b)) => b,
        other => panic!("expected a book, got {other:?}"),
    }
}

#[test]
fn a_finish_without_a_day_parses() {
    let r: Request =
        serde_json::from_str(r#"{"method":"finish_reading","params":{"book_id":3}}"#).unwrap();
    assert_eq!(
        r,
        Request::FinishReading {
            book_id: 3,
            finished_on: None
        }
    );
    let r: Request = serde_json::from_str(
        r#"{"method":"set_page_count","params":{"book_id":3,"page_count":320}}"#,
    )
    .unwrap();
    assert_eq!(
        r,
        Request::SetPageCount {
            book_id: 3,
            page_count: 320
        }
    );
}

#[tokio::test]
async fn finishing_through_dispatch_closes_the_read_and_refuses_a_second_time() {
    let (api, _tmp) = api().await;
    let id = seed(&api).await;
    api.update_progress(id, Some(40), None).await.unwrap();

    let b = book(
        api.dispatch(Request::FinishReading {
            book_id: id,
            finished_on: None,
        })
        .await
        .unwrap(),
    );
    assert!(b.finished);
    assert!(matches!(b.progress, ProgressDto::Finished));

    let again = api
        .dispatch(Request::FinishReading {
            book_id: id,
            finished_on: None,
        })
        .await
        .unwrap_err();
    assert_eq!(again.code, ErrorCode::InvalidInput, "{again:?}");
    assert_eq!(
        api.list_readings(id).await.unwrap().len(),
        1,
        "a refused finish opens nothing"
    );
}

#[tokio::test]
async fn a_finish_day_changes_through_dispatch_with_the_refusals_of_finishing() {
    let (api, _tmp) = api().await;
    let id = seed(&api).await;
    api.update_progress(id, Some(40), None).await.unwrap();
    let read = api.active_reading(id).await.unwrap().unwrap().id;
    let set = |reading_id: i64, day: &str| {
        let request: Request = serde_json::from_value(serde_json::json!({
            "method": "set_finished_on",
            "params": { "reading_id": reading_id, "finished_on": day },
        }))
        .unwrap();
        api.dispatch(request)
    };
    let today = time::OffsetDateTime::now_utc().date().to_string();

    let open = set(read, &today).await.unwrap_err();
    assert_eq!(open.code, ErrorCode::InvalidInput, "{open:?}");

    let finished = api.finish_reading(id, None).await.unwrap();
    let b = book(set(read, &today).await.unwrap());
    assert_eq!(b.id, Some(id));
    assert!(matches!(b.progress, ProgressDto::Finished));
    assert!(b.date_finished.is_some());

    for bad in ["2001-01-01", "2999-01-01", "today"] {
        let refused = set(read, bad).await.unwrap_err();
        assert_eq!(refused.code, ErrorCode::InvalidInput, "{bad}: {refused:?}");
    }
    let missing = set(9_999, &today).await.unwrap_err();
    assert_eq!(missing.code, ErrorCode::NotFound, "{missing:?}");
    let kept = api.get_reading(read).await.unwrap().unwrap();
    assert_eq!(kept.finished_at, b.date_finished);
    assert!(finished.finished);
}

#[tokio::test]
async fn the_page_count_crosses_and_gives_progress_its_length() {
    let (api, _tmp) = api().await;
    let id = seed(&api).await;
    api.update_progress(id, Some(80), None).await.unwrap();

    let typed = api.set_page_count(id, 320).await.unwrap();
    let dispatched = book(
        api.dispatch(Request::SetPageCount {
            book_id: id,
            page_count: 320,
        })
        .await
        .unwrap(),
    );
    assert_eq!(typed.page_count, Some(320));
    assert_eq!(dispatched.page_count, Some(320));
    match dispatched.progress {
        ProgressDto::Started {
            page, of, percent, ..
        } => {
            assert_eq!((page, of, percent), (Some(80), Some(320), Some(25)));
        }
        other => panic!("expected started, got {other:?}"),
    }

    let refused = api
        .dispatch(Request::SetPageCount {
            book_id: id,
            page_count: 0,
        })
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::InvalidInput);
}
