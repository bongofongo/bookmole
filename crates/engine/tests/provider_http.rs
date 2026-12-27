//! Provider behaviour that only real HTTP can exercise: status codes and malformed bodies.

use bookmole::providers::MetadataProvider;
use bookmole::providers::googlebooks::{GoogleBooksProvider, verify_key_at};
use bookmole::{ErrorClass, KeyVerdict, ProviderId, SearchRequest};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "AIzaSyTOTALLYSECRET";

async fn provider_against(server: &MockServer, key: Option<&str>) -> GoogleBooksProvider {
    GoogleBooksProvider::with_base(
        reqwest::Client::new(),
        key.map(str::to_string),
        format!("{}/books/v1/volumes", server.uri()),
    )
}

fn req() -> SearchRequest {
    SearchRequest {
        query: Some("dune".into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_successful_empty_result_set_is_not_an_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/books/v1/volumes"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"items":null}"#))
        .mount(&server)
        .await;

    let p = provider_against(&server, None).await;
    assert!(p.search(&req()).await.unwrap().is_empty());
}

#[tokio::test]
async fn by_isbn_returns_none_rather_than_erroring_on_no_match() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"items":[]}"#))
        .mount(&server)
        .await;

    let p = provider_against(&server, None).await;
    assert!(p.by_isbn("9780441013593").await.unwrap().is_none());
}

#[tokio::test]
async fn a_429_is_an_error_and_never_echoes_the_key() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(429)
                .set_body_string(r#"{"error":{"message":"Rate Limit Exceeded"}}"#),
        )
        .mount(&server)
        .await;

    let p = provider_against(&server, Some(KEY)).await;
    let err = p.search(&req()).await.unwrap_err();
    let rendered = err.to_string();

    // reqwest embeds the full request URL, key included, in its error text; scrub_key must remove it.
    assert!(!rendered.contains(KEY), "the API key leaked: {rendered}");
    assert!(
        !rendered.contains("AIzaSy"),
        "a key prefix leaked: {rendered}"
    );
    assert!(rendered.contains("429"), "status was lost: {rendered}");

    let diag = bookmole::Diagnostic::provider_failed(ProviderId::GoogleBooks, &err);
    assert!(diag.is_rate_limited(), "{diag:?}");
    assert!(!diag.detail.contains(KEY));
}

#[tokio::test]
async fn a_500_is_an_error_not_an_empty_result() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    let p = provider_against(&server, None).await;
    let err = p.search(&req()).await.unwrap_err();
    assert!(err.to_string().contains("500"), "{err}");
}

#[tokio::test]
async fn a_truncated_body_is_a_decode_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"items":[{"id":"abc"#))
        .mount(&server)
        .await;

    let p = provider_against(&server, None).await;
    let err = p.search(&req()).await.unwrap_err();
    assert!(
        matches!(err, bookmole::EngineError::Json(_)),
        "expected a json decode error, got {err:?}"
    );
    assert_eq!(
        bookmole::ErrorClass::from(&err),
        bookmole::ErrorClass::Decode
    );
}

/// The keyless path is a supported mode, so no key must be sent when none is configured.
#[tokio::test]
async fn the_key_is_sent_only_when_configured() {
    for key in [Some(KEY), None] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"items":null}"#))
            .mount(&server)
            .await;

        let p = provider_against(&server, key).await;
        p.search(&req()).await.unwrap();

        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let query = requests[0].url.query().unwrap_or_default().to_string();
        assert_eq!(
            query.contains("key="),
            key.is_some(),
            "key presence wrong for {key:?}: {query}"
        );
    }
}

async fn verdict_on(status: u16, body: &str) -> bookmole::Result<KeyVerdict> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(status).set_body_string(body))
        .mount(&server)
        .await;
    verify_key_at(&format!("{}/books/v1/volumes", server.uri()), KEY).await
}

#[tokio::test]
async fn only_googles_refusal_refuses_a_key() {
    assert_eq!(verdict_on(200, "{}").await.unwrap(), KeyVerdict::Works);
    for (status, body) in [
        (
            400,
            r#"{"error":{"message":"API key not valid.","errors":[{"reason":"badRequest"}]}}"#,
        ),
        (
            403,
            r#"{"error":{"message":"Books API is not enabled.","errors":[{"reason":"accessNotConfigured"}]}}"#,
        ),
    ] {
        assert!(
            matches!(verdict_on(status, body).await.unwrap(), KeyVerdict::Refused(why) if why.contains("not")),
            "{status}"
        );
    }
}

#[tokio::test]
async fn a_key_google_gave_no_verdict_on_is_not_refused() {
    for (status, body, class) in [
        (429, "", ErrorClass::RateLimited),
        (
            403,
            r#"{"error":{"message":"Daily Limit Exceeded","errors":[{"reason":"dailyLimitExceeded"}]}}"#,
            ErrorClass::RateLimited,
        ),
        (
            403,
            r#"{"error":{"message":"Quota exceeded","details":[{"reason":"RATE_LIMIT_EXCEEDED"}]}}"#,
            ErrorClass::RateLimited,
        ),
        (500, "", ErrorClass::Network),
        (503, "<html>", ErrorClass::Network),
    ] {
        let err = verdict_on(status, body).await.unwrap_err();
        assert_eq!(ErrorClass::from(&err), class, "{status}: {err}");
    }
}

/// Offline: nothing listens on the port.
#[tokio::test]
async fn a_key_that_could_not_be_sent_is_not_refused_and_not_told() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let err = verify_key_at(&format!("http://127.0.0.1:{port}/"), KEY)
        .await
        .unwrap_err();
    assert!(!err.to_string().contains(KEY), "{err}");
}
