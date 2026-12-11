//! `bookmole sync` as two processes of the binary, each with its own data directory, syncing
//! through the engine's in-memory sync server served on a loopback port.

mod sandbox;

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use bookmole::test_server::{RefusalCode, TestServer};
use bookmole::test_site::TestSite;
use bookmole::{Book, Engine, EngineConfig};

struct Device {
    root: tempfile::TempDir,
}

struct Out {
    ok: bool,
    stdout: String,
    stderr: String,
}

impl Out {
    fn text(&self) -> String {
        format!(
            "--- stdout ---\n{}\n--- stderr ---\n{}",
            self.stdout, self.stderr
        )
    }
}

const PROXIES: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
];

impl Device {
    fn new() -> Device {
        Device {
            root: tempfile::tempdir().unwrap(),
        }
    }

    fn data_dir(&self) -> PathBuf {
        self.root.path().join("data")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = sandbox::command(self.root.path());
        for proxy in PROXIES {
            cmd.env_remove(proxy);
        }
        cmd.arg("--data-dir").arg(self.data_dir()).args(args);
        cmd
    }

    fn try_run(&self, args: &[&str]) -> Out {
        out(self.command(args).output().unwrap())
    }

    /// `run` with another build of `bookmole`.
    fn run_on(&self, bin: &std::path::Path, args: &[&str]) -> Out {
        let mut cmd = sandbox::command_of(bin, self.root.path());
        for proxy in PROXIES {
            cmd.env_remove(proxy);
        }
        let got = out(cmd
            .arg("--data-dir")
            .arg(self.data_dir())
            .args(args)
            .output()
            .unwrap());
        assert!(
            got.ok,
            "`{} {}` failed\n{}",
            bin.display(),
            args.join(" "),
            got.text()
        );
        got
    }

    /// `try_run_with_stdin` with another build of `bookmole`.
    fn run_on_with_stdin(&self, bin: &std::path::Path, args: &[&str], stdin: &str) -> Out {
        let mut cmd = sandbox::command_of(bin, self.root.path());
        for proxy in PROXIES {
            cmd.env_remove(proxy);
        }
        let mut child = cmd
            .arg("--data-dir")
            .arg(self.data_dir())
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        let got = out(child.wait_with_output().unwrap());
        assert!(got.ok, "`{}` failed\n{}", args.join(" "), got.text());
        got
    }

    fn run(&self, args: &[&str]) -> Out {
        let out = self.try_run(args);
        assert!(
            out.ok,
            "`bookmole {}` failed\n{}",
            args.join(" "),
            out.text()
        );
        out
    }

    fn try_run_with_stdin(&self, args: &[&str], stdin: &str) -> Out {
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        out(child.wait_with_output().unwrap())
    }

    /// Opens the library in this process, for what the CLI cannot do offline or does not show.
    fn engine<T>(&self, f: impl AsyncFnOnce(&Engine) -> T) -> T {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let engine = Engine::open(EngineConfig::rooted_at(self.data_dir()))
                .await
                .unwrap();
            f(&engine).await
        })
    }

    fn add(&self, title: &str, isbn_13: &str) {
        self.engine(async |e| {
            e.save_book(&Book {
                title: Some(title.into()),
                authors: vec!["George Eliot".into()],
                isbn_13: Some(isbn_13.into()),
                ..Default::default()
            })
            .await
            .unwrap();
        });
    }

    fn titles(&self) -> Vec<String> {
        self.engine(async |e| {
            let mut titles: Vec<String> = e
                .resolve_books("")
                .await
                .unwrap()
                .into_iter()
                .filter_map(|b| b.title)
                .collect();
            titles.sort();
            titles
        })
    }

    fn page_count(&self, title: &str) -> Option<i64> {
        self.engine(async |e| {
            let found = e.resolve_books(title).await.unwrap();
            assert_eq!(found.len(), 1, "{title}");
            found[0].page_count
        })
    }
}

fn out(o: std::process::Output) -> Out {
    Out {
        ok: o.status.success(),
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    }
}

/// The one line `create` and `recovery-code` print, checked to be a code and nothing else.
fn the_code(out: &Out) -> String {
    let code = out.stdout.strip_suffix('\n').unwrap_or(&out.stdout);
    assert!(
        !code.contains('\n'),
        "more than the code on stdout\n{}",
        out.text()
    );
    assert!(
        code.len() > 80
            && code
                .chars()
                .all(|c| c == '-' || c.is_ascii_digit() || c.is_ascii_uppercase()),
        "not a recovery code on stdout\n{}",
        out.text()
    );
    code.to_owned()
}

fn hides(out: &Out, code: &str) {
    for group in code.split('-') {
        assert!(
            !out.stdout.contains(group) && !out.stderr.contains(group),
            "the code is shown\n{}",
            out.text()
        );
    }
}

fn sync_all(devices: &[&Device]) {
    for _ in 0..2 {
        for d in devices {
            d.run(&["sync", "now"]);
        }
    }
}

#[test]
fn two_processes_sync_a_library_and_one_leaves_and_joins_again() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let url = http.url();
    let (a, b) = (Device::new(), Device::new());
    a.add("Middlemarch", "9780141439549");
    a.add("Romola", "9780140434705");
    b.add("Silas Marner", "9780141439754");

    let off = a.run(&["sync", "status"]);
    assert!(off.stdout.contains("sync is off"), "{}", off.text());
    assert!(
        off.stdout.contains("bookmole sync create"),
        "{}",
        off.text()
    );

    let created = a.run(&["sync", "create", &url, "--label", "Study"]);
    let code = the_code(&created);
    assert!(
        created.stderr.contains("recovery code"),
        "{}",
        created.text()
    );
    let shown = a.run(&["sync", "recovery-code"]);
    assert_eq!(the_code(&shown), code);
    assert!(
        shown.stderr.contains("keep it somewhere safe"),
        "{}",
        shown.text()
    );
    let status = a.run(&["sync", "status"]);
    assert!(
        status
            .stdout
            .contains(&format!("syncs with {url} as \"Study\"")),
        "{}",
        status.text()
    );
    hides(&status, &code);

    let joined = b.try_run_with_stdin(
        &["sync", "join", &url, "--label", "Reading chair"],
        &format!("{code}\n"),
    );
    assert!(joined.ok, "{}", joined.text());
    hides(&joined, &code);

    let first = a.run(&["sync", "now"]);
    assert!(
        first.stdout.contains("sent what changed here"),
        "{}",
        first.text()
    );
    hides(&first, &code);
    sync_all(&[&b, &a]);
    for d in [&a, &b] {
        assert_eq!(d.titles(), ["Middlemarch", "Romola", "Silas Marner"]);
    }

    a.run(&["set", "Middlemarch", "--page-count", "880"]);
    b.run(&["set", "Silas Marner", "--page-count", "300"]);
    sync_all(&[&a, &b]);
    for d in [&a, &b] {
        assert_eq!(d.page_count("Middlemarch"), Some(880));
        assert_eq!(d.page_count("Silas Marner"), Some(300));
    }
    let settled = a.run(&["sync", "now"]);
    assert_eq!(
        settled.stdout,
        "nothing to send or bring in.\n",
        "{}",
        settled.text()
    );

    let asked = b.run(&["sync", "leave"]);
    assert!(asked.stdout.contains("still syncing"), "{}", asked.text());
    assert!(asked.stdout.contains("duplicates"), "{}", asked.text());
    assert!(b.run(&["sync", "status"]).stdout.contains("syncs with"));

    let requests = server.requests();
    let left = b.run(&["sync", "leave", "--yes"]);
    assert!(left.stdout.contains("no longer syncs"), "{}", left.text());
    assert!(left.stdout.contains("stays"), "{}", left.text());
    assert!(left.stderr.contains("duplicates"), "{}", left.text());
    assert!(!left.stdout.contains("join"), "{}", left.text());
    assert_eq!(server.requests(), requests);
    assert!(b.run(&["sync", "status"]).stdout.contains("sync is off"));
    let refused = b.try_run(&["sync", "now"]);
    assert!(!refused.ok);
    assert!(refused.stdout.is_empty(), "{}", refused.text());
    assert!(
        refused.stderr.contains("bookmole sync join"),
        "{}",
        refused.text()
    );
    assert_eq!(b.titles(), ["Middlemarch", "Romola", "Silas Marner"]);
    let again = b.run(&["sync", "leave"]);
    assert!(
        again.stdout.contains("nothing to leave"),
        "{}",
        again.text()
    );

    a.run(&["set", "Romola", "--page-count", "592"]);
    a.run(&["sync", "now"]);
    assert_eq!(b.page_count("Romola"), None);

    let rejoined = b.try_run_with_stdin(&["sync", "join", &url], &format!("{code}\n"));
    assert!(rejoined.ok, "{}", rejoined.text());
    assert_eq!(server.devices(), 3);
    sync_all(&[&b, &a]);
    assert_eq!(b.page_count("Romola"), Some(592));
    for d in [&a, &b] {
        assert_eq!(d.titles(), ["Middlemarch", "Romola", "Silas Marner"]);
    }
}

/// After the server deleted the library, `sync remake` on one device and `sync follow` on the
/// other move both to a new library, each keeping one copy of a book without an ISBN.
#[test]
fn remake_and_follow_move_both_devices_from_a_deleted_library_doubling_nothing() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let url = http.url();
    let (a, b) = (Device::new(), Device::new());
    a.add("Middlemarch", "9780141439549");
    a.engine(async |e| {
        e.save_book(&Book {
            title: Some("Felix Holt".into()),
            authors: vec!["George Eliot".into()],
            ..Default::default()
        })
        .await
        .unwrap();
    });
    let code = the_code(&a.run(&["sync", "create", &url, "--label", "Study"]));
    let joined = b.try_run_with_stdin(&["sync", "join", &url], &format!("{code}\n"));
    assert!(joined.ok, "{}", joined.text());
    sync_all(&[&a, &b]);
    server.refuse_library(Some((server.libraries()[0], RefusalCode::LibraryDeleted)));

    let refused = a.try_run(&["sync", "now"]);
    assert!(!refused.ok);
    assert!(
        refused.stderr.contains("bookmole sync remake"),
        "{}",
        refused.text()
    );
    let remade = a.run(&["sync", "remake", &url, "--label", "Study"]);
    let anew = the_code(&remade);
    assert_ne!(anew, code);
    assert!(remade.stderr.contains("sync follow"), "{}", remade.text());
    let twice = a.try_run(&["sync", "remake", &url, "--label", "Study"]);
    assert!(!twice.ok);
    assert!(twice.stderr.contains("--force"), "{}", twice.text());
    assert_eq!(server.libraries().len(), 2);
    let followed = b.try_run_with_stdin(&["sync", "follow", &url], &format!("{anew}\n"));
    assert!(followed.ok, "{}", followed.text());
    hides(&followed, &anew);
    let again = b.try_run_with_stdin(&["sync", "follow", &url], &format!("{anew}\n"));
    assert!(!again.ok);
    assert!(again.stderr.contains("already syncs"), "{}", again.text());
    sync_all(&[&a, &b]);
    for d in [&a, &b] {
        assert_eq!(d.titles(), ["Felix Holt", "Middlemarch"]);
    }
}

/// Two remakes at once, `sync remake` or `sync link --remake`, the first held at its question to
/// the server while the second makes the library anew: the first finds the library changed and
/// makes none.
#[test]
fn two_remakes_at_once_make_one_library() {
    for hosted in [false, true] {
        let site = TestSite::default();
        site.pace(1, 600);
        site.approve_after(1);
        let site_served = site.serve().unwrap();
        let server = TestServer::default();
        if hosted {
            server.require_entitlement(&site.token());
        }
        let http = server.serve().unwrap();
        let url = http.url();
        let a = Device::new();
        a.add("Middlemarch", "9780141439549");
        let site_url = site_served.url();
        let remake: &[&str] = if hosted {
            &["sync", "link", "--remake"]
        } else {
            &["sync", "remake", &url, "--label", "Study"]
        };
        if hosted {
            the_code(&a.run(&[
                "sync", "link", "--label", "Study", "--site", &site_url, "--server", &url,
            ]));
        } else {
            the_code(&a.run(&["sync", "create", &url, "--label", "Study"]));
        }
        server.refuse_library(Some((server.libraries()[0], RefusalCode::LibraryDeleted)));
        let arrived = server.arrived();
        server.hold_on("devices");
        let first = a
            .command(remake)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        while server.arrived() == arrived {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let second = a.try_run(remake);
        assert!(second.ok, "hosted={hosted}: {}", second.text());
        server.release();
        let first = out(first.wait_with_output().unwrap());
        assert!(!first.ok, "hosted={hosted}: {}", first.text());
        assert!(
            first
                .stderr
                .contains("another library than the one asked about"),
            "hosted={hosted}: {}",
            first.text()
        );
        assert_eq!(server.libraries().len(), 2, "hosted={hosted}");
    }
}

/// On a lapsed library, `sync remake` says to renew it, not that the server could not be asked.
#[test]
fn a_remake_of_a_lapsed_library_says_to_renew_it() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let url = http.url();
    let a = Device::new();
    the_code(&a.run(&["sync", "create", &url, "--label", "Study"]));
    server.refuse_library(Some((server.libraries()[0], RefusalCode::LibraryLapsed)));
    let refused = a.try_run(&["sync", "remake", &url, "--label", "Study"]);
    assert!(!refused.ok);
    assert!(refused.stderr.contains("sync renew"), "{}", refused.text());
    assert!(
        !refused.stderr.contains("could not ask"),
        "{}",
        refused.text()
    );
    assert_eq!(server.libraries().len(), 1);
}

/// A book's file goes up with `sync now` and comes down on another computer only when asked for.
#[test]
fn a_book_file_goes_up_with_a_sync_and_comes_down_only_when_asked() {
    let server = TestServer::default();
    server.offer_files(true);
    let http = server.serve().unwrap();
    let url = http.url();
    let (a, b) = (Device::new(), Device::new());
    a.add("Middlemarch", "9780141439549");
    for d in [&a, &b] {
        d.run(&["files", "home", "bookmole", "--yes"]);
    }
    let code = the_code(&a.run(&["sync", "create", &url, "--label", "Study"]));
    let joined = b.try_run_with_stdin(
        &["sync", "join", &url, "--label", "Reading chair"],
        &format!("{code}\n"),
    );
    assert!(joined.ok, "{}", joined.text());
    let bytes = b"Middlemarch, a study of provincial life";
    let epub = a.root.path().join("Middlemarch.epub");
    std::fs::write(&epub, bytes).unwrap();
    a.run(&["files", "add", "Middlemarch", epub.to_str().unwrap()]);

    let sent = a.run(&["sync", "now"]);
    assert!(
        sent.stdout.contains("sent this computer's book files"),
        "{}",
        sent.text()
    );
    b.run(&["sync", "now"]);
    let listed = b.run(&["files", "transfers"]);
    assert!(listed.stdout.contains("elsewhere"), "{}", listed.text());
    let stored = b
        .data_dir()
        .join("books/George Eliot/Middlemarch/Middlemarch.epub");
    assert!(!stored.exists(), "nothing is fetched unasked");

    let fetched = b.run(&["files", "fetch", "Middlemarch"]);
    assert!(fetched.stdout.starts_with("fetched"), "{}", fetched.text());
    assert_eq!(std::fs::read(&stored).unwrap(), bytes);
    let again = b.run(&["files", "fetch", "Middlemarch"]);
    assert!(
        again.stdout.contains("holds every file"),
        "{}",
        again.text()
    );

    let preview = b.run(&["files", "drop", "Middlemarch"]);
    assert!(
        preview.stdout.contains("would let go") && preview.stdout.contains("--yes"),
        "{}",
        preview.text()
    );
    assert!(stored.exists(), "a preview deletes nothing");
    let dropped = b.run(&["files", "drop", "Middlemarch", "--yes"]);
    assert!(dropped.stdout.starts_with("let go"), "{}", dropped.text());
    assert!(!stored.exists());
    let listed = b.run(&["files", "transfers", "Middlemarch"]);
    assert!(listed.stdout.contains("elsewhere"), "{}", listed.text());
}

/// The code is read only from stdin or a prompt, and no refusal repeats it or what was typed
/// as a server address.
#[test]
fn the_recovery_code_never_goes_where_it_could_be_kept() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let url = http.url();
    let (a, b) = (Device::new(), Device::new());

    let off = a.try_run(&["sync", "recovery-code"]);
    assert!(!off.ok);
    assert!(off.stdout.is_empty(), "{}", off.text());
    assert!(
        off.stderr.contains("bookmole sync create"),
        "{}",
        off.text()
    );

    let refused = a.try_run(&["sync", "create", "https://reader:hunter2@sync.example.test"]);
    assert!(!refused.ok);
    assert!(!refused.stderr.contains("hunter2"), "{}", refused.text());

    let quiet = a.run(&["--quiet", "sync", "create", &url]);
    let code = the_code(&quiet);
    assert!(quiet.stderr.is_empty(), "{}", quiet.text());

    assert!(!b.try_run(&["sync", "join", &url, &code]).ok);

    let nothing = b.try_run_with_stdin(&["sync", "join", &url], "");
    assert!(!nothing.ok);
    assert!(
        nothing.stderr.contains("no recovery code given"),
        "{}",
        nothing.text()
    );

    let groups: Vec<&str> = code.split('-').collect();
    let mistyped = code.replacen(groups[2], "UUUUU", 1);
    let wrong = b.try_run_with_stdin(&["sync", "join", &url], &format!("{mistyped}\n"));
    assert!(!wrong.ok);
    hides(&wrong, &mistyped);
    assert!(wrong.stderr.contains("check the code"), "{}", wrong.text());
    assert!(b.run(&["sync", "status"]).stdout.contains("sync is off"));
}

/// A sync holds the data directory's lock for as long as its process runs: a second process gives
/// way at once and changes nothing, and killing the first frees the lock.
#[test]
fn a_sync_in_another_process_holds_the_lock_until_that_process_ends() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let url = http.url();
    let a = Device::new();
    a.add("Middlemarch", "9780141439549");
    a.run(&["sync", "create", &url]);

    let arrived = server.arrived();
    server.hang_at(Some(1));
    let mut first = a
        .command(&["sync", "now"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let began = std::time::Instant::now();
    while server.arrived() == arrived {
        assert!(
            began.elapsed().as_secs() < 60,
            "the first sync never reached the server"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    for args in [&["sync", "now"][..], &["sync", "leave", "--yes"]] {
        let refused = a.try_run(args);
        assert!(!refused.ok, "{}", refused.text());
        assert!(
            refused.stderr.contains("another Bookmole is syncing"),
            "{}",
            refused.text()
        );
    }
    assert!(a.run(&["sync", "status"]).stdout.contains("syncs with"));

    first.kill().unwrap();
    first.wait().unwrap();
    server.hang_at(None);
    let after = a.run(&["sync", "now"]);
    assert!(
        after.stdout.contains("sent what changed here"),
        "{}",
        after.text()
    );
}

/// `sync duplicates` lists what may be recorded twice and names the command that folds each kind
/// away; `sync merge-copies` and `sync merge-readings` fold them.
#[test]
fn sync_duplicates_lists_and_the_merge_commands_fold() {
    let d = Device::new();
    let none = d.run(&["sync", "duplicates"]);
    assert_eq!(
        none.stdout,
        "nothing here looks recorded twice.\n",
        "{}",
        none.text()
    );
    let (book, copies, readings) = d.engine(async |e| {
        let book = e
            .save_book(&Book {
                title: Some("Romola".into()),
                authors: vec!["George Eliot".into()],
                isbn_13: Some("9780140434705".into()),
                ..Default::default()
            })
            .await
            .unwrap()
            .id
            .unwrap();
        let storage = e.storage();
        let mut copies = Vec::new();
        let mut readings = Vec::new();
        for (location, source) in [("the study", "manual"), ("the attic", "goodreads")] {
            let mut copy = bookmole::NewCopy::new(
                book,
                Some(bookmole::CopyForm::Print),
                bookmole::Tenure::Own,
                bookmole::LearnedFrom::User,
            );
            copy.location = Some(location.into());
            copies.push(storage.create_copy(&copy).await.unwrap().id);
            readings.push(
                storage
                    .record_reading(book, None, Some(1_728_000_000), "finished", source)
                    .await
                    .unwrap(),
            );
        }
        (book, copies, readings)
    });
    let found = d.run(&["sync", "duplicates"]);
    for named in ["merge-copies", "merge-readings", "Romola"] {
        assert!(found.stdout.contains(named), "{}", found.text());
    }
    // The duplicate comes first and the kept details second, as with `bookmole merge`; the older
    // row is the one that remains, carrying the kept one's details.
    let folded = d.run(&[
        "sync",
        "merge-copies",
        &copies[0].to_string(),
        &copies[1].to_string(),
        "--yes",
    ]);
    assert!(
        folded.stdout.contains(&format!("into copy #{}", copies[0])),
        "{}",
        folded.text()
    );
    let folded = d.run(&[
        "sync",
        "merge-readings",
        &readings[0].to_string(),
        &readings[1].to_string(),
        "--yes",
    ]);
    assert!(
        folded
            .stdout
            .contains(&format!("into reading #{}", readings[0])),
        "{}",
        folded.text()
    );
    let (location, source) = d.engine(async |e| {
        let storage = e.storage();
        let copy = storage.get_copy(copies[0]).await.unwrap().unwrap();
        let left = storage.list_readings(book).await.unwrap();
        assert!(storage.get_copy(copies[1]).await.unwrap().is_none());
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].id, readings[0]);
        (copy.location, left[0].source.clone())
    });
    assert_eq!(location.as_deref(), Some("the attic"));
    assert_eq!(source, "goodreads");
    let after = d.run(&["sync", "duplicates"]);
    assert_eq!(
        after.stdout,
        "nothing here looks recorded twice.\n",
        "{}",
        after.text()
    );
}

/// `sync not-duplicates` keeps a group that is two things out of `sync duplicates`, which says
/// that groups are left out and how to see them; `--undo` takes the marks back.
#[test]
fn sync_not_duplicates_keeps_a_group_out_and_undo_brings_it_back() {
    let d = Device::new();
    let copies = d.engine(async |e| {
        let book = e
            .save_book(&Book {
                title: Some("Romola".into()),
                authors: vec!["George Eliot".into()],
                isbn_13: Some("9780140434705".into()),
                ..Default::default()
            })
            .await
            .unwrap()
            .id
            .unwrap();
        let mut copies = Vec::new();
        for _ in 0..2 {
            let copy = bookmole::NewCopy::new(
                book,
                Some(bookmole::CopyForm::Print),
                bookmole::Tenure::Borrowed,
                bookmole::LearnedFrom::User,
            );
            copies.push(e.storage().create_copy(&copy).await.unwrap().id.to_string());
        }
        copies
    });
    let listed = d.run(&["sync", "duplicates"]);
    assert!(
        listed.stdout.contains("sync not-duplicates"),
        "{}",
        listed.text()
    );
    let refused = d.try_run(&["sync", "not-duplicates", "copies", &copies[0]]);
    assert!(!refused.ok, "{}", refused.text());

    let marked = d.run(&["sync", "not-duplicates", "copies", &copies[0], &copies[1]]);
    assert!(
        marked.stdout.starts_with("marked copies"),
        "{}",
        marked.text()
    );
    let left = d.run(&["sync", "duplicates"]);
    assert_eq!(
        left.stdout,
        "nothing here looks recorded twice.\ngroups marked as not duplicates are left out; \
         `bookmole sync duplicates --marked` lists them.\n",
        "{}",
        left.text()
    );
    let shown = d.run(&["sync", "duplicates", "--marked"]);
    for id in &copies {
        assert!(shown.stdout.contains(&format!("#{id}")), "{}", shown.text());
    }

    let undone = d.run(&[
        "sync",
        "not-duplicates",
        "copies",
        &copies[0],
        &copies[1],
        "--undo",
    ]);
    assert!(undone.stdout.starts_with("took back"), "{}", undone.text());
    let again = d.run(&["sync", "duplicates"]);
    assert!(again.stdout.contains("Romola"), "{}", again.text());
    let none = d.run(&["sync", "duplicates", "--marked"]);
    assert!(
        none.stdout.starts_with("nothing is marked"),
        "{}",
        none.text()
    );
}

/// The id `sync devices` lists for the device named `name`.
fn device_id(listing: &Out, name: &str) -> String {
    listing
        .stdout
        .lines()
        .find(|l| l.contains(name))
        .and_then(|l| l.split_whitespace().next())
        .unwrap_or_else(|| panic!("no device named {name}\n{}", listing.text()))
        .to_owned()
}

#[test]
fn a_library_made_with_a_token_names_renames_and_removes_its_devices() {
    let token = "bme1.a-token-the-operator-issued";
    let server = TestServer::default();
    server.require_entitlement(token);
    server.offer_removal(true);
    let http = server.serve().unwrap();
    let url = http.url();
    let (a, b) = (Device::new(), Device::new());
    a.add("Middlemarch", "9780141439549");

    let needed = a.try_run(&["sync", "create", &url, "--label", "Study"]);
    assert!(!needed.ok);
    assert!(
        needed.stderr.contains("--entitlement") && !needed.stderr.contains("new one"),
        "{}",
        needed.text()
    );
    let as_argument = a.try_run(&["sync", "create", &url, "--entitlement", token]);
    assert!(!as_argument.ok, "a token is never an argument");
    let wrong = a.try_run_with_stdin(
        &["sync", "create", &url, "--label", "Study", "--entitlement"],
        "bme1.not-one\n",
    );
    assert!(!wrong.ok);
    assert!(wrong.stderr.contains("new one"), "{}", wrong.text());
    let renew_argument = a.try_run(&["sync", "renew", token]);
    assert!(!renew_argument.ok, "a token is never an argument");
    let created = a.try_run_with_stdin(
        &["sync", "create", &url, "--label", "Study", "--entitlement"],
        &format!("{token}\n"),
    );
    assert!(created.ok, "{}", created.text());
    assert!(!created.stdout.contains(token) && !created.stderr.contains(token));
    let code = the_code(&created);
    let joined = b.try_run_with_stdin(
        &["sync", "join", &url, "--label", "Reading chair"],
        &format!("{code}\n"),
    );
    assert!(joined.ok, "{}", joined.text());
    sync_all(&[&a, &b]);

    let listing = a.run(&["sync", "devices"]);
    assert!(listing.stdout.contains("this device"), "{}", listing.text());
    let chair = device_id(&listing, "Reading chair");
    a.run(&["sync", "devices", "rename", &chair, "Armchair"]);
    sync_all(&[&a, &b]);
    let status = b.run(&["sync", "status"]);
    assert!(status.stdout.contains("\"Armchair\""), "{}", status.text());

    let server_status = a.run(&["sync", "server-status"]);
    assert!(
        server_status.stdout.contains("does not tell"),
        "{}",
        server_status.text()
    );

    b.add("Romola", "9780140434705");
    let removed = a.run(&["sync", "devices", "remove", &chair, "--yes"]);
    assert!(removed.stdout.contains("removed"), "{}", removed.text());
    assert!(removed.stderr.contains("rejoins"), "{}", removed.text());
    let refused = b.try_run(&["sync", "now"]);
    assert!(!refused.ok);
    assert!(
        refused.stderr.contains("bookmole sync rejoin"),
        "{}",
        refused.text()
    );
    let rejoined = b.try_run_with_stdin(&["sync", "rejoin"], &format!("{code}\n"));
    assert!(rejoined.ok, "{}", rejoined.text());
    hides(&rejoined, &code);
    sync_all(&[&b, &a]);
    assert_eq!(a.titles(), ["Middlemarch", "Romola"]);
}

#[test]
fn a_join_answered_that_this_device_was_removed_says_to_join_again() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let url = http.url();
    let (a, b) = (Device::new(), Device::new());
    let code = the_code(&a.run(&["sync", "create", &url, "--label", "Study"]));
    server.refuse_adds(Some(RefusalCode::DeviceRemoved));
    let refused = b.try_run_with_stdin(&["sync", "join", &url], &format!("{code}\n"));
    assert!(!refused.ok);
    assert!(
        refused.stderr.contains("`bookmole sync join`") && !refused.stderr.contains("rejoin"),
        "{}",
        refused.text()
    );
    hides(&refused, &code);
    server.refuse_adds(None);
    let joined = b.try_run_with_stdin(&["sync", "join", &url], &format!("{code}\n"));
    assert!(joined.ok, "{}", joined.text());
    assert_eq!(server.devices(), 2);
}

#[test]
fn automatic_sync_is_this_devices_to_turn_off_and_status_says_when_it_runs() {
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let a = Device::new();
    let off = a.try_run(&["sync", "auto"]);
    assert!(
        !off.ok && off.stderr.contains("sync create"),
        "{}",
        off.text()
    );
    a.add("Middlemarch", "9780141439549");
    the_code(&a.run(&["sync", "create", &http.url(), "--label", "Study"]));
    assert!(
        a.run(&["sync", "auto"]).stdout.contains("is on"),
        "on by default"
    );
    a.run(&["sync", "now"]);
    let status = a.run(&["sync", "status"]);
    assert!(
        status
            .stdout
            .contains("automatic sync is on: the app or bookmoled syncs"),
        "{}",
        status.text()
    );

    let turned = a.run(&["sync", "auto", "off"]);
    assert!(
        turned.stdout.contains("only when asked"),
        "{}",
        turned.text()
    );
    let status = a.run(&["sync", "status"]);
    assert!(
        status
            .stdout
            .contains("automatic sync is off on this device"),
        "{}",
        status.text()
    );
    assert!(a.run(&["sync", "auto", "on"]).stdout.contains("is on"));

    a.add("Romola", "9780140434705");
    server.refuse_appends(Some(RefusalCode::NotEntitled));
    assert!(!a.try_run(&["sync", "now"]).ok);
    let status = a.run(&["sync", "status"]);
    assert!(
        status.stdout.contains("automatic sync stopped")
            && status.stdout.contains("`bookmole sync renew`")
            && status.stdout.contains("checks again in 15 minutes"),
        "{}",
        status.text()
    );
    server.refuse_appends(Some(RefusalCode::DeviceRemoved));
    assert!(!a.try_run(&["sync", "now"]).ok);
    let status = a.run(&["sync", "status"]);
    assert!(
        status.stdout.contains("automatic sync stopped")
            && status.stdout.contains("`bookmole sync rejoin`")
            && !status.stdout.contains("checks again"),
        "{}",
        status.text()
    );
}

/// `sync link` prints the code and the page, waits for the reader to confirm on the site, then
/// creates the library and prints its recovery code alone on stdout; `sync renew` renews through
/// the link without a token. Neither shows the site's secrets, and a public http address is
/// refused with what to give instead.
#[test]
fn sync_link_creates_a_hosted_library_and_renew_uses_the_link() {
    let site = TestSite::default();
    site.pace(1, 600);
    site.approve_after(2);
    let site_served = site.serve().unwrap();
    let server = TestServer::default();
    server.require_entitlement(&site.token());
    server.offer_files(true);
    let http = server.serve().unwrap();
    let a = Device::new();
    a.add("Middlemarch", "9780141439549");

    let insecure = a.try_run(&["sync", "link", "--site", "http://site.example.test"]);
    assert!(!insecure.ok);
    assert!(insecure.stderr.contains("https://"), "{}", insecure.text());
    let not_linked = a.try_run(&["sync", "link", "--finish"]);
    assert!(!not_linked.ok);
    assert!(
        not_linked.stderr.contains("bookmole sync link"),
        "{}",
        not_linked.text()
    );

    let linked = a.run(&[
        "sync",
        "link",
        "--label",
        "Study",
        "--site",
        &site_served.url(),
        "--server",
        &http.url(),
    ]);
    let code = the_code(&linked);
    assert!(
        linked
            .stderr
            .contains(&format!("{}/link", site_served.url())),
        "{}",
        linked.text()
    );
    assert_eq!(site.count(bookmole::test_site::SiteEndpoint::Poll), 2);
    assert_eq!(server.devices(), 1);
    let status = a.run(&["sync", "status"]);
    assert!(status.stdout.contains(&http.url()), "{}", status.text());
    assert!(
        status
            .stdout
            .contains(&format!("account page: {}/account", site_served.url())),
        "{}",
        status.text()
    );
    let nothing = a.run(&["sync", "link", "--abandon"]);
    assert!(
        nothing.stdout.contains("nothing was changed"),
        "{}",
        nothing.text()
    );
    a.run(&["sync", "now"]);

    server.lapse();
    let renewed = a.run(&["sync", "renew"]);
    assert!(renewed.stdout.contains("current"), "{}", renewed.text());
    site.revoke();
    let revoked = a.try_run(&["sync", "renew"]);
    assert!(!revoked.ok);
    assert!(
        revoked.stderr.contains("bookmole sync link"),
        "{}",
        revoked.text()
    );
    let again = a.try_run(&["sync", "renew"]);
    assert!(
        !again.ok && again.stderr.contains("bookmole sync link"),
        "a revoked link asks for a token: {}",
        again.text()
    );
    for out in [&linked, &renewed, &revoked, &again, &status] {
        for secret in site.secrets() {
            assert!(
                !out.stdout.contains(&secret) && !out.stderr.contains(&secret),
                "{}",
                out.text()
            );
        }
    }
    assert_eq!(
        a.run(&["sync", "recovery-code"]).stdout.trim_end(),
        code.as_str()
    );
}

/// A proxy that counts the connections made to it and answers none.
struct Proxy {
    url: String,
    connections: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

fn proxy() -> Proxy {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let connections = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = connections.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            drop(stream);
        }
    });
    Proxy { url, connections }
}

/// Plain http goes only to this computer and private networks, so a proxy set in the
/// environment is never used for it: neither the sync server nor the site (which is sent the
/// grant) is reached through one.
#[test]
fn plain_http_never_goes_through_a_proxy() {
    let proxy = proxy();
    let site = TestSite::default();
    site.pace(1, 600);
    site.approve_after(1);
    let site_served = site.serve().unwrap();
    let server = TestServer::default();
    server.require_entitlement(&site.token());
    server.offer_files(true);
    let http = server.serve().unwrap();
    let a = Device::new();
    let with_proxy = |args: &[&str]| {
        let mut cmd = a.command(args);
        for name in PROXIES {
            if !name.starts_with("ALL") && !name.starts_with("all") {
                cmd.env(name, &proxy.url);
            }
        }
        out(cmd.output().unwrap())
    };
    let linked = with_proxy(&[
        "sync",
        "link",
        "--site",
        &site_served.url(),
        "--server",
        &http.url(),
    ]);
    assert!(linked.ok, "{}", linked.text());
    let synced = with_proxy(&["sync", "now"]);
    assert!(synced.ok, "{}", synced.text());
    let renewed = with_proxy(&["sync", "renew"]);
    assert!(renewed.ok, "{}", renewed.text());
    assert_eq!(
        proxy.connections.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

/// The site gives a grant once. One that could not be stored when it came (the data directory
/// would not take it) is kept by the waiting `sync link`, which says so and stores it once it
/// can, then creates the library.
#[cfg(unix)]
#[test]
fn sync_link_keeps_a_grant_it_could_not_store_yet() {
    use std::os::unix::fs::PermissionsExt;
    let site = TestSite::default();
    site.pace(1, 600);
    let site_served = site.serve().unwrap();
    let server = TestServer::default();
    server.require_entitlement(&site.token());
    let http = server.serve().unwrap();
    let a = Device::new();
    let child = a
        .command(&[
            "sync",
            "link",
            "--site",
            &site_served.url(),
            "--server",
            &http.url(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let wait_for = |done: &dyn Fn() -> bool| {
        for _ in 0..400 {
            if done() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("waited too long");
    };
    wait_for(&|| site.count(bookmole::test_site::SiteEndpoint::Poll) >= 1);
    let data = a.data_dir();
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o500)).unwrap();
    let blocked = std::fs::File::create(data.join("probe")).is_err();
    site.approve();
    wait_for(&|| site.secrets().len() >= 3);
    std::thread::sleep(std::time::Duration::from_secs(2));
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700)).unwrap();
    let linked = out(child.wait_with_output().unwrap());
    assert!(linked.ok, "{}", linked.text());
    the_code(&linked);
    if blocked {
        assert!(linked.stderr.contains("kept"), "{}", linked.text());
    }
    assert_eq!(server.devices(), 1);
}

/// A `bookmole` built on the sync kernel this build replaced, named by `BOOKMOLE_OLDER_BIN`.
fn older_build() -> PathBuf {
    PathBuf::from(
        std::env::var_os("BOOKMOLE_OLDER_BIN")
            .expect("BOOKMOLE_OLDER_BIN names a bookmole built on the earlier kernel"),
    )
}

/// A device on a build of the sync kernel this one replaced, and devices on this build, sync one
/// library both ways; a library the older build synced opens on this one, and its first sync
/// there sends and brings nothing. Run by hand when the kernel moves, with `BOOKMOLE_OLDER_BIN`
/// naming a `bookmole` built before the move:
/// `cargo test -p bookmole-cli --test sync -- --ignored built_on_the_earlier_kernel`.
#[test]
#[ignore = "needs BOOKMOLE_OLDER_BIN, a bookmole built on the earlier sync kernel"]
fn a_device_built_on_the_earlier_kernel_and_one_built_on_this_sync_both_ways() {
    let older = older_build();
    let server = TestServer::default();
    let http = server.serve().unwrap();
    let url = http.url();
    let (old, new, upgraded) = (Device::new(), Device::new(), Device::new());
    let export = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../engine/tests/fixtures/goodreads/recorded/library-export.csv");
    old.run_on(&older, &["goodreads", "import", export.to_str().unwrap()]);
    let code = the_code(&old.run_on(&older, &["sync", "create", &url, "--label", "Older"]));
    old.run_on(&older, &["sync", "now"]);
    upgraded.run_on_with_stdin(
        &older,
        &["sync", "join", &url, "--label", "Upgraded"],
        &format!("{code}\n"),
    );
    upgraded.run_on(&older, &["sync", "now"]);
    let joined = new.try_run_with_stdin(
        &["sync", "join", &url, "--label", "Newer"],
        &format!("{code}\n"),
    );
    assert!(joined.ok, "{}", joined.text());
    new.run(&["sync", "now"]);
    let titles = new.titles();
    assert_eq!(titles.len(), 5, "{titles:?}");
    assert!(titles.contains(&"Middlemarch".to_string()), "{titles:?}");

    // From this build to the older one, and back.
    new.run(&["set", "Middlemarch", "--page-count", "900"]);
    new.run(&["sync", "now"]);
    old.run_on(&older, &["sync", "now"]);
    let shown = old.run_on(&older, &["show", "Middlemarch"]);
    assert!(shown.stdout.contains("900"), "{}", shown.text());
    old.run_on(&older, &["set", "The Moonstone", "--page-count", "530"]);
    old.run_on(&older, &["sync", "now"]);
    new.run(&["sync", "now"]);
    assert_eq!(new.page_count("The Moonstone"), Some(530));
    assert_eq!(new.page_count("Middlemarch"), Some(900));

    // The older build's library, synced to here, opens on this build and sends nothing.
    upgraded.run_on(&older, &["sync", "now"]);
    let before = server.log_len();
    let first = upgraded.run(&["sync", "now"]);
    assert_eq!(
        first.stdout,
        "nothing to send or bring in.\n",
        "{}",
        first.text()
    );
    assert_eq!(
        server.log_len(),
        before,
        "the first sync on this build sent"
    );
    assert_eq!(upgraded.titles(), titles);
    assert_eq!(upgraded.page_count("Middlemarch"), Some(900));
    assert_eq!(upgraded.page_count("The Moonstone"), Some(530));

    // The upgraded library and the older build go on both ways.
    upgraded.run(&["set", "Kokoro", "--page-count", "248"]);
    upgraded.run(&["sync", "now"]);
    old.run_on(&older, &["sync", "now"]);
    let shown = old.run_on(&older, &["show", "Kokoro"]);
    assert!(shown.stdout.contains("248"), "{}", shown.text());
    old.run_on(
        &older,
        &["set", "Crime and Punishment", "--page-count", "560"],
    );
    old.run_on(&older, &["sync", "now"]);
    for d in [&upgraded, &new] {
        d.run(&["sync", "now"]);
        assert_eq!(d.page_count("Crime and Punishment"), Some(560));
        assert_eq!(d.page_count("Kokoro"), Some(248));
    }
    for d in [&upgraded, &new] {
        let settled = d.run(&["sync", "now"]);
        assert_eq!(settled.stdout, "nothing to send or bring in.\n");
    }
    let settled = old.run_on(&older, &["sync", "now"]);
    assert_eq!(settled.stdout, "nothing to send or bring in.\n");
}
