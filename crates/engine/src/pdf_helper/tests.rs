use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

use super::wire::{Evidence, Info, Refusal, Scan};
use super::*;
use crate::identify::{FoundIdentifier, FoundIn};
use crate::preview::{AnnotKind, PdfAnnotation};

fn quick() -> Limits {
    Limits {
        file_timeout: Duration::from_secs(1),
        start_timeout: Duration::from_secs(1),
        ..Limits::default()
    }
}

fn pdf(dir: &Path) -> PathBuf {
    let path = dir.join("middlemarch.pdf");
    std::fs::write(&path, crate::pdf::synthetic_pdf(3, Some(b"Middlemarch"))).unwrap();
    path
}

#[test]
fn what_a_helper_answers_reads_back_as_it_was_read() {
    let scan = PdfScan {
        annotations: [
            AnnotKind::Highlight,
            AnnotKind::Underline,
            AnnotKind::StrikeOut,
            AnnotKind::Text,
            AnnotKind::FreeText,
        ]
        .into_iter()
        .enumerate()
        .map(|(i, kind)| PdfAnnotation {
            page: i as u32 + 1,
            page_label: (i % 2 == 0).then(|| "xiv".to_string()),
            kind,
            name: Some(format!("mark {i}")),
            rect: Some([0.1, -0.0, f64::INFINITY, f64::MAX]),
            quads: vec![[f64::NAN, 1.0, 2.5, 3.0, 4.0, 5.0, 6.0, f64::NEG_INFINITY]],
            contents: Some("Dorothea\nBrooke".into()),
            made_at: Some("2026-12-10T12:00:00Z".into()),
            color: Some("#ffff00".into()),
            text: (i != 3).then(|| "Miss Brooke had that kind of beauty".to_string()),
        })
        .collect(),
        unparsed: 2,
        truncated: true,
    };
    let line = serde_json::to_vec(&Scan::from(scan.clone())).unwrap();
    let back = serde_json::from_slice::<Scan>(&line)
        .unwrap()
        .scan()
        .unwrap();
    assert_eq!(back.annotations.len(), scan.annotations.len());
    for (a, b) in back.annotations.iter().zip(&scan.annotations) {
        let bits = |q: &[f64]| q.iter().map(|f| f.to_bits()).collect::<Vec<_>>();
        assert_eq!(bits(&a.rect.unwrap()), bits(&b.rect.unwrap()));
        assert_eq!(bits(&a.quads[0]), bits(&b.quads[0]));
        let blank = |a: &PdfAnnotation| PdfAnnotation {
            rect: None,
            quads: Vec::new(),
            ..a.clone()
        };
        assert_eq!(blank(a), blank(b));
    }
    assert_eq!((back.unparsed, back.truncated), (2, true));

    let evidence = PdfEvidence {
        identifiers: [
            ("doi", FoundIn::Xmp),
            ("arxiv", FoundIn::ArxivStamp),
            ("isbn", FoundIn::CopyrightPage),
            ("doi", FoundIn::Info),
            ("doi", FoundIn::FirstPage),
            ("isbn", FoundIn::Epub),
        ]
        .into_iter()
        .map(|(scheme, found_in)| FoundIdentifier {
            scheme,
            value: "10.1000/middlemarch".into(),
            found_in,
        })
        .collect(),
        titles: vec!["Middlemarch".into(), "A Study of Provincial Life".into()],
    };
    let line = serde_json::to_vec(&Evidence::from(evidence.clone())).unwrap();
    let back = serde_json::from_slice::<Evidence>(&line).unwrap();
    assert_eq!(back.evidence().unwrap(), evidence);

    let info = PdfInfo {
        page_count: Some(864),
        title: Some("Middlemarch".into()),
    };
    let line = serde_json::to_vec(&Info::from(info.clone())).unwrap();
    assert_eq!(
        PdfInfo::from(serde_json::from_slice::<Info>(&line).unwrap()),
        info
    );

    let path = Path::new("/books/middlemarch.pdf");
    let mut refusals: Vec<Diagnostic> = wire::CLASSES
        .into_iter()
        .map(|class| Diagnostic::pdf_unreadable(path.into(), class, "not a readable PDF"))
        .collect();
    refusals.push(Diagnostic::pdf_encrypted(path.into()));
    for d in refusals {
        let line = serde_json::to_vec(&Refusal::from(d.clone())).unwrap();
        let back = serde_json::from_slice::<Refusal>(&line).unwrap();
        assert_eq!(back.diagnostic(path).unwrap(), d);
    }
}

/// A program written in `sh`.
fn sh(script: String) -> impl Fn() -> Command + Send + Sync + 'static {
    move || {
        let mut c = Command::new("sh");
        c.arg("-c").arg(&script).arg("fake-helper");
        c
    }
}

/// A helper written in `sh`: it says it is one and takes its limits, then for each request
/// acknowledges it and runs `then` with the request's id in `$id`.
fn fake(then: &str) -> impl Fn() -> Command + Send + Sync + 'static {
    sh(format!(
        "printf '%s\\n' '{}'; read setup; printf 'ready\\n'; \
         while read request; do \
           id=$(printf '%s' \"$request\" | sed 's/.*\"id\":\\([0-9]*\\).*/\\1/'); \
           printf 'ack %s\\n' \"$id\"; {then}; \
         done",
        handshake()
    ))
}

fn gone(pid: u32) -> bool {
    !Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(target_os = "linux")]
#[test]
fn a_helper_that_hangs_on_a_file_is_killed_and_the_file_refused() {
    let dir = tempfile::tempdir().unwrap();
    let helper = TestHelper::new(fake("exec sleep 60"), quick());
    let p = pdf(dir.path());
    let pid = Arc::new(Mutex::new(None));
    let started = Instant::now();
    let (read, route) = std::thread::scope(|s| {
        let reading = s.spawn(|| helper.evidence(&p));
        while !reading.is_finished() {
            if let Some(id) = helper.pid() {
                *pid.lock().unwrap() = Some(id);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        reading.join().unwrap()
    });
    assert_eq!(route, Route::Refused(Stop::TimedOut));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    let d = read.unwrap_err();
    assert_eq!(d.detail, "too complex to read");
    assert!(matches!(
        d.kind,
        crate::DiagnosticKind::PdfUnreadable {
            class: ErrorClass::Other,
            ..
        }
    ));
    let pid = pid.lock().unwrap().expect("the helper's process was seen");
    assert!(gone(pid), "the helper {pid} still runs");
    assert_eq!(helper.pid(), None);
}

#[cfg(unix)]
#[test]
fn a_helper_that_dies_on_a_file_refuses_it_with_how_it_died() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    for (then, stop) in [
        ("kill -TERM $$", Stop::Signal(15)),
        ("exit 70", Stop::Exited(EXIT_HEAP)),
        ("exit 0", Stop::Exited(0)),
    ] {
        let helper = TestHelper::new(fake(then), quick());
        let (read, route) = helper.marks(&p);
        assert_eq!(route, Route::Refused(stop), "{then}");
        assert_eq!(read.unwrap_err().detail, "too complex to read", "{then}");
        let (read, route) = helper.info(&p);
        assert_eq!(route, Route::Refused(stop), "{then}");
        let e = read.unwrap_err().to_string();
        assert!(e.ends_with("middlemarch.pdf: too complex to read"), "{e}");
    }
}

#[cfg(unix)]
#[test]
fn a_helper_that_answers_garbage_refuses_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    let short = Limits {
        max_answer_bytes: 1000,
        ..quick()
    };
    for (then, stop) in [
        ("printf 'not an answer\\n'", Stop::Garbled),
        // An answer to another request.
        (
            r#"printf '{"id":99,"body":{"Evidence":{"Ok":{"identifiers":[],"titles":[]}}}}\n'"#,
            Stop::Garbled,
        ),
        // An answer of another kind.
        (
            r#"printf '{"id":%s,"body":{"Marks":{"Ok":{"annotations":[],"unparsed":0,"truncated":false}}}}\n' "$id""#,
            Stop::Garbled,
        ),
        // A scheme this build does not know.
        (
            r#"printf '{"id":%s,"body":{"Evidence":{"Ok":{"identifiers":[{"scheme":"isan","value":"0","found_in":"xmp"}],"titles":[]}}}}\n' "$id""#,
            Stop::Garbled,
        ),
        ("head -c 5000 /dev/zero | tr '\\0' x; echo", Stop::TooLong),
    ] {
        let helper = TestHelper::new(fake(then), short);
        let (read, route) = helper.evidence(&p);
        assert_eq!(route, Route::Refused(stop), "{then}");
        assert_eq!(read.unwrap_err().detail, "too complex to read", "{then}");
    }
}

#[cfg(unix)]
#[test]
fn after_a_refusal_the_next_file_is_read_by_a_new_helper() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    let starts = Arc::new(Mutex::new(0));
    let counted = Arc::clone(&starts);
    let answering = fake(
        r#"printf '{"id":%s,"body":{"Evidence":{"Ok":{"identifiers":[],"titles":["Middlemarch"]}}}}\n' "$id""#,
    );
    let dying = fake("kill -KILL $$");
    let helper = TestHelper::new(
        move || {
            let mut n = counted.lock().unwrap();
            *n += 1;
            if *n == 1 { dying() } else { answering() }
        },
        quick(),
    );
    let (_, route) = helper.evidence(&p);
    assert_eq!(route, Route::Refused(Stop::Signal(9)));
    for _ in 0..3 {
        let (read, route) = helper.evidence(&p);
        assert_eq!(route, Route::Helper);
        assert_eq!(read.unwrap().titles, ["Middlemarch"]);
    }
    assert_eq!(
        *starts.lock().unwrap(),
        2,
        "one helper read the three files"
    );
}

/// The lines a capturing subscriber saw while `f` ran.
fn logged<T>(f: impl FnOnce() -> T) -> (T, Vec<String>) {
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<String>>>);
    struct Collector<'a>(&'a Captured);
    impl Visit for Collector<'_> {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.0
                .0
                .lock()
                .unwrap()
                .push(format!("{}={value:?}", field.name()));
        }
    }
    impl<S: tracing::Subscriber> Layer<S> for Captured {
        fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
            event.record(&mut Collector(self));
        }
    }
    let captured = Captured::default();
    let subscriber = tracing_subscriber::registry().with(captured.clone());
    let out = tracing::subscriber::with_default(subscriber, || {
        tracing::callsite::rebuild_interest_cache();
        f()
    });
    let lines = captured.0.lock().unwrap().clone();
    (out, lines)
}

#[cfg(unix)]
#[test]
fn a_helper_that_does_not_answer_as_one_leaves_the_file_read_here_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    let here = crate::pdf::evidence_here(&p).unwrap();
    let missing = dir.path().join("no-such-program");
    type Program = Box<dyn Fn() -> Command + Send + Sync>;
    let cases: Vec<(&str, Program)> = vec![
        ("silent", Box::new(sh("exec sleep 60".into()))),
        (
            "a stranger",
            Box::new(sh("printf 'usage: stranger [OPTIONS]\\n'; exit 2".into())),
        ),
        ("missing", Box::new(move || Command::new(&missing))),
        // Says it is a helper, then takes no request.
        (
            "deaf",
            Box::new(sh(format!(
                "printf '%s\\n' '{}'; read setup; printf 'ready\\n'; read request",
                handshake()
            ))),
        ),
    ];
    for (name, command) in cases {
        let helper = TestHelper::new(command, quick());
        let started = Instant::now();
        let ((read, route), lines) = logged(|| helper.evidence(&p));
        assert_eq!(route, Route::Here, "{name}");
        assert_eq!(read.unwrap(), here, "{name}");
        assert!(started.elapsed() < Duration::from_secs(5), "{name}");
        assert!(
            lines
                .iter()
                .any(|l| l.contains("PDFs are read in this process")),
            "{name}: {lines:?}"
        );
        // Not tried again at once: the next file does not wait on a helper.
        let started = Instant::now();
        let (_, route) = helper.evidence(&p);
        assert_eq!(route, Route::Here, "{name}");
        assert!(started.elapsed() < Duration::from_millis(500), "{name}");
        assert_eq!(helper.pid(), None, "{name}");
    }
}

#[test]
fn a_program_that_never_asked_reads_here_and_says_so_once() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    let helper = TestHelper::in_process();
    let ((read, route), lines) = logged(|| helper.evidence(&p));
    assert_eq!(route, Route::Here);
    assert_eq!(read.unwrap(), crate::pdf::evidence_here(&p).unwrap());
    assert!(
        lines.iter().any(|l| l.contains("run_helper_if_asked")),
        "{lines:?}"
    );
    let ((_, route), lines) = logged(|| helper.marks(&p));
    assert_eq!(route, Route::Here);
    assert!(
        !lines.iter().any(|l| l.contains("run_helper_if_asked")),
        "{lines:?}"
    );
}

#[test]
fn a_reading_here_is_held_to_the_strict_caps() {
    // Only a helper, bounded by its own limits, has the loose ones.
    assert_eq!(file_limit(), FILE_LIMIT_HERE);
    assert_eq!(reckoned_limit(), RECKONED_LIMIT_HERE);
}
