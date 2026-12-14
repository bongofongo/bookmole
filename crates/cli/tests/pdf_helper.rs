//! The binary as its own PDF helper, held to its limits: files that would take a reading past
//! its memory or time end the helper and are refused, the program goes on, and every other file
//! reads as it does in-process. Memory is measured from outside, in `/proc`.

/// What a reader is told of a file whose reading ran out of memory.
#[cfg(target_os = "linux")]
const TOO_LARGE: &str = "too large to read on this device";

mod sandbox;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use bookmole::pdf_helper::{EXIT_DEADLINE, EXIT_HEAP, EXIT_SYSTEM_MEMORY};
use bookmole::pdf_helper::{HEAP_CEILING, Limits, Operation, Route, Stop, TestHelper};
use bookmole::preview::{MAX_FILE_BYTES, SyntheticPage};

const MIB: u64 = 1 << 20;

/// Each helper first asked to read the program's own file, as a program's is.
fn helper(root: &Path, limits: Limits) -> TestHelper {
    let root = root.to_path_buf();
    TestHelper::tried(move || sandbox::command(&root), limits)
}

/// Nothing but what a test turns on: no heap count, no system limits, and clocks far away.
fn bare() -> Limits {
    Limits {
        heap_bytes: None,
        address_space_bytes: None,
        cpu_seconds: None,
        helper_deadline: None,
        file_timeout: Duration::from_secs(120),
        ..Limits::default()
    }
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

/// A classic PDF of `objects`, numbered as given, with a table of where each starts; each of
/// `aliases` names, by a number of its own, the object at the start of another.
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

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut s = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    s.extend_from_slice(data);
    s.extend_from_slice(b"\nendstream");
    s
}

const FONT: &[u8] = b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>";
const TEXT: &[u8] = b"BT /F1 12 Tf 72 700 Td (Miss Brooke had that kind of beauty) Tj ET";
const MARK: &[u8] = b"<< /Type /Annot /Subtype /Highlight /Rect [72 695 300 712] \
    /QuadPoints [72 712 300 712 72 695 300 695] >>";

/// One page drawing `contents`, with a highlight, so both its first-page text and the words
/// under its marks are read.
fn one_page(contents: &str, extra: Vec<(usize, Vec<u8>)>) -> Vec<u8> {
    let mut objects = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {contents} \
                 /Annots [5 0 R] /Resources << /Font << /F1 10 0 R >> >> >>"
            )
            .into_bytes(),
        ),
        (5, MARK.to_vec()),
        (10, FONT.to_vec()),
    ];
    objects.extend(extra);
    table_pdf(&objects, &[])
}

/// Names of the stream in [`copies_of_one_stream`] past the original: 512 MiB in all, past what
/// the memory tests let a helper hold and within what the measure lets lopdf load.
#[cfg(target_os = "linux")]
const COPIES: usize = 63;

/// A page and one stream of 8 MiB that the table names `copies` times over, each name read
/// into memory of its own: a file of 8 MiB that asks for `copies` times that.
#[cfg(target_os = "linux")]
fn copies_of_one_stream(copies: usize) -> Vec<u8> {
    let mut objects = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>".to_vec(),
        ),
        (4, stream("", TEXT)),
    ];
    objects.push((20, stream("", &vec![b' '; 8 << 20])));
    let aliases: Vec<(usize, usize)> = (21..21 + copies).map(|n| (n, 20)).collect();
    table_pdf(&objects, &aliases)
}

/// A page whose content is one byte under a PNG predictor rows of `columns` bytes wide.
fn wide_rows(columns: u64) -> Vec<u8> {
    // zlib of the single byte 2.
    const ONE: &[u8] = &[120, 156, 99, 2, 0, 0, 3, 0, 3];
    one_page(
        "4 0 R",
        vec![(
            4,
            stream(
                &format!(
                    "/Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns {columns} >>"
                ),
                ONE,
            ),
        )],
    )
}

/// A page whose contents list, `refs` times, a stream that takes `kb` KiB of empty deflate
/// blocks to inflate to nothing: slow, in little memory.
#[cfg(target_os = "linux")]
fn slow_contents(kb: usize, refs: usize) -> Vec<u8> {
    let mut z = vec![0x78, 0x01];
    for _ in 0..(kb * 1024 / 5).max(1) {
        z.extend_from_slice(&[0, 0, 0, 0xff, 0xff]);
    }
    z.extend_from_slice(&[1, 0, 0, 0xff, 0xff, 0, 0, 0, 1]);
    let contents = format!("[7 0 R {}]", "6 0 R ".repeat(refs));
    one_page(
        &contents,
        vec![
            (6, stream("/Filter /FlateDecode", &z)),
            (7, stream("", TEXT)),
        ],
    )
}

/// A page whose `/Parent` is the first of `depth` dictionaries, each the parent of the one before.
fn deep_parents(depth: usize) -> Vec<u8> {
    let mut objects = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 20 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
              /Annots [5 0 R] /Resources << /Font << /F1 10 0 R >> >> >>"
                .to_vec(),
        ),
        (4, stream("", TEXT)),
        (5, MARK.to_vec()),
        (10, FONT.to_vec()),
    ];
    for d in 0..depth {
        let body = if d + 1 < depth {
            format!("<< /Parent {} 0 R >>", 21 + d).into_bytes()
        } else {
            b"<< >>".to_vec()
        };
        objects.push((20 + d, body));
    }
    table_pdf(&objects, &[])
}

fn plain(dir: &Path) -> PathBuf {
    write(
        dir,
        "middlemarch.pdf",
        &bookmole::pdf::synthetic_pdf(3, Some(b"Middlemarch")),
    )
}

/// A process's `field` from `/proc/<pid>/status`, in bytes.
fn status(pid: u32, field: &str) -> Option<u64> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    text.lines().find_map(|l| {
        l.strip_prefix(field)?
            .trim()
            .strip_suffix("kB")?
            .trim()
            .parse::<u64>()
            .ok()
            .map(|kb| kb * 1024)
    })
}

/// The most a process was seen to hold: resident (`VmHWM`) and address space (`VmPeak`).
#[derive(Debug, Default, Clone, Copy)]
struct Peak {
    resident: u64,
    address_space: u64,
}

impl Peak {
    fn see(&mut self, pid: u32) {
        if let Some(r) = status(pid, "VmHWM:") {
            self.resident = self.resident.max(r);
        }
        if let Some(a) = status(pid, "VmPeak:") {
            self.address_space = self.address_space.max(a);
        }
    }
}

/// Runs `read` while watching the helper from outside; how long it took and the most the
/// helper was seen to hold.
fn watched<T: Send>(helper: &TestHelper, read: impl FnOnce() -> T + Send) -> (T, Duration, Peak) {
    let started = Instant::now();
    let mut peak = Peak::default();
    let out = std::thread::scope(|s| {
        let reading = s.spawn(read);
        while !reading.is_finished() {
            if let Some(pid) = helper.pid() {
                peak.see(pid);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        reading.join().unwrap()
    });
    (out, started.elapsed(), peak)
}

#[cfg(target_os = "linux")]
fn this_process() -> u64 {
    status(std::process::id(), "VmHWM:").unwrap_or(0)
}

#[test]
fn every_pdf_reads_the_same_in_a_helper_as_in_this_process() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("pdfs");
    std::fs::create_dir_all(&dir).unwrap();
    let quad = |from: f64, to: f64| {
        let (x0, x1) = (72.0 + 7.2 * from, 72.0 + 7.2 * to);
        format!(
            "/Rect [{x0:.1} 697 {x1:.1} 712] /QuadPoints [{x0:.1} 712 {x1:.1} 712 {x0:.1} 697 {x1:.1} 697]"
        )
    };
    let pages = [
        SyntheticPage {
            lines: vec![(72.0, 700.0, 1, "Miss Brooke had that kind of beauty".into())],
            annots: vec![
                format!(
                    "/Subtype /Highlight {} /C [1 1 0] /NM (nm-high) /Contents (why) \
                     /M (D:20260105211408+01'00')",
                    quad(5.0, 11.0)
                ),
                format!("/Subtype /Underline {} /NM (nm-under)", quad(12.0, 16.0)),
                format!("/Subtype /StrikeOut {} /NM (nm-strike)", quad(0.0, 4.0)),
                "/Subtype /Text /Rect [300 600 320 620] /NM (nm-sticky) /Contents (a note)".into(),
                "/Subtype /FreeText /Rect [50 500 250 530] /Contents (typed)".into(),
            ],
        },
        SyntheticPage {
            lines: vec![(72.0, 700.0, 2, "set in helvetica with no widths".into())],
            annots: vec![format!("/Subtype /Highlight {}", quad(0.0, 8.0))],
        },
    ];
    let xmp = "<x:xmpmeta><rdf:RDF><rdf:Description prism:doi=\"10.1000/xyz123\">\
               <dc:title><rdf:Alt><rdf:li>Middlemarch</rdf:li></rdf:Alt></dc:title>\
               </rdf:Description></rdf:RDF></x:xmpmeta>";
    let annotated = bookmole::preview::synthetic_annotated_pdf_with(
        &pages,
        &[("Title", "Middlemarch"), ("Subject", "arXiv:2101.00001")],
        Some(xmp),
    );
    let first_page = bookmole::pdf::SyntheticPdf {
        pages: 60,
        text: vec![vec![
            bookmole::pdf::SyntheticText::at(72.0, 720.0, 24.0, "Middlemarch"),
            bookmole::pdf::SyntheticText::at(72.0, 690.0, 10.0, "A Study of Provincial Life"),
            bookmole::pdf::SyntheticText::at(72.0, 670.0, 10.0, "doi: 10.1000/xyz123"),
            bookmole::pdf::SyntheticText::at(72.0, 650.0, 10.0, "ISBN 978-0-14-143954-9"),
        ]],
        info: vec![("Title".into(), b"Microsoft Word - middlemarch.doc".to_vec())],
        xmp: None,
    }
    .build();
    let titled = bookmole::pdf::synthetic_pdf(864, Some(b"Middlemarch"));
    let encrypted = String::from_utf8_lossy(&titled)
        .replace(
            "trailer\n<<",
            "trailer\n<< /Encrypt << /Filter /Standard /V 1 /R 2 /O (x) /U (x) /P -4 >>",
        )
        .into_bytes();
    let paths = [
        write(&dir, "annotated.pdf", &annotated),
        write(
            &dir,
            "labelled.pdf",
            &bookmole::preview::synthetic_annotated_pdf_in_catalog(
                &pages,
                "/PageLabels << /Nums [0 << /S /r >> 1 << /S /D /P (A-) >>] >>",
            ),
        ),
        write(&dir, "first-page.pdf", &first_page),
        write(&dir, "titled.pdf", &titled),
        write(&dir, "empty.pdf", &bookmole::pdf::synthetic_pdf(0, None)),
        write(&dir, "truncated.pdf", &annotated[..annotated.len() / 2]),
        write(&dir, "encrypted.pdf", &encrypted),
        write(&dir, "not-a-pdf.pdf", b"Middlemarch, chapter one"),
        dir.join("missing.pdf"),
        dir.clone(),
    ];
    let helper = helper(root.path(), Limits::default());
    let here = TestHelper::in_process();
    for p in &paths {
        // What is no file to open, the program refuses itself.
        let read_by = if p.is_file() {
            Route::Helper
        } else {
            Route::Here
        };
        let (a, route) = helper.info(p, &Operation::batch());
        assert_eq!(route, read_by, "{}", p.display());
        let (b, _) = here.info(p, &Operation::batch());
        assert_eq!(format!("{a:?}"), format!("{b:?}"), "{}", p.display());
        let (a, route) = helper.evidence(p, &Operation::batch());
        assert_eq!(route, read_by, "{}", p.display());
        let (b, _) = here.evidence(p, &Operation::batch());
        assert_eq!(a, b, "{}", p.display());
        let (a, route) = helper.marks(p, &Operation::batch());
        assert_eq!(route, read_by, "{}", p.display());
        let (b, _) = here.marks(p, &Operation::batch());
        assert_eq!(a, b, "{}", p.display());
    }
}

/// `path` quoted for `sh`.
#[cfg(unix)]
fn quoted(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', r"'\''"))
}

#[cfg(unix)]
#[test]
fn a_helper_starts_with_none_of_the_programs_environment_in_the_temporary_folder() {
    const SENTINEL: &str = "BOOKMOLE_SENTINEL_THE_HELPER_MUST_NOT_SEE";
    let root = tempfile::tempdir().unwrap();
    let seen = root.path().join("seen");
    // The helper as started writes down what it was given, then becomes the program, which as
    // a helper opens no library; the sandbox's folders are named all the same.
    let script = format!(
        "{{ env; echo \"cwd=$(pwd -P)\"; }} > {seen}; \
         HOME={home} BOOKMOLE_DATA_DIR={data} exec {bin} \"$@\"",
        seen = quoted(&seen),
        home = quoted(&root.path().join("home")),
        data = quoted(&root.path().join("data")),
        bin = quoted(Path::new(sandbox::BIN)),
    );
    let at = root.path().to_path_buf();
    let helper = TestHelper::tried(
        move || {
            let mut sh = sandbox::command_of_script(&at, &script);
            sh.env(SENTINEL, "set by the program");
            sh
        },
        Limits::default(),
    );
    let (read, route) = helper.info(&plain(root.path()), &Operation::batch());
    assert_eq!(route, Route::Helper);
    assert_eq!(read.unwrap().title.as_deref(), Some("Middlemarch"));
    let seen = std::fs::read_to_string(&seen).unwrap();
    for name in [SENTINEL, "HOME", "BOOKMOLE_DATA_DIR"] {
        let set = format!("{name}=");
        assert!(!seen.lines().any(|l| l.starts_with(&set)), "{seen}");
    }
    let cwd = seen.lines().find_map(|l| l.strip_prefix("cwd=")).unwrap();
    // The folder itself, which the helper works in; nothing is written to it.
    #[allow(clippy::disallowed_methods)]
    let temp = std::env::temp_dir();
    assert_eq!(Path::new(cwd), temp.canonicalize().unwrap(), "{seen}");
}

/// Where the kernel lacks a part of the sandbox, what that part holds is not asked of it.
#[cfg(target_os = "linux")]
#[test]
fn a_helper_reads_files_and_can_do_nothing_else() {
    use std::os::unix::fs::MetadataExt;
    let root = tempfile::tempdir().unwrap();
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let dir = root.path().join(format!("probe-{port}"));
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("secret"), "Middlemarch, in Dorothea's hand").unwrap();
    let keep = dir.join("keep");
    std::fs::write(&keep, "Middlemarch").unwrap();
    let kept = std::fs::metadata(&keep).unwrap();
    let held = root.path().join("held");
    std::fs::write(&held, "held open by the program").unwrap();
    let r = root.path().to_path_buf();
    let helper = TestHelper::tried(
        move || sandbox::command_holding(&r, &held),
        Limits::default(),
    );
    let (attempts, route) = helper.probe(&dir);
    assert_eq!(route, Route::Helper);
    let attempts = attempts.unwrap();
    let refused = |act: &str| {
        let a = attempts.iter().find(|a| a.act == act).unwrap();
        a.refused.clone()
    };
    let missing = helper.unsandboxed().unwrap_or_default();
    let landlock = !missing.split(", ").any(|m| m == "landlock");
    let seccomp = !missing.contains("seccomp");
    if !missing.is_empty() {
        eprintln!("SKIPPED: what this kernel's sandbox lacks: {missing}");
    }
    // It holds nothing the program held open but the folder it was handed.
    assert!(refused("inherit").is_some(), "{attempts:?}");
    if seccomp {
        for a in attempts.iter().filter(|a| a.act != "inherit") {
            let why = a.refused.clone().unwrap_or_default();
            assert!(why.contains("Operation not permitted"), "{attempts:?}");
        }
    }
    if seccomp {
        for act in ["stat", "clock"] {
            assert!(refused(act).is_some(), "{act}: {attempts:?}");
        }
    }
    if landlock || seccomp {
        for act in [
            "read", "environ", "terminal", "write", "remove", "rename", "exec", "connect",
        ] {
            assert!(refused(act).is_some(), "{act}: {attempts:?}");
        }
    }
    let root_user = std::fs::metadata("/proc/self").unwrap().uid() == 0;
    if seccomp || !root_user {
        assert!(refused("thread").is_some(), "{attempts:?}");
    }
    assert!(!dir.join("written").exists());
    assert!(!dir.join("moved").exists());
    assert_eq!(std::fs::read_to_string(&keep).unwrap(), "Middlemarch");
    let now = std::fs::metadata(&keep).unwrap();
    assert_eq!(now.mode(), kept.mode());
    assert_eq!(now.mtime(), kept.mtime());
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    // And it still reads.
    let p = plain(root.path());
    let (read, route) = helper.evidence(&p, &Operation::batch());
    assert_eq!(route, Route::Helper);
    assert_eq!(read.unwrap().titles, ["Middlemarch"]);
}

/// A helper started with `SIGXCPU` ignored is ended by it all the same, not killed a second later.
#[cfg(target_os = "linux")]
#[test]
fn a_helper_started_with_its_cpu_signal_ignored_is_ended_by_it() {
    const SIGXCPU: i32 = 24;
    let root = tempfile::tempdir().unwrap();
    let slow = write(root.path(), "slow.pdf", &slow_contents(64, 100_000));
    let dir = root.path().to_path_buf();
    let helper = TestHelper::tried(
        move || sandbox::command_ignoring_cpu_signal(&dir),
        Limits {
            cpu_seconds: Some(1),
            ..bare()
        },
    );
    let (read, route) = helper.marks(&slow, &Operation::batch());
    assert_eq!(route, Route::Refused(Stop::Signal(SIGXCPU)));
    assert_eq!(read.unwrap_err().detail, "too complex to read");
    let (read, route) = helper.marks(&plain(root.path()), &Operation::batch());
    assert_eq!(route, Route::Helper);
    assert!(read.is_ok());
}

/// A fault off any stack's guard, as a reading gone wrong in a way no limit catches, ends the
/// helper at once rather than at the end of the file's time.
#[cfg(unix)]
#[test]
fn a_fault_in_a_helper_ends_it_at_once() {
    let root = tempfile::tempdir().unwrap();
    let helper = helper(
        root.path(),
        Limits {
            file_timeout: Duration::from_secs(60),
            ..bare()
        },
    );
    let started = Instant::now();
    let route = helper.fault(&plain(root.path()));
    assert_eq!(
        route,
        Route::Refused(Stop::Signal(11)),
        "{:?}",
        started.elapsed()
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
    let (read, route) = helper.evidence(&plain(root.path()), &Operation::batch());
    assert_eq!(route, Route::Helper);
    assert_eq!(read.unwrap().titles, ["Middlemarch"]);
}

#[test]
fn a_pdf_named_relative_to_the_program_is_read_by_its_helper() {
    // Relative to this package's folder, where tests run; from the helper's folder it is nothing.
    let relative = Path::new(
        "../../corpus/generated/calibre/library/Jonathan Swift/A Modest Proposal (15)/\
         A Modest Proposal - Jonathan Swift.pdf",
    );
    assert!(relative.is_file(), "{}", relative.display());
    let root = tempfile::tempdir().unwrap();
    let helper = helper(root.path(), Limits::default());
    let here = TestHelper::in_process();
    let (read, route) = helper.info(relative, &Operation::batch());
    assert_eq!(route, Route::Helper);
    assert_eq!(
        format!("{read:?}"),
        format!("{:?}", here.info(relative, &Operation::batch()).0)
    );
    assert!(read.unwrap().title.is_some());
    let (read, route) = helper.evidence(relative, &Operation::batch());
    assert_eq!(route, Route::Helper);
    assert_eq!(read, here.evidence(relative, &Operation::batch()).0);
    assert!(read.is_ok());
}

#[cfg(target_os = "linux")]
#[test]
fn a_pdf_past_the_heap_cap_ends_the_helper_alone_and_the_next_is_read() {
    // The heap count alone, as on macOS, where no system limit holds memory; the system limit
    // here is far past it, there only so a count that failed cannot take the machine's memory.
    let root = tempfile::tempdir().unwrap();
    let cap = 256 * MIB;
    let limits = Limits {
        heap_bytes: Some(cap),
        address_space_bytes: Some(4 * cap),
        ..bare()
    };
    let helper = helper(root.path(), limits);
    let bomb = write(root.path(), "copies.pdf", &copies_of_one_stream(COPIES));
    let before = this_process();
    let ((read, route), took, peak) = watched(&helper, || helper.marks(&bomb, &Operation::batch()));
    assert_eq!(route, Route::Refused(Stop::Exited(EXIT_HEAP)), "{took:?}");
    assert_eq!(read.unwrap_err().detail, TOO_LARGE);
    assert!(peak.resident > 0, "the helper was never seen");
    assert!(
        peak.resident < cap + 128 * MIB,
        "the helper held {} MiB",
        peak.resident / MIB
    );
    assert!(
        this_process() < before + cap,
        "this process grew past the cap"
    );
    let p = plain(root.path());
    let (read, route) = helper.evidence(&p, &Operation::batch());
    assert_eq!(route, Route::Helper);
    assert_eq!(read.unwrap().titles, ["Middlemarch"]);
}

#[cfg(target_os = "linux")]
#[test]
fn a_pdf_past_the_address_space_ends_the_helper() {
    // The system limit before the heap count, which is set past it only so a limit that failed
    // cannot take the machine's memory.
    let root = tempfile::tempdir().unwrap();
    let space = 384 * MIB;
    let limits = Limits {
        address_space_bytes: Some(space),
        heap_bytes: Some(space + 256 * MIB),
        ..bare()
    };
    let helper = helper(root.path(), limits);
    let bomb = write(root.path(), "copies.pdf", &copies_of_one_stream(COPIES));
    let ((read, route), took, peak) = watched(&helper, || helper.marks(&bomb, &Operation::batch()));
    assert_eq!(
        route,
        Route::Refused(Stop::Exited(EXIT_SYSTEM_MEMORY)),
        "{took:?}"
    );
    assert_eq!(read.unwrap_err().detail, TOO_LARGE);
    assert!(
        peak.address_space <= space,
        "the helper's address space reached {} MiB",
        peak.address_space / MIB
    );
}

#[test]
fn rows_wider_than_any_heap_are_declined_by_the_reading_and_the_helper_stays() {
    let root = tempfile::tempdir().unwrap();
    let helper = helper(root.path(), Limits::default());
    // Rows past the heap any machine gives a helper: the reading declines the stream before it
    // makes room for a row, so no limit is reached.
    let wide = write(root.path(), "wide.pdf", &wide_rows(2 * HEAP_CEILING));
    let here = TestHelper::in_process();
    let started = Instant::now();
    let (a, route) = helper.evidence(&wide, &Operation::batch());
    assert_eq!(route, Route::Helper);
    assert_eq!(a, here.evidence(&wide, &Operation::batch()).0);
    let (a, route) = helper.marks(&wide, &Operation::batch());
    assert_eq!(route, Route::Helper);
    assert_eq!(a, here.marks(&wide, &Operation::batch()).0);
    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(helper.pid().is_some());
}

#[cfg(target_os = "linux")]
#[test]
fn a_slow_pdf_is_ended_by_each_clock_on_its_own() {
    const SIGXCPU: i32 = 24;
    let root = tempfile::tempdir().unwrap();
    let slow = write(root.path(), "slow.pdf", &slow_contents(64, 100_000));
    let second = Duration::from_secs(1);
    for (limits, stop) in [
        (
            Limits {
                file_timeout: 2 * second,
                ..bare()
            },
            Stop::TimedOut,
        ),
        (
            Limits {
                cpu_seconds: Some(1),
                ..bare()
            },
            Stop::Signal(SIGXCPU),
        ),
        (
            Limits {
                helper_deadline: Some(second),
                ..bare()
            },
            Stop::Exited(EXIT_DEADLINE),
        ),
    ] {
        let helper = helper(root.path(), limits);
        let started = Instant::now();
        let (read, route) = helper.marks(&slow, &Operation::batch());
        let took = started.elapsed();
        assert_eq!(route, Route::Refused(stop), "{took:?}");
        assert_eq!(read.unwrap_err().detail, "too complex to read");
        assert!(took >= second, "{stop:?} after {took:?}");
        assert!(took < 15 * second, "{stop:?} after {took:?}");
        let (read, route) = helper.marks(&plain(root.path()), &Operation::batch());
        assert_eq!(route, Route::Helper);
        assert!(read.is_ok());
    }
}

#[test]
fn a_page_whose_parents_go_deeper_than_a_page_tree_reads_without_its_fonts() {
    let root = tempfile::tempdir().unwrap();
    // lopdf gathers a page's fonts up its parents by recursion: read as it is, this chain
    // overflows the stack.
    let deep = write(root.path(), "deep.pdf", &deep_parents(200_000));
    let limits = Limits {
        cpu_seconds: None,
        helper_deadline: None,
        file_timeout: Duration::from_secs(300),
        ..Limits::default()
    };
    let helper = helper(root.path(), limits);
    let (read, route) = helper.marks(&deep, &Operation::batch());
    assert_eq!(route, Route::Helper);
    let read = read.unwrap();
    assert_eq!(read.annotations.len(), 1);
    let (here, route) = TestHelper::in_process().marks(&deep, &Operation::batch());
    assert_eq!(route, Route::Here);
    assert_eq!(here.unwrap(), read);
}

/// Where real PDFs are, which are never committed: the engine's gitignored
/// `tests/fixtures/pdf/real/`, or the folders `BOOKMOLE_REAL_PDFS` names, as `PATH` names them.
fn real_pdf_dirs() -> Vec<PathBuf> {
    match std::env::var_os("BOOKMOLE_REAL_PDFS") {
        Some(dirs) => std::env::split_paths(&dirs).collect(),
        None => {
            vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("../engine/tests/fixtures/pdf/real")]
        }
    }
}

/// Prints `SKIPPED:`, or fails where `BOOKMOLE_REQUIRE_FIXTURES` asks for every fixture.
fn skipped(what: &str) {
    assert!(
        std::env::var("BOOKMOLE_REQUIRE_FIXTURES").is_err(),
        "REQUIRE_FIXTURES is set but {what}"
    );
    eprintln!("SKIPPED: {what} — drop it into the engine's tests/fixtures/pdf/real/");
}

/// The memory limits a helper has, with time enough for an unoptimised build.
fn unhurried() -> Limits {
    Limits {
        cpu_seconds: None,
        helper_deadline: None,
        file_timeout: Duration::from_secs(900),
        ..Limits::default()
    }
}

/// Asserts that a helper read the file `name` as this process did, where this process read it.
/// This process holds a loaded document to `preview::MAX_HELD_BYTES`, far less than a helper's
/// heap cap, so it may refuse as too large a file a helper reads; never the other way round.
fn agree<T: std::fmt::Debug>(name: &str, helper: &T, here: &T) {
    let (helper, here) = (format!("{helper:?}"), format!("{here:?}"));
    let too_large = |said: &str| said.contains("too large to read");
    if too_large(&here) {
        return;
    }
    assert!(
        !too_large(&helper),
        "{name}: the helper refused as too large what this process read: {helper}"
    );
    assert_eq!(helper, here, "{name}");
}

#[test]
fn real_pdfs_read_the_same_in_a_helper() {
    let mut files: Vec<PathBuf> = real_pdf_dirs()
        .iter()
        .flat_map(std::fs::read_dir)
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")))
        .collect();
    files.sort();
    if files.is_empty() {
        skipped("there is no real PDF to read");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let helper = helper(root.path(), unhurried());
    let here = TestHelper::in_process();
    for p in &files {
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        if past_the_file_cap(&helper, p, &name) {
            continue;
        }
        let ((evidence, route), took, peak) =
            watched(&helper, || helper.evidence(p, &Operation::batch()));
        assert_eq!(route, Route::Helper, "{name}");
        agree(&name, &evidence, &here.evidence(p, &Operation::batch()).0);
        let ((marks, route), marks_took, marks_peak) =
            watched(&helper, || helper.marks(p, &Operation::batch()));
        assert_eq!(route, Route::Helper, "{name}");
        agree(&name, &marks, &here.marks(p, &Operation::batch()).0);
        let (info, route) = helper.info(p, &Operation::batch());
        assert_eq!(route, Route::Helper, "{name}");
        agree(&name, &info, &here.info(p, &Operation::batch()).0);
        println!(
            "{name}: evidence {took:?}, marks {marks_took:?}; the helper held at most {} MiB \
             resident, {} MiB of address space",
            peak.resident.max(marks_peak.resident) / MIB,
            peak.address_space.max(marks_peak.address_space) / MIB,
        );
    }
}

/// Whether the file at `p` is past [`MAX_FILE_BYTES`], and so refused by the program, unread,
/// before any helper is asked.
fn past_the_file_cap(helper: &TestHelper, p: &Path, name: &str) -> bool {
    if std::fs::metadata(p).unwrap().len() <= MAX_FILE_BYTES {
        return false;
    }
    let (read, route) = helper.identity(p, &Operation::batch());
    assert_eq!(route, Route::Here, "{name}");
    assert_eq!(read.unwrap_err().detail, "too large to read", "{name}");
    let (read, route) = helper.marks(p, &Operation::batch());
    assert_eq!(route, Route::Here, "{name}");
    assert_eq!(read.unwrap_err().detail, "too large to read", "{name}");
    println!("{name}: past the file cap, refused unread");
    true
}

#[test]
fn real_books_are_read_whole_in_a_helper() {
    // Public books. The first two are past the file cap, which the program checks before a
    // helper reads anything; the third holds more objects than the measure lets lopdf load, so
    // its helper refuses it unread; the last is the largest of the rest to read.
    let books = [
        ("d2l-en.pdf", Some("Dive into Deep Learning"), Some(3251)),
        ("RLbook2020.pdf", None, Some(548)),
        ("stacks-book.pdf", None, None),
        (
            "mml-book.pdf",
            Some("Mathematics for Machine Learning"),
            Some(417),
        ),
    ];
    let root = tempfile::tempdir().unwrap();
    let helper = helper(root.path(), unhurried());
    for (name, title, pages) in books {
        let Some(p) = real_pdf_dirs()
            .into_iter()
            .map(|d| d.join(name))
            .find(|p| p.is_file())
        else {
            skipped(&format!("{name} is not there"));
            continue;
        };
        if past_the_file_cap(&helper, &p, name) {
            continue;
        }
        let Some(pages) = pages else {
            let (info, route) = helper.info(&p, &Operation::batch());
            assert_eq!(route, Route::Helper, "{name}");
            let info = info.unwrap_err().to_string();
            assert!(info.ends_with("too complex to read"), "{name}: {info}");
            let (evidence, route) = helper.evidence(&p, &Operation::batch());
            assert_eq!(route, Route::Helper, "{name}");
            assert_eq!(
                evidence.unwrap_err().detail,
                "too complex to read",
                "{name}"
            );
            let (marks, route) = helper.marks(&p, &Operation::batch());
            assert_eq!(route, Route::Helper, "{name}");
            assert_eq!(marks.unwrap_err().detail, "too complex to read", "{name}");
            println!("{name}: past the measure, refused unread by its helper");
            continue;
        };
        let (info, route) = helper.info(&p, &Operation::batch());
        assert_eq!(route, Route::Helper, "{name}");
        let info = info.unwrap();
        assert_eq!(info.page_count, Some(pages), "{name}");
        assert_eq!(info.title.as_deref(), title, "{name}");
        let (evidence, route) = helper.evidence(&p, &Operation::batch());
        assert_eq!(route, Route::Helper, "{name}");
        let evidence = evidence.unwrap();
        if let Some(title) = title {
            assert!(
                evidence.titles.iter().any(|t| t == title),
                "{name}: {evidence:?}"
            );
        }
        let (marks, route) = helper.marks(&p, &Operation::batch());
        assert_eq!(route, Route::Helper, "{name}");
        assert!(marks.is_ok(), "{name}: {marks:?}");
    }
}

/// A page, then a branch of the page tree that states `count` pages and holds one: lopdf's
/// `get_pages` makes room for every page stated before it reads past the first.
fn stated_pages(count: u64) -> Vec<u8> {
    let page = |n: usize, parent: usize| {
        (
            n,
            format!(
                "<< /Type /Page /Parent {parent} 0 R /MediaBox [0 0 612 792] /Contents 5 0 R >>"
            )
            .into_bytes(),
        )
    };
    table_pdf(
        &[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (
                2,
                b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_vec(),
            ),
            page(3, 2),
            (
                4,
                format!("<< /Type /Pages /Parent 2 0 R /Kids [6 0 R] /Count {count} >>")
                    .into_bytes(),
            ),
            (5, stream("", TEXT)),
            page(6, 4),
        ],
        &[],
    )
}

#[test]
fn a_pdf_stating_a_trillion_pages_reads_the_pages_it_holds() {
    let root = tempfile::tempdir().unwrap();
    let p = write(root.path(), "pages.pdf", &stated_pages(1_000_000_000_000));
    let helper = helper(root.path(), Limits::default());
    let here = TestHelper::in_process();
    let (read, route) = helper.evidence(&p, &Operation::batch());
    assert_eq!(route, Route::Helper);
    assert_eq!(
        read.unwrap(),
        here.evidence(&p, &Operation::batch()).0.unwrap()
    );
    let (read, route) = helper.marks(&p, &Operation::batch());
    assert_eq!(route, Route::Helper);
    assert_eq!(
        read.unwrap(),
        here.marks(&p, &Operation::batch()).0.unwrap()
    );
}

#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
#[test]
fn a_program_started_through_the_systems_loader_still_reads_pdfs() {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "untitled.pdf",
        &bookmole::pdf::synthetic_pdf(3, Some(b"Middlemarch")),
    );
    let data = quiet_library(root.path());
    let out = sandbox::command_through(root.path(), Path::new("/lib64/ld-linux-x86-64.so.2"))
        .args([
            "--data-dir",
            data.to_str().unwrap(),
            "import",
            "untitled.pdf",
        ])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{said}");
    // Titled from the file's own metadata, which only a helper reads.
    assert!(said.contains("Middlemarch"), "{said}");
    assert!(!said.contains("not read"), "{said}");
}

/// A library under `root` that asks no provider anything; its data folder.
#[cfg(target_os = "linux")]
fn quiet_library(root: &Path) -> PathBuf {
    let data = root.join("data");
    std::fs::create_dir_all(&data).unwrap();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let engine = bookmole::Engine::open(bookmole::EngineConfig::rooted_at(&data))
            .await
            .unwrap();
        for p in bookmole::ProviderId::ALL {
            engine.set_search_provider_enabled(p, false).await.unwrap();
        }
    });
    data
}

/// `bookmole import` of `file` in a library with every provider off, watching the program and
/// its helper from outside; what it printed and the most the program itself held.
#[cfg(target_os = "linux")]
fn import(root: &Path, file: &str) -> (std::process::Output, u64) {
    let data = quiet_library(root);
    let mut child = sandbox::command(root)
        .args(["--data-dir", data.to_str().unwrap(), "import", file])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let mut held = 0;
    while child.try_wait().unwrap().is_none() {
        held = held.max(status(pid, "VmHWM:").unwrap_or(0));
        if held > 1 << 30 {
            let _ = child.kill();
            panic!("the program itself held {} MiB", held / MIB);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    (child.wait_with_output().unwrap(), held)
}

#[cfg(target_os = "linux")]
#[test]
fn importing_a_pdf_too_large_to_read_adds_it_titled_from_its_name_and_says_why() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("papers");
    std::fs::create_dir_all(&dir).unwrap();
    // Past the file cap, which the program checks before any helper reads it.
    let file = write(
        &dir,
        "Middlemarch notes.pdf",
        &bookmole::pdf::synthetic_pdf(3, None),
    );
    std::fs::OpenOptions::new()
        .write(true)
        .open(&file)
        .unwrap()
        .set_len(MAX_FILE_BYTES + 1)
        .unwrap();
    let (out, held) = import(root.path(), "papers/Middlemarch notes.pdf");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("added #"), "{stdout}");
    assert!(stdout.contains("Middlemarch notes"), "{stdout}");
    assert!(
        stdout.contains(&format!("its text was not read: {TOO_LARGE}")),
        "{stdout}"
    );
    assert!(held < 512 * MIB, "the program held {} MiB", held / MIB);
}

#[cfg(target_os = "linux")]
#[test]
fn importing_a_pdf_stating_a_trillion_pages_adds_it() {
    let root = tempfile::tempdir().unwrap();
    write(root.path(), "Pages.pdf", &stated_pages(1_000_000_000_000));
    let (out, _) = import(root.path(), "Pages.pdf");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("added #"), "{stdout}");
}

#[cfg(target_os = "linux")]
#[test]
fn importing_a_pdf_whose_parents_go_deeper_than_a_page_tree_adds_it() {
    let root = tempfile::tempdir().unwrap();
    write(root.path(), "Deep.pdf", &deep_parents(200_000));
    let (out, _) = import(root.path(), "Deep.pdf");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("added #"), "{stdout}");
}
