use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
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
    pdf_named(dir, "middlemarch.pdf")
}

fn pdf_named(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, crate::pdf::synthetic_pdf(3, Some(b"Middlemarch"))).unwrap();
    path
}

fn opened(path: &Path) -> Pdf<'_> {
    Pdf::open(path).unwrap()
}

/// An answer of evidence to the request whose id is in `$id`.
const EVIDENCE: &str = r#"printf '{"id":%s,"body":{"Identity":{"Ok":{"info":{"page_count":3,"title":"Middlemarch"},"evidence":{"identifiers":[],"titles":["Middlemarch"]}}}}}\n' "$id""#;
/// An answer of metadata to the request whose id is in `$id`.
const INFO: &str =
    r#"printf '{"id":%s,"body":{"Info":{"Ok":{"page_count":3,"title":"Middlemarch"}}}}\n' "$id""#;
/// An answer of no annotations to the request whose id is in `$id`.
const MARKS: &str = r#"printf '{"id":%s,"body":{"Marks":{"Ok":{"annotations":[],"unparsed":0,"truncated":false}}}}\n' "$id""#;

fn batch() -> Operation {
    Operation::batch()
}

/// `program`, and how many times it was started.
fn counted(
    program: impl Fn() -> Command + Send + Sync + 'static,
) -> (
    impl Fn() -> Command + Send + Sync + 'static,
    Arc<AtomicUsize>,
) {
    let starts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&starts);
    (
        move || {
            counter.fetch_add(1, Ordering::SeqCst);
            program()
        },
        starts,
    )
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
fn fake(then: &str) -> impl Fn() -> Command + Send + Sync + 'static + use<> {
    sh(format!(
        "printf '%s\\n' '{}'; read setup; printf 'ready\\n'; \
         while read request; do \
           id=$(printf '%s' \"$request\" | sed 's/.*\"id\":\\([0-9]*\\).*/\\1/'); \
           printf 'ack %s\\n' \"$id\"; {then}; \
         done",
        handshake()
    ))
}

thread_local! {
    /// The helpers the program's own reads go to on this thread, in place of its global ones.
    pub(super) static GLOBAL: std::cell::Cell<Option<&'static Helpers>> =
        const { std::cell::Cell::new(None) };
}

#[test]
fn the_programs_own_reads_go_to_its_helper() {
    // What the helper answers, the file does not hold: read in this process, it is Middlemarch
    // of three pages, unencrypted, its marks read whole.
    let answers = r#"case "$request" in
        *'"read":"identity"'*) printf '{"id":%s,"body":{"Identity":{"Ok":{"info":{"page_count":7,"title":"Daniel Deronda"},"evidence":{"identifiers":[],"titles":["Daniel Deronda"]}}}}}\n' "$id" ;;
        *'"read":"info"'*) printf '{"id":%s,"body":{"Info":{"Err":"Encrypted"}}}\n' "$id" ;;
        *'"read":"marks"'*) printf '{"id":%s,"body":{"Marks":{"Ok":{"annotations":[],"unparsed":0,"truncated":true}}}}\n' "$id" ;;
    esac"#;
    let (helper, starts) = counted(fake(answers));
    let helpers = Box::leak(Box::new(Helpers::new(
        Arc::new(move || Ok(helper())),
        quick(),
        || true,
        false,
    )));
    GLOBAL.with(|g| g.set(Some(helpers)));
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    let (info, evidence) = crate::pdf::pdf_identity(&p, &batch()).unwrap();
    assert_eq!(info.page_count, Some(7));
    assert_eq!(evidence.titles, ["Daniel Deronda"]);
    assert_eq!(
        crate::pdf::pdf_evidence(&p, &batch()).unwrap().titles,
        ["Daniel Deronda"]
    );
    assert!(crate::pdf::pdf_info(&p, &batch()).is_err());
    let refused = crate::preview::refusal(&p, &Operation::interactive()).unwrap();
    assert!(matches!(refused.kind, DiagnosticKind::PdfEncrypted { .. }));
    assert!(
        crate::preview::scan_pdf_annotations(&p, &batch())
            .unwrap()
            .truncated
    );
    // The import helper and the interactive one.
    assert_eq!(starts.load(Ordering::SeqCst), 2);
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
        let reading = s.spawn(|| helper.evidence(&p, &batch()));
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
    for (then, stop, said) in [
        ("kill -TERM $$", Stop::Signal(15), "too complex to read"),
        // As the system's out-of-memory killer ends it.
        (
            "kill -KILL $$",
            Stop::Signal(9),
            "too large to read on this device",
        ),
        (
            "exit 70",
            Stop::Exited(EXIT_HEAP),
            "too large to read on this device",
        ),
        (
            "exit 71",
            Stop::Exited(EXIT_SYSTEM_MEMORY),
            "too large to read on this device",
        ),
        ("exit 0", Stop::Exited(0), "too complex to read"),
    ] {
        let helper = TestHelper::new(fake(then), quick());
        let (read, route) = helper.marks(&p, &batch());
        assert_eq!(route, Route::Refused(stop), "{then}");
        assert_eq!(read.unwrap_err().detail, said, "{then}");
        let (read, route) = helper.info(&p, &batch());
        assert_eq!(route, Route::Refused(stop), "{then}");
        let e = read.unwrap_err().to_string();
        assert!(e.ends_with(&format!("middlemarch.pdf: {said}")), "{e}");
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
            r#"printf '{"id":99,"body":{"Identity":{"Ok":{"info":{"page_count":null,"title":null},"evidence":{"identifiers":[],"titles":[]}}}}}\n'"#,
            Stop::Garbled,
        ),
        // An answer of another kind.
        (
            r#"printf '{"id":%s,"body":{"Marks":{"Ok":{"annotations":[],"unparsed":0,"truncated":false}}}}\n' "$id""#,
            Stop::Garbled,
        ),
        // A scheme this build does not know.
        (
            r#"printf '{"id":%s,"body":{"Identity":{"Ok":{"info":{"page_count":null,"title":null},"evidence":{"identifiers":[{"scheme":"isan","value":"0","found_in":"xmp"}],"titles":[]}}}}}\n' "$id""#,
            Stop::Garbled,
        ),
        ("head -c 5000 /dev/zero | tr '\\0' x; echo", Stop::TooLong),
    ] {
        let helper = TestHelper::new(fake(then), short);
        let (read, route) = helper.evidence(&p, &batch());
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
    let next = pdf_named(dir.path(), "next.pdf");
    let answering = fake(EVIDENCE);
    let dying = fake("kill -KILL $$");
    let helper = TestHelper::new(
        move || {
            let mut n = counted.lock().unwrap();
            *n += 1;
            if *n == 1 { dying() } else { answering() }
        },
        quick(),
    );
    let (_, route) = helper.evidence(&p, &batch());
    assert_eq!(route, Route::Refused(Stop::Signal(9)));
    for _ in 0..3 {
        let (read, route) = helper.evidence(&next, &batch());
        assert_eq!(route, Route::Helper);
        assert_eq!(read.unwrap().titles, ["Middlemarch"]);
    }
    assert_eq!(
        *starts.lock().unwrap(),
        2,
        "one helper read the three files"
    );
}

/// The events a capturing subscriber saw while `f` ran, one line each: its level, then its
/// fields.
fn logged<T>(f: impl FnOnce() -> T) -> (T, Vec<String>) {
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<String>>>);
    struct Collector(String);
    impl Visit for Collector {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.0.push_str(&format!(" {}={value:?}", field.name()));
        }
    }
    impl<S: tracing::Subscriber> Layer<S> for Captured {
        fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
            let mut line = Collector(event.metadata().level().to_string());
            event.record(&mut line);
            self.0.lock().unwrap().push(line.0);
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
fn a_helper_that_does_not_start_leaves_the_file_unread_and_the_next_read_tries_again() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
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
        // Takes its limits, then says what no helper says.
        (
            "unready",
            Box::new(sh(format!(
                "printf '%s\\n' '{}'; read setup; printf 'ready, or nearly\\n'; read request",
                handshake()
            ))),
        ),
    ];
    for (name, command) in cases {
        let (command, starts) = counted(command);
        let helper = TestHelper::new(command, quick());
        let started = Instant::now();
        let ((read, route), lines) = logged(|| helper.evidence(&p, &batch()));
        assert_eq!(route, Route::Unread, "{name}");
        assert_eq!(
            read.unwrap_err().detail,
            "not read: the PDF reader did not start",
            "{name}"
        );
        assert!(started.elapsed() < Duration::from_secs(5), "{name}");
        let warned = |lines: &[String]| {
            lines
                .iter()
                .any(|l| l.starts_with("WARN") && l.contains("a PDF is not read"))
        };
        assert!(warned(&lines), "{name}: {lines:?}");
        // Never read here instead, and the next read starts a helper again, saying why only
        // once.
        let before = starts.load(Ordering::SeqCst);
        let ((read, route), lines) = logged(|| helper.marks(&p, &batch()));
        assert_eq!(route, Route::Unread, "{name}");
        assert!(read.is_err(), "{name}");
        assert!(starts.load(Ordering::SeqCst) > before, "{name}");
        assert!(!warned(&lines), "{name}: {lines:?}");
        assert_eq!(helper.pid(), None, "{name}");
    }
}

#[cfg(unix)]
#[test]
fn a_stop_refuses_a_file_for_the_rest_of_its_operation_and_a_second_for_ten_minutes() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    // Reads the metadata, and stops on more.
    let (command, starts) = counted(fake(&format!(
        "case \"$request\" in *'\"read\":\"info\"'*) {INFO};; *) exit 70;; esac"
    )));
    let helper = TestHelper::new(command, quick());
    let refused = Route::Refused(Stop::Exited(EXIT_HEAP));
    let started = || starts.load(Ordering::SeqCst);

    let import = batch();
    assert_eq!(helper.evidence(&p, &import).1, refused);
    assert_eq!(started(), 1);
    // The rest of the import reads no more of it, and what reads less of it is still read.
    let (read, route) = helper.marks(&p, &import);
    assert_eq!(route, refused);
    assert_eq!(read.unwrap_err().detail, "too large to read on this device");
    assert_eq!(helper.evidence(&p, &import).1, refused);
    assert_eq!(started(), 1);
    assert_eq!(helper.info(&p, &import).1, Route::Helper);
    assert_eq!(started(), 2);

    // Another operation reads it again, and stops a second time.
    assert_eq!(helper.evidence(&p, &batch()).1, refused);
    assert_eq!(started(), 2);
    // From then on every operation is refused it at once, the reader's too.
    for reads in [batch(), Operation::interactive()] {
        assert_eq!(helper.evidence(&p, &reads).1, refused);
        assert_eq!(helper.marks(&p, &reads).1, refused);
    }
    assert_eq!(started(), 2);
    assert_eq!(helper.info(&p, &batch()).1, Route::Helper);

    // Another file is read anew, and so is this one once it changes.
    let other = pdf_named(dir.path(), "other.pdf");
    assert!(helper.pid().is_some());
    assert_eq!(helper.evidence(&other, &batch()).1, refused);
    assert_eq!(helper.pid(), None, "the helper was asked, and stopped");
    let before = started();
    std::fs::OpenOptions::new()
        .append(true)
        .open(&p)
        .unwrap()
        .write_all(b"\n")
        .unwrap();
    assert_eq!(helper.evidence(&p, &batch()).1, refused);
    assert_eq!(started(), before + 1);
}

/// Reads on threads begun `apart` from each other, each with its time to an answer.
fn at_once<'a, T: Send>(
    apart: Duration,
    reads: Vec<Box<dyn FnOnce() -> T + Send + 'a>>,
) -> Vec<(T, Duration)> {
    std::thread::scope(|s| {
        let threads: Vec<_> = reads
            .into_iter()
            .enumerate()
            .map(|(n, read)| {
                s.spawn(move || {
                    std::thread::sleep(apart * n as u32);
                    let asked = Instant::now();
                    let t = read();
                    (t, asked.elapsed())
                })
            })
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    })
}

#[cfg(unix)]
#[test]
fn a_read_of_a_file_another_is_reading_waits_for_that_read_and_takes_its_stop() {
    let dir = tempfile::tempdir().unwrap();
    let slow = pdf_named(dir.path(), "slow.pdf");
    let plain = pdf_named(dir.path(), "plain.pdf");
    // Stops on evidence after two seconds, and reads metadata at once.
    let script =
        format!("case \"$request\" in *'\"read\":\"info\"'*) {INFO};; *) sleep 2; exit 72;; esac");
    let unhurried = Limits {
        file_timeout: Duration::from_secs(20),
        ..quick()
    };
    let deadline = Route::Refused(Stop::Exited(EXIT_DEADLINE));

    // In one helper: the second reader of the slow file waits for the first, not behind it, and
    // a plain file waits for the first only.
    let (command, starts) = counted(fake(&script));
    let helper = TestHelper::new(command, unhurried);
    let read = at_once(
        Duration::from_millis(300),
        vec![
            Box::new(|| helper.evidence(&slow, &batch()).1),
            Box::new(|| helper.evidence(&slow, &batch()).1),
            Box::new(|| helper.info(&plain, &batch()).1),
        ],
    );
    assert_eq!(read[0].0, deadline);
    assert_eq!(read[1].0, deadline);
    assert!(read[1].1 < Duration::from_millis(3500), "{read:?}");
    assert_eq!(read[2].0, Route::Helper);
    assert!(read[2].1 < Duration::from_millis(3500), "{read:?}");
    assert_eq!(starts.load(Ordering::SeqCst), 2, "one for each first read");

    // Across helpers: a reader of the file an import is reading waits for the import's read,
    // and starts no helper of its own.
    let (command, starts) = counted(fake(&script));
    let helper = TestHelper::new(command, unhurried);
    let read = at_once(
        Duration::from_millis(300),
        vec![
            Box::new(|| helper.evidence(&slow, &batch()).1),
            Box::new(|| helper.marks(&slow, &Operation::interactive()).1),
        ],
    );
    assert_eq!(read[0].0, deadline);
    assert_eq!(read[1].0, deadline);
    assert!(read[1].1 < Duration::from_millis(3500), "{read:?}");
    assert_eq!(starts.load(Ordering::SeqCst), 1);
}

#[cfg(unix)]
#[test]
fn a_read_waiting_for_its_helper_waits_too_for_its_file_begun_meanwhile_in_the_other() {
    let dir = tempfile::tempdir().unwrap();
    let one = pdf_named(dir.path(), "one.pdf");
    let two = pdf_named(dir.path(), "two.pdf");
    let tally = dir.path().join("scans");
    // Stops on every page's annotations after two seconds, counting each such read; answers
    // metadata after one.
    let script = format!(
        "case \"$request\" in *'\"read\":\"info\"'*) sleep 1; {INFO};; *) echo >> '{}'; sleep 2; exit 72;; esac",
        tally.display()
    );
    let unhurried = Limits {
        file_timeout: Duration::from_secs(20),
        ..quick()
    };
    let helper = TestHelper::new(fake(&script), unhurried);
    let deadline = Route::Refused(Stop::Exited(EXIT_DEADLINE));
    let scans = || {
        std::fs::read_to_string(&tally)
            .unwrap_or_default()
            .lines()
            .count()
    };

    // An import's scan of one.pdf waits for the import helper, busy with two.pdf, while a reader
    // begins the same scan in the other: the import takes the reader's stop, and scans it no
    // second time.
    let read = at_once(
        Duration::from_millis(300),
        vec![
            Box::new(|| helper.info(&two, &batch()).1),
            Box::new(|| helper.marks(&one, &batch()).1),
            Box::new(|| helper.marks(&one, &Operation::interactive()).1),
        ],
    );
    assert_eq!(read[0].0, Route::Helper);
    assert_eq!(read[1].0, deadline);
    assert_eq!(read[2].0, deadline);
    assert_eq!(scans(), 1);
    // One stop, so another operation reads it again.
    assert_eq!(helper.marks(&one, &batch()).1, deadline);
    assert_eq!(scans(), 2);
}

#[test]
fn a_helpers_heap_is_a_quarter_of_the_machines_memory_within_bounds() {
    const GIB: u64 = 1 << 30;
    assert_eq!(heap_limit_for(None), HEAP_FLOOR);
    assert_eq!(heap_limit_for(Some(2 * GIB)), HEAP_FLOOR);
    assert_eq!(heap_limit_for(Some(8 * GIB)), 2 * GIB);
    assert_eq!(heap_limit_for(Some(10 * GIB)), 10 * GIB / 4);
    assert_eq!(heap_limit_for(Some(64 * GIB)), HEAP_CEILING);
    assert_eq!(heap_limit(), heap_limit_for(alloc::physical_memory()));
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    assert!(alloc::physical_memory().is_some_and(|m| m > GIB / 4));
    let limits = Limits::default();
    assert_eq!(limits.heap_bytes, Some(heap_limit()));
    assert_eq!(limits.address_space_bytes, Some(heap_limit() / 2 * 3));
    let halved = limits.halved();
    assert_eq!(halved.heap_bytes, Some(heap_limit() / 2));
    assert_eq!(halved.address_space_bytes, Some(heap_limit() / 2 * 3 / 2));
    assert_eq!(halved.file_timeout, limits.file_timeout);
}

#[cfg(unix)]
#[test]
fn a_helper_is_sent_the_limits_of_this_machine() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    let seen = dir.path().join("setup");
    let helper = TestHelper::new(
        sh(format!(
            "printf '%s\\n' '{}'; read setup; printf '%s\\n' \"$setup\" >> '{}'; printf 'ready\\n'; \
             while read request; do \
               id=$(printf '%s' \"$request\" | sed 's/.*\"id\":\\([0-9]*\\).*/\\1/'); \
               printf 'ack %s\\n' \"$id\"; {EVIDENCE}; \
             done",
            handshake(),
            seen.display()
        )),
        Limits::default(),
    );
    assert_eq!(helper.evidence(&p, &batch()).1, Route::Helper);
    assert_eq!(
        helper.evidence(&p, &Operation::interactive()).1,
        Route::Helper
    );
    let seen = std::fs::read_to_string(&seen).unwrap();
    let setups: Vec<Setup> = seen
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        setups,
        [
            Limits::default().setup(),
            Limits::default().halved().setup()
        ]
    );
    assert_eq!(setups[0].heap_bytes, Some(heap_limit()));
    assert_eq!(setups[0].address_space_bytes, Some(heap_limit() / 2 * 3));
    assert_eq!(setups[1].heap_bytes, Some(heap_limit() / 2));
}

#[cfg(unix)]
#[test]
fn a_helper_that_writes_while_it_has_no_request_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let (command, starts) = counted(fake(&format!("{EVIDENCE}; printf 'unasked\\n'")));
    let helper = TestHelper::new(command, quick());
    for (n, name) in ["one.pdf", "two.pdf", "three.pdf"].into_iter().enumerate() {
        let (read, route) = helper.evidence(&pdf_named(dir.path(), name), &batch());
        assert_eq!(route, Route::Helper, "{name}");
        assert_eq!(read.unwrap().titles, ["Middlemarch"], "{name}");
        assert_eq!(starts.load(Ordering::SeqCst), n + 1, "{name}");
    }
}

#[test]
fn an_answer_is_counted_in_values_before_it_is_parsed() {
    assert_eq!(values(br#"{"a":[1,2,3],"b":"x,[{"}"#), 5);
    assert_eq!(values(br#"["\",[",""]"#), 2);
    assert_eq!(values(b"7"), 0);
}

#[cfg(unix)]
#[test]
fn an_answer_of_too_many_values_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    let few = Limits {
        max_answer_values: 10,
        ..quick()
    };
    let helper = TestHelper::new(
        fake(
            r#"printf '{"id":%s,"body":{"Identity":{"Ok":{"info":{"page_count":null,"title":null},"evidence":{"identifiers":[],"titles":["","","","","","","","","","","",""]}}}}}\n' "$id""#,
        ),
        few,
    );
    let (read, route) = helper.evidence(&p, &batch());
    assert_eq!(route, Route::Refused(Stop::TooLong));
    assert_eq!(read.unwrap_err().detail, "too complex to read");
}

#[cfg(unix)]
#[test]
fn a_question_a_reader_waits_on_is_not_held_up_by_an_import() {
    let dir = tempfile::tempdir().unwrap();
    let book = pdf_named(dir.path(), "book.pdf");
    let other = pdf_named(dir.path(), "other.pdf");
    let slow_imports = Limits {
        file_timeout: Duration::from_secs(20),
        ..quick()
    };
    // Slow over every page's annotations; quick over a file's first pages.
    let helper = TestHelper::new(
        fake(&format!(
            "case \"$request\" in *'\"read\":\"marks\"'*) sleep 4; {MARKS};; *) {EVIDENCE};; esac"
        )),
        slow_imports,
    );
    std::thread::scope(|s| {
        let import = s.spawn(|| helper.marks(&book, &batch()));
        std::thread::sleep(Duration::from_millis(500));
        let importing = helper.pid().expect("the import's helper runs");
        let asked = Instant::now();
        let (read, route) = helper.evidence(&other, &Operation::interactive());
        assert_eq!(route, Route::Helper);
        assert_eq!(read.unwrap().titles, ["Middlemarch"]);
        assert!(
            asked.elapsed() < Duration::from_secs(3),
            "{:?}",
            asked.elapsed()
        );
        assert!(helper.interactive_pid().is_some_and(|p| p != importing));
        assert!(!import.is_finished());
        assert_eq!(import.join().unwrap().1, Route::Helper);
    });
}

#[cfg(unix)]
#[test]
fn a_helper_without_part_of_its_sandbox_reads_all_the_same_and_is_logged_once() {
    let dir = tempfile::tempdir().unwrap();
    // Answers one request and ends, so every read starts another.
    let (command, starts) = counted(sh(format!(
        "printf '%s\\n' '{}'; read setup; printf 'ready without landlock, seccomp\\n'; \
         read request; id=$(printf '%s' \"$request\" | sed 's/.*\"id\":\\([0-9]*\\).*/\\1/'); \
         printf 'ack %s\\n' \"$id\"; {EVIDENCE}",
        handshake()
    )));
    let helper = TestHelper::new(command, quick());
    let (reads, lines) = logged(|| {
        ["one.pdf", "two.pdf"].map(|name| helper.evidence(&pdf_named(dir.path(), name), &batch()))
    });
    for (read, route) in reads {
        assert_eq!(route, Route::Helper);
        assert_eq!(read.unwrap().titles, ["Middlemarch"]);
    }
    assert_eq!(starts.load(Ordering::SeqCst), 2);
    let said: Vec<_> = lines
        .iter()
        .filter(|l| l.contains("without part of its sandbox"))
        .collect();
    assert_eq!(
        said,
        ["WARN message=the PDF helper reads without part of its sandbox missing=landlock, seccomp"],
        "{lines:?}"
    );
    assert_eq!(helper.unsandboxed().as_deref(), Some("landlock, seccomp"));
}

#[test]
fn a_program_that_never_asked_reads_here_and_says_so_once() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    let helper = TestHelper::in_process();
    let ((read, route), lines) = logged(|| helper.evidence(&p, &batch()));
    assert_eq!(route, Route::Here);
    assert_eq!(
        read.unwrap(),
        crate::pdf::identity_here(&opened(&p), None).unwrap().1
    );
    assert!(
        lines.iter().any(|l| l.contains("run_helper_if_asked")),
        "{lines:?}"
    );
    let ((_, route), lines) = logged(|| helper.marks(&p, &batch()));
    assert_eq!(route, Route::Here);
    assert!(
        !lines.iter().any(|l| l.contains("run_helper_if_asked")),
        "{lines:?}"
    );
}

#[test]
fn a_reading_here_refuses_a_file_past_the_size_cap() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    std::fs::OpenOptions::new()
        .write(true)
        .open(&p)
        .unwrap()
        .set_len(crate::preview::MAX_FILE_BYTES + 1)
        .unwrap();
    let helper = TestHelper::in_process();
    let (read, route) = helper.evidence(&p, &batch());
    assert_eq!(route, Route::Here);
    assert_eq!(read.unwrap_err().detail, "too large to read");
    let (read, route) = helper.info(&p, &batch());
    assert_eq!(route, Route::Here);
    assert!(read.unwrap_err().to_string().ends_with("too large to read"));
}

#[test]
fn a_file_past_the_size_cap_is_refused_before_any_helper_is_asked() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    std::fs::OpenOptions::new()
        .write(true)
        .open(&p)
        .unwrap()
        .set_len(crate::preview::MAX_FILE_BYTES + 1)
        .unwrap();
    let helper = TestHelper::new(|| Command::new("/nonexistent/helper"), Limits::default());
    for reads in [batch(), Operation::interactive()] {
        let (read, route) = helper.identity(&p, &reads);
        assert_eq!(
            (read.unwrap_err().detail.as_str(), route),
            ("too large to read", Route::Here)
        );
        let (read, route) = helper.marks(&p, &reads);
        assert_eq!(
            (read.unwrap_err().detail.as_str(), route),
            ("too large to read", Route::Here)
        );
        let (refusal, route) = helper.refusal(&p, &reads);
        assert_eq!(
            (refusal.unwrap().detail.as_str(), route),
            ("too large to read", Route::Here)
        );
    }
    assert_eq!((helper.pid(), helper.interactive_pid()), (None, None));
}

/// A PDF of `objects`, numbered as given, whose table also gives each of `aliases` (number,
/// of) the place of the object `of`.
fn table_pdf(objects: &[(usize, Vec<u8>)], aliases: &[(usize, usize)]) -> Vec<u8> {
    let mut out = b"%PDF-1.5\n".to_vec();
    let mut at = std::collections::BTreeMap::new();
    for (n, body) in objects {
        at.insert(*n, out.len());
        out.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    for (n, same) in aliases {
        at.insert(*n, at[same]);
    }
    let size = at.keys().max().map_or(1, |m| m + 1);
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for n in 1..size {
        match at.get(&n) {
            Some(o) => out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes()),
            None => out.extend_from_slice(b"0000000000 65535 f \n"),
        }
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    out
}

#[test]
fn a_document_read_here_that_holds_past_its_limit_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("copies.pdf");
    let mut stream = b"<< /Length 1048576 >>\nstream\n".to_vec();
    stream.extend_from_slice(&[b' '; 1 << 20]);
    stream.extend_from_slice(b"\nendstream");
    let objects = [
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_vec(),
        ),
        (4, stream),
    ];
    // One stream named as twenty objects, each a copy of it once loaded.
    let aliases: Vec<_> = (5..25).map(|n| (n, 4)).collect();
    std::fs::write(&p, table_pdf(&objects, &aliases)).unwrap();
    let d = crate::preview::load_untrusted(&opened(&p), Some(8 << 20)).unwrap_err();
    assert_eq!(d.detail, "too large to read");
    assert_eq!(PdfUnread::of(&d), PdfUnread::TooLarge);
    assert!(crate::preview::load_untrusted(&opened(&p), Some(32 << 20)).is_ok());
    assert!(crate::preview::load_untrusted(&opened(&p), None).is_ok());
}

#[test]
fn counting_what_a_document_holds_changes_nothing_it_reads() {
    let dir = tempfile::tempdir().unwrap();
    let page = crate::preview::SyntheticPage {
        lines: vec![(72.0, 700.0, 1, "Miss Brooke had that kind of beauty".into())],
        annots: vec![
            "/Subtype /Highlight /Rect [72 695 300 712] /QuadPoints [72 712 300 712 72 695 300 695]"
                .into(),
        ],
    };
    let mut doc =
        lopdf::Document::load_mem(&crate::preview::synthetic_annotated_pdf(&[page])).unwrap();
    // Most of its objects inside object streams, as most files have them.
    let mut modern = Vec::new();
    doc.save_modern(&mut modern).unwrap();
    for (name, bytes) in [
        (
            "plain.pdf",
            crate::pdf::synthetic_pdf(3, Some(b"Middlemarch")),
        ),
        ("modern.pdf", modern),
    ] {
        let p = dir.path().join(name);
        std::fs::write(&p, bytes).unwrap();
        let counted =
            crate::preview::load_untrusted(&opened(&p), Some(crate::preview::MAX_HELD_BYTES));
        let loaded = crate::preview::load_untrusted(&opened(&p), None).unwrap();
        assert!(loaded.objects.len() > 3, "{name}");
        assert!(counted.unwrap().objects == loaded.objects, "{name}");
        let held = Some(crate::preview::MAX_HELD_BYTES);
        assert_eq!(
            crate::pdf::identity_here(&opened(&p), held),
            crate::pdf::identity_here(&opened(&p), None),
            "{name}"
        );
        let marks = crate::preview::marks_here(&opened(&p), None).unwrap();
        assert_eq!(
            crate::preview::marks_here(&opened(&p), held).unwrap(),
            marks,
            "{name}"
        );
    }
}

#[test]
fn the_systems_loader_is_known_by_its_name() {
    for loader in [
        "/lib64/ld-linux-x86-64.so.2",
        "/lib/ld-linux-aarch64.so.1",
        "/lib/ld-musl-x86_64.so.1",
        "/usr/libexec/ld.so",
    ] {
        assert!(is_loader(Path::new(loader)), "{loader}");
    }
    for program in [
        "/usr/bin/bookmole",
        "/opt/ld-tools/bookmole",
        "/usr/bin/ldd",
    ] {
        assert!(!is_loader(Path::new(program)), "{program}");
    }
}

#[cfg(unix)]
#[test]
fn a_pipe_or_a_device_named_as_the_pdf_is_refused_unopened_and_no_helper_asked() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("middlemarch.pdf");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let helper = Arc::new(TestHelper::new(fake(EVIDENCE), quick()));
    for path in [fifo, PathBuf::from("/dev/null")] {
        let (sent, came) = std::sync::mpsc::channel();
        let asking = Arc::clone(&helper);
        // Opening a pipe to read waits for a writer, here forever.
        std::thread::spawn(move || {
            let evidence = asking.evidence(&path, &batch());
            let marks = asking.marks(&path, &batch());
            let info = asking.info(&path, &batch());
            sent.send((evidence, marks, info)).unwrap();
        });
        let ((evidence, e_route), (marks, m_route), (info, i_route)) =
            came.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(evidence.unwrap_err().detail, "not a file");
        assert_eq!(marks.unwrap_err().detail, "not a file");
        assert!(info.unwrap_err().to_string().ends_with(": not a file"));
        assert_eq!([e_route, m_route, i_route], [Route::Here; 3]);
    }
    assert_eq!(helper.pid(), None);
}

#[test]
fn a_file_swapped_after_it_is_opened_is_read_as_it_was_opened() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    let first = std::fs::read(&p).unwrap();
    let pdf = Pdf::open(&p).unwrap();
    let other = dir.path().join("other.pdf");
    std::fs::write(
        &other,
        crate::pdf::synthetic_pdf(5, Some(b"Daniel Deronda")),
    )
    .unwrap();
    std::fs::rename(&other, &p).unwrap();
    assert_eq!(pdf.bytes().unwrap(), first);
    assert_eq!(
        crate::pdf::info_here(&pdf, None).unwrap().title.as_deref(),
        Some("Middlemarch")
    );
}

#[test]
fn a_file_that_grows_or_shrinks_after_it_is_opened_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    let grown = Pdf::open(&p).unwrap();
    let mut file = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
    file.write_all(b"%%EOF\n").unwrap();
    let shrunk = Pdf::open(&p).unwrap();
    file.set_len(64).unwrap();
    for pdf in [grown, shrunk] {
        assert_eq!(pdf.bytes().unwrap_err().detail, "changed while it was read");
    }
}

#[test]
fn a_file_rewritten_to_its_own_length_after_it_is_opened_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    let pdf = Pdf::open(&p).unwrap();
    let (len, modified) = pdf.stamp();
    let mut file = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
    file.write_all(&vec![b' '; usize::try_from(len).unwrap()])
        .unwrap();
    file.set_modified(modified.unwrap() + Duration::from_secs(10))
        .unwrap();
    assert_eq!(std::fs::metadata(&p).unwrap().len(), len);
    assert_eq!(pdf.bytes().unwrap_err().detail, "changed while it was read");
}

#[test]
fn a_file_past_the_cap_is_refused_by_what_its_descriptor_says() {
    let dir = tempfile::tempdir().unwrap();
    let past = crate::preview::MAX_FILE_BYTES + 1;
    // Handed over past the cap.
    let large = dir.path().join("large.pdf");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&large)
        .unwrap();
    file.set_len(past).unwrap();
    let Err(refused) = Pdf::of(file, &large) else {
        panic!("a file past the cap was taken");
    };
    assert_eq!(refused.detail, "too large to read");
    // Within it when the program opened it, past it by the time it is handed over.
    let p = pdf(dir.path());
    let opened = Pdf::open(&p).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&p)
        .unwrap()
        .set_len(past)
        .unwrap();
    let handed = opened.file().try_clone().unwrap();
    let Err(refused) = Pdf::of(handed, &p) else {
        panic!("a file grown past the cap was taken");
    };
    assert_eq!(refused.detail, "too large to read");
}

#[cfg(target_os = "linux")]
#[test]
fn a_helper_that_cannot_be_handed_the_file_leaves_it_unread_without_waiting() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    let closed = sh(format!(
        "exec 3<&-; printf '%s\\n' '{}'; read setup; printf 'ready\\n'; \
         while read request; do sleep 60; done",
        handshake()
    ));
    let helper = TestHelper::new(closed, quick());
    let started = Instant::now();
    let (read, route) = helper.evidence(&p, &batch());
    assert_eq!(route, Route::Unread);
    assert!(read.is_err());
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_helper_is_handed_the_file_on_its_channel() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    let channel = dir.path().join("channel");
    let then = format!(
        "readlink /proc/$$/fd/3 > '{}'; {EVIDENCE}",
        channel.display()
    );
    let helper = TestHelper::new(fake(&then), quick());
    let (read, route) = helper.evidence(&p, &batch());
    assert_eq!(route, Route::Helper);
    assert!(read.is_ok());
    let channel = std::fs::read_to_string(&channel).unwrap();
    assert!(channel.starts_with("socket:"), "{channel}");
}

/// Ended, and not yet waited for by whoever now holds it.
#[cfg(target_os = "linux")]
fn zombie(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| {
        s.rsplit(") ")
            .next()
            .is_some_and(|rest| rest.starts_with('Z'))
    })
}

/// A helper that answers once, then ignores the end of its input.
#[cfg(unix)]
fn deaf() -> impl Fn() -> Command + Send + Sync + 'static {
    fake(&format!("{EVIDENCE}; exec sleep 600"))
}

#[cfg(unix)]
#[test]
fn a_helper_that_ignores_the_end_of_its_input_is_ended_by_its_program_unless_reading() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    let helper = TestHelper::new(deaf(), quick());
    let (_, route) = helper.evidence(&p, &batch());
    assert_eq!(route, Route::Helper);
    let pid = helper.pid().unwrap();
    helper.end_idle();
    assert!(gone(pid), "{pid}");
    assert_eq!(helper.pid(), None);

    // A reading helper is left to its read.
    let unhurried = Limits {
        file_timeout: Duration::from_secs(10),
        ..quick()
    };
    let slow = TestHelper::new(fake(&format!("sleep 2; {EVIDENCE}")), unhurried);
    std::thread::scope(|s| {
        let reading = s.spawn(|| slow.evidence(&p, &batch()));
        while slow.pid().is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(200));
        slow.end_idle();
        assert!(slow.pid().is_some());
        assert_eq!(reading.join().unwrap().1, Route::Helper);
    });
}

/// Run by `a_helper_that_ignores_the_end_of_its_input_ends_with_its_program` as that program, in
/// a process of its own, which ends with its helper running and without ending it.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "run by another test"]
fn a_program_that_ends_with_its_helper_running() {
    let Some(written) = std::env::var_os("BOOKMOLE_TEST_HELPER_PID") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    let helper = TestHelper::new(deaf(), quick());
    let (_, route) = helper.evidence(&p, &batch());
    assert_eq!(route, Route::Helper);
    std::fs::write(written, helper.pid().unwrap().to_string()).unwrap();
    std::process::exit(0);
}

#[cfg(target_os = "linux")]
#[test]
fn a_helper_that_ignores_the_end_of_its_input_ends_with_its_program() {
    let dir = tempfile::tempdir().unwrap();
    let written = dir.path().join("pid");
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "pdf_helper::tests::a_program_that_ends_with_its_helper_running",
            "--ignored",
        ])
        .env("BOOKMOLE_TEST_HELPER_PID", &written)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let pid: u32 = std::fs::read_to_string(&written).unwrap().parse().unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while !(gone(pid) || zombie(pid)) {
        assert!(
            Instant::now() < until,
            "the helper {pid} outlived its program"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn the_programs_own_file_reads_as_a_helper_must_read_it() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("trial.pdf");
    std::fs::write(&p, trial_pdf().unwrap()).unwrap();
    let (_, evidence) = crate::pdf::identity_here(&opened(&p), None).unwrap();
    assert!(trial_read(&evidence), "{evidence:?}");
    // Its text alone is past where the C library's allocator maps memory of its own.
    assert!(std::fs::metadata(&p).unwrap().len() < 64 << 10);
}

/// An answer of evidence to the request whose id is in `$id`: what the program's own file says.
#[cfg(target_os = "linux")]
const TRIAL: &str = r#"printf '{"id":%s,"body":{"Identity":{"Ok":{"info":{"page_count":1,"title":"Middlemarch"},"evidence":{"identifiers":[],"titles":["Middlemarch","A Study of Provincial Life"]}}}}}\n' "$id""#;

#[cfg(target_os = "linux")]
#[test]
fn a_helper_that_cannot_read_the_programs_own_file_reads_no_other_and_refuses_none() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    let (program, starts) = counted(fake(EVIDENCE));
    let helper = TestHelper::tried(program, quick());
    let (reads, logs) = logged(|| [0, 1].map(|_| helper.evidence(&p, &batch())));
    for (read, route) in reads {
        assert_eq!(route, Route::Unread);
        assert_eq!(read.unwrap_err().detail, NOT_STARTED);
    }
    // Each read starts a helper and asks it; the file was not what stopped either.
    assert_eq!(starts.load(Ordering::SeqCst), 2);
    let warned: Vec<_> = logs.iter().filter(|l| l.starts_with("WARN")).collect();
    assert_eq!(warned.len(), 1, "{logs:?}");
    assert!(warned[0].contains(REFUSES), "{logs:?}");

    let (program, starts) = counted(fake(TRIAL));
    let helper = TestHelper::tried(program, quick());
    for _ in 0..2 {
        assert_eq!(helper.evidence(&p, &batch()).1, Route::Helper);
    }
    assert_eq!(starts.load(Ordering::SeqCst), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn a_helper_that_fails_the_programs_own_file_is_logged_with_how() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    let refused = format!("exit {EXIT_REFUSED}");
    let unmapped = format!("exit {EXIT_SYSTEM_MEMORY}");
    for (then, why) in [
        // Not `SIGSEGV`: the system may take longer than the file's time over its core.
        ("kill -TERM $$", CRASHED),
        ("exec sleep 60", SLOW),
        (refused.as_str(), REFUSES),
        (unmapped.as_str(), REFUSES),
        (EVIDENCE, REFUSES),
    ] {
        let helper = TestHelper::tried(fake(then), quick());
        let ((read, route), logs) = logged(|| helper.evidence(&p, &batch()));
        assert_eq!(route, Route::Unread, "{then}");
        assert_eq!(read.unwrap_err().detail, NOT_STARTED, "{then}");
        let warned: Vec<_> = logs.iter().filter(|l| l.starts_with("WARN")).collect();
        assert_eq!(warned.len(), 1, "{then}: {logs:?}");
        assert!(warned[0].contains(why), "{then}: {logs:?}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_helper_refused_a_read_of_its_file_leaves_it_unread_and_unrefused() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    let helper = TestHelper::new(fake(&format!("exit {EXIT_REFUSED}")), quick());
    let reads = batch();
    let ((first, second), logs) =
        logged(|| (helper.evidence(&p, &reads), helper.evidence(&p, &reads)));
    for (read, route) in [first, second] {
        assert_eq!(route, Route::Unread);
        assert_eq!(read.unwrap_err().detail, NOT_STARTED);
    }
    assert!(
        logs.iter()
            .any(|l| l.starts_with("WARN") && l.contains(REFUSES)),
        "{logs:?}"
    );
    let helper = TestHelper::new(fake(EVIDENCE), quick());
    assert_eq!(helper.evidence(&p, &reads).1, Route::Helper);
}

#[test]
fn a_helpers_cpu_limit_ends_it_a_second_after_its_time_and_is_never_raised() {
    let infinity = u64::MAX;
    assert_eq!(cpu_limits(1, 35, infinity, true), Some([36, 37]));
    assert_eq!(cpu_limits(1, 35, infinity, false), Some([36, 37]));
    // Within the second it had: its limits stand.
    assert_eq!(cpu_limits(1, 35, 37, false), Some([36, 37]));
    // A second more used: they would rise.
    assert_eq!(cpu_limits(2, 35, 37, false), None);
    // Under a hard limit lower than it asks, one that has read nothing takes what it leaves.
    assert_eq!(cpu_limits(1, 35, 10, true), Some([10, 10]));
    assert_eq!(cpu_limits(1, 35, 10, false), None);
}

#[cfg(target_os = "linux")]
#[test]
fn a_helper_that_ignores_its_cpu_limit_is_killed_a_second_later_for_that_limit() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    let limits = Limits {
        cpu_seconds: Some(1),
        file_timeout: Duration::from_secs(60),
        ..quick()
    };
    let helper = TestHelper::new(fake("trap '' XCPU; while :; do :; done"), limits);
    let started = Instant::now();
    let (read, route) = helper.evidence(&p, &batch());
    assert_eq!(
        route,
        Route::Refused(Stop::CpuLimit),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(read.unwrap_err().detail, TOO_COMPLEX);
    assert!(
        started.elapsed() < Duration::from_secs(45),
        "{:?}",
        started.elapsed()
    );
    // Killed within its time, as the system's out-of-memory killer kills it.
    let helper = TestHelper::new(fake("kill -KILL $$"), limits);
    let (read, route) = helper.evidence(&p, &batch());
    assert_eq!(route, Route::Refused(Stop::Signal(SIGKILL)));
    assert_eq!(read.unwrap_err().detail, TOO_LARGE);
}

#[cfg(target_os = "linux")]
#[test]
fn a_helper_whose_cpu_limit_would_have_to_be_raised_for_the_next_file_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let p = pdf(dir.path());
    // The first request takes a second and a half of CPU time, counted as `/proc` counts it.
    let burn = r#"if [ "$id" = 1 ]; then
        while read -r a b c d e f g h i j k l m u s rest < /proc/$$/stat; [ $((u + s)) -lt 150 ]; do :; done;
      fi"#;
    let (program, starts) = counted(fake(&format!("{burn}; {EVIDENCE}")));
    let limits = Limits {
        cpu_seconds: Some(5),
        file_timeout: Duration::from_secs(60),
        ..quick()
    };
    let helper = TestHelper::new(program, limits);
    for _ in 0..2 {
        assert_eq!(helper.evidence(&p, &batch()).1, Route::Helper);
    }
    assert_eq!(starts.load(Ordering::SeqCst), 2);
}
