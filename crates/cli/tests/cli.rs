//! The CLI as a process — the only thing that can observe what the binary
//! actually does.
//!
//! Everything else in this workspace tests the engine. `crates/cli` had tests
//! in `logging.rs` and nowhere else, so argument parsing, selector resolution,
//! the confirmation prompts and the "this command must not open the engine"
//! rules were all enforced by the code alone.
//!
//! Every child is started through `sandbox::command`, under a throwaway `HOME`.
//!
//! Offline throughout — nothing here searches, and the one import path used
//! (`ko pull`) reads a committed fixture.

mod sandbox;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const SYNTHETIC: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../engine/tests/fixtures/koreader/synthetic"
);

struct Cli {
    root: tempfile::TempDir,
}

struct Out {
    ok: bool,
    stdout: String,
    stderr: String,
}

impl Cli {
    fn new() -> Cli {
        Cli {
            root: tempfile::tempdir().expect("tempdir"),
        }
    }

    /// The binary, sandboxed under this test's root.
    fn command(&self) -> Command {
        sandbox::command(self.root.path())
    }

    fn data_dir(&self) -> PathBuf {
        self.root.path().join("data")
    }

    fn try_run(&self, args: &[&str]) -> Out {
        self.try_run_in(&self.data_dir(), args)
    }

    /// The same, started from `cwd`.
    fn try_run_in(&self, cwd: &Path, args: &[&str]) -> Out {
        self.try_run_with_path(cwd, None, args)
    }

    /// As `try_run_in`, with `PATH` prefixed by `bin_dir`: a per-child value, not a `set_var` racing
    /// other tests.
    fn try_run_with_path(&self, cwd: &Path, bin_dir: Option<&Path>, args: &[&str]) -> Out {
        let path = match bin_dir {
            Some(dir) => {
                let existing = std::env::var("PATH").unwrap_or_default();
                format!("{}:{existing}", dir.display())
            }
            None => std::env::var("PATH").unwrap_or_default(),
        };
        let out: Output = self
            .command()
            .env("PATH", path)
            .args(["--data-dir", self.data_dir().to_str().unwrap()])
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("the binary runs");
        Out {
            ok: out.status.success(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    /// As `try_run`, with `input` on stdin.
    fn try_run_with_input(&self, args: &[&str], input: &str) -> Out {
        use std::io::Write as _;
        let mut child = self
            .command()
            .args(["--data-dir", self.data_dir().to_str().unwrap()])
            .args(args)
            .current_dir(self.data_dir())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("the binary runs");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let out = child.wait_with_output().expect("the binary ends");
        Out {
            ok: out.status.success(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    fn run(&self, args: &[&str]) -> Out {
        let out = self.try_run(args);
        assert!(
            out.ok,
            "`bookmole {}` failed\n--- stdout ---\n{}\n--- stderr ---\n{}",
            args.join(" "),
            out.stdout,
            out.stderr
        );
        out
    }
}

impl Out {
    fn has(&self, needle: &str) -> &Out {
        assert!(
            self.stdout.contains(needle) || self.stderr.contains(needle),
            "expected {needle:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            self.stdout,
            self.stderr
        );
        self
    }

    fn lacks(&self, needle: &str) -> &Out {
        assert!(
            !self.stdout.contains(needle) && !self.stderr.contains(needle),
            "did not expect {needle:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            self.stdout,
            self.stderr
        );
        self
    }

    /// Parses the id from `render::book_line`'s `#<id>  …`, so tests assert the contract between
    /// commands.
    fn book_id(&self) -> String {
        self.stdout
            .split('#')
            .nth(1)
            .and_then(|rest| {
                let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
                (!digits.is_empty()).then_some(digits)
            })
            .unwrap_or_else(|| panic!("no `#<id>` in output:\n{}", self.stdout))
    }
}

fn place(dst_root: &Path, fixture: &str) -> PathBuf {
    let src = Path::new(SYNTHETIC).join(fixture);
    let dst = dst_root.join(fixture);
    std::fs::create_dir_all(&dst).unwrap();
    let mut sidecar = None;
    for entry in std::fs::read_dir(&src).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        std::fs::copy(entry.path(), dst.join(&name)).unwrap();
        let n = name.to_string_lossy().into_owned();
        if n.starts_with("metadata.") && n.ends_with(".lua") {
            sidecar = Some(dst.join(n));
        }
    }
    sidecar.expect("fixture has a sidecar")
}

/// Compares subcommand names, not help text, so only an added, removed or renamed command fails.
#[test]
fn the_subcommand_set_is_what_we_decided() {
    let cli = Cli::new();
    let help = cli.run(&["--help"]).stdout;

    let mut found: Vec<&str> = help
        .lines()
        .skip_while(|l| !l.starts_with("Commands:"))
        .skip(1)
        .take_while(|l| l.starts_with("  ") && !l.trim().is_empty())
        .filter_map(|l| l.split_whitespace().next())
        .filter(|name| name.chars().all(|c| c.is_ascii_lowercase() || c == '-'))
        .collect();
    found.sort_unstable();
    found.dedup();

    let expected = [
        "activity",
        "add",
        "backlinks",
        "bib",
        "calibre",
        "cards",
        "cite",
        "citekey",
        "config",
        "covers",
        "enrich",
        "epub",
        "events",
        "files",
        "find",
        "goodreads",
        "help",
        "highlights",
        "identify",
        "import",
        "ko",
        "links",
        "list",
        "merge",
        "note",
        "notes",
        "part",
        "passage",
        "progress",
        "query",
        "quotes",
        "rating",
        "ref",
        "reflect",
        "removed",
        "repl",
        "restore",
        "review",
        "rm",
        "search",
        "set",
        "show",
        "sort-keys",
        "sync",
        "toc",
        "zotero",
    ];
    assert_eq!(
        found, expected,
        "the subcommand set changed. If that was deliberate, update this list \
         in the same commit — that is the point of it."
    );
}

/// `config` must not open the engine, so must not create `database/`; observable only from outside.
#[test]
fn config_never_opens_the_engine() {
    let cli = Cli::new();
    let scratch = cli.root.path().join("scratch");
    std::fs::create_dir_all(&scratch).unwrap();

    cli.try_run_in(&scratch, &["config", "show"]);

    assert!(
        !scratch.join("database").exists(),
        "`config` created a database/ in the working directory"
    );
    assert!(
        !cli.data_dir().join("database").exists(),
        "`config` created a database/ in the data dir"
    );
}

#[test]
fn an_empty_library_says_so_and_writes_only_where_told() {
    let cli = Cli::new();
    let scratch = cli.root.path().join("scratch2");
    std::fs::create_dir_all(&scratch).unwrap();

    cli.try_run_in(&scratch, &["list"]).has("library is empty");

    assert!(cli.data_dir().join("database/app.db").is_file());
    assert!(
        !scratch.join("database").exists(),
        "--data-dir was ignored and the cwd was used instead"
    );
}

/// Run the binary with **no** `--data-dir` and no `BOOKMOLE_DATA_DIR`, from
/// `cwd`, so the library lands at the default location under the sandbox's
/// `HOME`.
fn run_without_data_dir(cli: &Cli, cwd: &Path, args: &[&str]) -> Out {
    let out = cli
        .command()
        .args(args)
        .current_dir(cwd)
        .env_remove("BOOKMOLE_DATA_DIR")
        .output()
        .expect("the binary runs");
    let out = Out {
        ok: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    };
    assert!(
        out.ok,
        "`bookmole {}` failed\n--- stdout ---\n{}\n--- stderr ---\n{}",
        args.join(" "),
        out.stdout,
        out.stderr
    );
    out
}

/// Spelled out per platform rather than asked of the resolver under test.
fn default_library_under(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/bookmole")
    } else {
        home.join(".local/share/bookmole")
    }
}

#[test]
fn two_working_directories_see_one_library_at_the_default_location() {
    let cli = Cli::new();
    let a = cli.root.path().join("cwd-a");
    let b = cli.root.path().join("cwd-b");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Gen-Summary.sdr");

    run_without_data_dir(&cli, &a, &["list"]).has("library is empty");
    let library = default_library_under(&cli.root.path().join("home"));
    assert!(
        library.join("database/app.db").is_file(),
        "no library at {}",
        library.display()
    );

    run_without_data_dir(&cli, &a, &["ko", "pull", sidecar.to_str().unwrap()]);
    run_without_data_dir(&cli, &b, &["list"]).has("A Rated Book");

    for cwd in [&a, &b] {
        assert!(
            !cwd.join("database").exists(),
            "{} grew a library of its own",
            cwd.display()
        );
    }
    assert!(
        !cli.data_dir().join("database").exists(),
        "the sandbox's --data-dir was never passed, so nothing belongs there"
    );
}

#[test]
fn no_home_is_an_error_not_a_library_in_the_cwd() {
    let cli = Cli::new();
    let cwd = cli.root.path().join("homeless");
    std::fs::create_dir_all(&cwd).unwrap();
    let out = cli
        .command()
        .arg("list")
        .current_dir(&cwd)
        .env_remove("BOOKMOLE_DATA_DIR")
        .env_remove("XDG_DATA_HOME")
        .env_remove("APPDATA")
        .env_remove("HOME")
        .output()
        .expect("the binary runs");
    assert!(!out.status.success(), "ran with no home and no data dir");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("BOOKMOLE_DATA_DIR"), "{stderr}");
    assert!(!cwd.join("database").exists(), "fell back to the cwd");
}

#[test]
fn pull_then_progress_then_show_agree_about_the_same_book() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Gen-Summary.sdr");

    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);

    let listed = cli.run(&["list"]);
    listed.has("A Rated Book");
    let id = listed.book_id();

    cli.run(&["progress", &id, "120"]);
    cli.run(&["show", &id]).has("120").has("A Rated Book");
}

/// `ko pull` and `ko link` take a book's `.sdr` directory as their help says, not only the
/// sidecar file inside it.
#[test]
fn pull_and_link_take_the_sdr_directory() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sdr = |fixture: &str| {
        let sidecar = place(&device, fixture);
        sidecar.parent().unwrap().to_str().unwrap().to_owned()
    };

    cli.run(&["ko", "pull", &sdr("Gen-Summary.sdr")]);
    let listed = cli.run(&["list"]);
    listed.has("A Rated Book");
    let id = listed.book_id();

    let middlemarch = sdr("Middlemarch.sdr");
    cli.run(&["ko", "link", &middlemarch, &id])
        .has("linked")
        .has("0d6ba6c47caf63b8b3d1a2b3c4d5e6f7");

    let empty = device.join("Nothing.sdr");
    std::fs::create_dir_all(&empty).unwrap();
    let refused = cli.try_run(&["ko", "pull", empty.to_str().unwrap()]);
    assert!(!refused.ok);
    refused.has("holds no KOReader sidecar");

    let shared = sdr("Gen-Summary-Legacy.sdr");
    std::fs::write(
        Path::new(&shared).join("metadata.pdf.lua"),
        std::fs::read(Path::new(&middlemarch).join("metadata.epub.lua")).unwrap(),
    )
    .unwrap();
    let refused = cli.try_run(&["ko", "pull", &shared]);
    assert!(!refused.ok);
    refused
        .has("metadata.epub.lua, metadata.pdf.lua")
        .has("name the one you mean");
}

/// EOF at a confirmation prompt must decline; reading it as yes would destroy a library unattended.
#[test]
fn a_destructive_command_declines_when_it_cannot_ask() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Gen-Summary.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);
    let id = cli.run(&["list"]).book_id();

    cli.run(&["rm", &id]).has("kept.");
    cli.run(&["list"]).has("A Rated Book");

    cli.run(&["rm", &id, "--yes"]);
    cli.run(&["list"]).has("library is empty");
}

#[test]
fn a_removed_book_waits_in_recently_deleted_until_restored() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Gen-Summary.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);
    let id = cli.run(&["list"]).book_id();
    cli.run(&["removed"]).has("Recently deleted is empty");

    cli.run(&["rm", &id, "--yes"])
        .has("moved A Rated Book to Recently deleted")
        .has("bookmole restore");
    cli.run(&["list"]).has("library is empty");
    let shown = cli.try_run(&["show", &id]);
    assert!(!shown.ok);
    shown.has("bookmole removed");
    cli.run(&["removed"])
        .has("A Rated Book")
        .has("goes for good here after");

    cli.run(&["restore", "Rated"]).has("restored");
    cli.run(&["list"]).has("A Rated Book");
    cli.run(&["removed"]).has("Recently deleted is empty");
    let again = cli.try_run(&["restore", &id]);
    assert!(!again.ok);
    again.has("nothing in Recently deleted matches");
}

#[test]
fn rm_now_removes_a_book_for_good_only_once_its_title_is_typed() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Gen-Summary.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);
    let id = cli.run(&["list"]).book_id();

    let declined = cli.try_run_with_input(&["rm", &id, "--now"], "Middlemarch\n");
    assert!(declined.ok);
    declined
        .has("removes")
        .has("its notes stay, with no book")
        .has("cannot be restored")
        .has("kept.");
    cli.run(&["list"]).has("A Rated Book");
    let silent = cli.try_run(&["rm", &id, "--now"]);
    silent.has("kept.");
    cli.run(&["list"]).has("A Rated Book");

    // --yes does not skip the title, and a title given must be exact.
    cli.run(&["rm", &id, "--now", "--yes"]).has("kept.");
    let wrong = cli.try_run(&["rm", &id, "--now", "--title", "a rated book"]);
    assert!(!wrong.ok);
    wrong.has("nothing was removed");
    let typed = cli.try_run_with_input(&["rm", &id, "--now"], "a rated book\n");
    typed.has("kept.");
    cli.run(&["list"]).has("A Rated Book");

    // From Recently deleted too, typed.
    cli.run(&["rm", &id, "--yes"]);
    let done = cli.try_run_with_input(&["rm", &id, "--now"], "A Rated Book\n");
    assert!(done.ok, "{}", done.stderr);
    done.has("removed A Rated Book for good");
    cli.run(&["list"]).has("library is empty");
    cli.run(&["removed"]).has("Recently deleted is empty");
    let gone = cli.try_run(&["rm", &id, "--now", "--title", "A Rated Book"]);
    assert!(!gone.ok);
}

#[test]
fn rm_now_takes_the_exact_title_from_a_script() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Gen-Summary.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);
    let id = cli.run(&["list"]).book_id();
    cli.run(&["rm", &id, "--now", "--title", "A Rated Book"])
        .has("removed A Rated Book for good");
    cli.run(&["list"]).has("library is empty");
}

#[test]
fn reflect_show_creates_neither_a_note_nor_a_reading() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Unmatched.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);
    let id = cli.run(&["list"]).book_id();

    cli.run(&["reflect", &id, "--show"])
        .has("no reflection yet");
    cli.run(&["notes"]).lacks("Reflection:");
    cli.run(&["show", &id]).lacks("reading 1/1");

    cli.run(&["reflect", &id, "--no-edit"]);
    cli.run(&["notes"]).has("Reflection:");
    cli.run(&["show", &id]).has("reading 1/1");
}

#[test]
fn a_failed_editor_keeps_the_draft_and_says_where() {
    let cli = Cli::new();
    let tmp = cli.root.path().join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let out = cli
        .command()
        .env("EDITOR", "false")
        .env("TMPDIR", &tmp)
        .args(["--data-dir", cli.data_dir().to_str().unwrap(), "note"])
        .output()
        .expect("the binary runs");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    let kept: Vec<_> = std::fs::read_dir(&tmp)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(
        stderr.contains(&format!("the draft is kept at {}", kept[0].display())),
        "{stderr}"
    );
    cli.run(&["notes"]).lacks("Untitled");
}

#[test]
fn links_reads_both_directions_and_prints_a_dangling_target_as_text() {
    let cli = Cli::new();

    cli.run(&[
        "note",
        "Her whole life is [[Vocation]].",
        "--title",
        "Dorothea",
    ]);
    cli.run(&[
        "note",
        "Grief with no bottom. Cf. [[Dorothea]], and [[Lydgate]] later.",
        "--title",
        "Vocation",
    ]);

    cli.run(&["links", "Dorothea"])
        .has("links out:")
        .has("“Vocation”")
        .has("links in:");

    let han = cli.run(&["links", "Vocation"]);
    han.has("“Dorothea”");
    han.has("“Lydgate”").has("text");

    let missing = cli.try_run(&["links", "Lydgate"]);
    assert!(!missing.ok, "a selector matching no note must not exit 0");
    missing.has("no note matches");
}

/// The binary finds calibre on `PATH`. The absent branch is asserted in `commands::calibre::tests`,
/// where it is deterministic.
#[cfg(unix)]
#[test]
fn calibre_is_found_on_path_and_both_tiers_run_through_the_binary() {
    use std::os::unix::fs::PermissionsExt;

    let cli = Cli::new();
    let bin = cli.root.path().join("fakebin");
    std::fs::create_dir_all(&bin).unwrap();
    let lib = cli.root.path().join("callib");
    std::fs::create_dir_all(&lib).unwrap();
    // The marker the engine requires before running calibredb; without it a mistyped path makes
    // calibre create a library.
    std::fs::write(lib.join("metadata.db"), b"").unwrap();

    let write = |name: &str, body: &str| {
        let p = bin.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    write("ebook-convert", "cp \"$1\" \"$2\"");
    write(
        "calibredb",
        r#"cat <<'EOF'
[{"id": 1, "uuid": "aaaa-bbbb", "title": "War and Peace", "authors": "Leo Tolstoy & Constance Garnett", "tags": ["fiction"]}]
EOF"#,
    );

    let with_fakes = |args: &[&str]| cli.try_run_with_path(&cli.data_dir(), Some(&bin), args);

    let status = with_fakes(&["calibre", "status"]);
    assert!(status.ok, "status must not fail\n{}", status.stderr);
    status
        .has("ebook-convert")
        .has("calibredb")
        .has("conversion and library import are available.");

    with_fakes(&["calibre", "import", "--library", lib.to_str().unwrap()]).has("War and Peace");
    cli.run(&["list"]).has("War and Peace");

    let input = cli.root.path().join("in.epub");
    let output = cli.root.path().join("out.azw3");
    std::fs::write(&input, b"epub").unwrap();
    with_fakes(&[
        "calibre",
        "convert",
        input.to_str().unwrap(),
        output.to_str().unwrap(),
    ])
    .has("out.azw3");
    assert!(output.is_file());
    with_fakes(&[
        "calibre",
        "convert",
        input.to_str().unwrap(),
        output.to_str().unwrap(),
    ])
    .has("--force");
}

#[test]
fn a_bad_selector_fails_loudly_and_an_underspecified_sync_writes_nothing() {
    let cli = Cli::new();
    let bad = cli.try_run(&["show", "zzz-no-such-book"]);
    assert!(!bad.ok, "an unmatched selector must not exit 0");
    bad.has("zzz-no-such-book");

    let device = cli.root.path().join("mount");
    place(&device, "Gen-Summary.sdr");

    let vague = cli.run(&["ko", "sync", device.to_str().unwrap()]);
    vague.has("--all");
    cli.run(&["list"]).has("library is empty");
}

#[test]
fn an_empty_activity_log_names_the_move_and_a_refill_measures_nothing_it_did_not() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Gen-Summary.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);
    let id = cli.run(&["list"]).book_id();

    cli.run(&["activity", "--from", "2020-01-01", "--to", "2035-01-01"])
        .has("nothing recorded here yet")
        .has("activity --refill");

    let refilled = cli.run(&[
        "activity",
        "--refill",
        "--days",
        "--from",
        "2020-01-01",
        "--to",
        "2035-01-01",
    ]);
    refilled.has("rebuilt from what was already here");
    refilled.has("not measured").lacks("nothing recorded here");
    refilled.lacks("streak").lacks("goal");

    // These days are `measured` yet carry no minutes: confidence is about the day, not the columns
    // beside it.
    cli.run(&["activity", "--book", &id])
        .has("koreader")
        .has("measured")
        .has("—");
}

#[test]
fn a_book_with_no_epub_says_there_is_no_file_rather_than_no_chapters() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Gen-Summary.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);
    let id = cli.run(&["list"]).book_id();

    cli.run(&["toc", &id])
        .has("no epub here")
        .has("bookmole epub");
}

#[test]
fn set_writes_the_series_pair_and_refuses_half_of_it() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Gen-Summary.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);
    let id = cli.run(&["list"]).book_id();

    let orphan = cli.try_run(&["set", &id, "--series-index", "2"]);
    assert!(!orphan.ok, "an index with no series is not a correction");
    assert!(orphan.stderr.contains("in no series"), "{}", orphan.stderr);

    cli.run(&[
        "set",
        &id,
        "--series",
        "Dune",
        "--series-index",
        "2",
        "--subject",
        "Fiction / Literary",
    ])
    .has("series")
    .has("Fiction / Literary");

    cli.run(&["show", &id])
        .has("Dune #2")
        .has("Fiction / Literary");

    cli.run(&["set", &id, "--series-index", "3"])
        .has("series_index");
    cli.run(&["show", &id]).has("Dune #3");
}

#[test]
fn set_makes_an_image_the_books_cover_and_refuses_what_is_not_one() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Gen-Summary.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);
    let id = cli.run(&["list"]).book_id();

    let text = cli.root.path().join("notes.txt");
    std::fs::write(&text, "not a picture").unwrap();
    let refused = cli.try_run(&["set", &id, "--cover", text.to_str().unwrap()]);
    assert!(!refused.ok, "text is not a cover");
    assert!(
        refused.stderr.contains("not an image"),
        "{}",
        refused.stderr
    );

    let png = cli.root.path().join("cover.png");
    std::fs::write(
        &png,
        [
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9c, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
        ],
    )
    .unwrap();
    cli.run(&["set", &id, "--cover", png.to_str().unwrap()])
        .has("the cover is yours now");
}

#[test]
fn the_cover_back_fill_is_reachable_from_the_binary() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Gen-Summary.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);

    cli.run(&["covers"])
        .has("already measured")
        .lacks("0 covers");
}

#[test]
fn an_imported_highlight_is_findable_from_the_command_line() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Gen-Summary.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);

    cli.run(&["find", "passage"])
        .has("highlight")
        .has(">>passage<<");

    cli.run(&["find", "passage", "--notes"])
        .has("no notes match");
    cli.run(&["find", "passage", "--highlights"])
        .has(">>passage<<");
}

#[test]
fn a_passage_link_is_listed_from_both_ends() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Gen-Summary.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);
    let uri = cli.run(&["ref", "passage", "1"]).stdout.trim().to_string();
    let body = format!("It ends on [the passage]({uri}).");
    cli.run(&["note", &body, "--title", "Finale"]);

    cli.run(&["links", "Finale"])
        .has("links out:")
        .has("passage #1");
    let out = cli.run(&["links", "Finale", "--json"]);
    let json: serde_json::Value = serde_json::from_str(&out.stdout).expect("json");
    assert_eq!(json["out"][0]["form"], "uri");
    assert_eq!(json["out"][0]["target_kind"], "passage");
    assert_eq!(json["out"][0]["resolved"]["id"], 1);

    cli.run(&["backlinks", "passage", &uri])
        .has("passage #1")
        .has("linked from:")
        .has("“Finale”");
    let back = cli.run(&["backlinks", "passage", "1", "--json"]);
    let rows: serde_json::Value = serde_json::from_str(&back.stdout).expect("json");
    assert_eq!(rows[0]["note"]["title"], "Finale");
    assert_eq!(rows[0]["link"]["span"]["start"], "It ends on ".len());

    cli.run(&["backlinks", "item", "1"])
        .has("nothing links here yet");
    let wrong = cli.try_run(&["backlinks", "note", &uri]);
    assert!(!wrong.ok);
    wrong.has("names a passage, not a note");
}

/// A query string on a link is not part of its reference; a note's link to a passage block
/// shows the note and the passage; a reference that does not read says so, with its kind.
#[test]
fn a_link_shows_what_it_reaches_whatever_form_it_takes() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Gen-Summary.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);
    cli.run(&["note", "Who can quit young lives?", "--title", "Prelude"]);
    let passage = cli.run(&["ref", "passage", "1"]).stdout.trim().to_string();
    let note = cli.run(&["ref", "note", "1"]).stdout.trim().to_string();
    let passage_ref = passage.trim_start_matches("bookmole://passage/");
    let body = format!(
        "[a]({passage}?from=x#Opening) and [b]({note}#^p-{passage_ref}) \
         and [c](bookmole://passage/middlemarch)."
    );
    cli.run(&["note", &body, "--title", "Finale"]);

    let shown = cli.run(&["links", "Finale"]);
    shown
        .has("passage #1")
        .has("“Prelude”")
        .has("bookmole://passage/middlemarch  (not a reference this version can read)");
    let out = cli.run(&["links", "Finale", "--json"]);
    let json: serde_json::Value = serde_json::from_str(&out.stdout).expect("json");
    assert_eq!(json["out"][0]["target_ref"], passage_ref);
    assert_eq!(json["out"][0]["resolved"]["id"], 1);
    assert_eq!(json["out"][1]["target_kind"], "passage");
    assert_eq!(
        json["out"][1]["note_ref"],
        note.trim_start_matches("bookmole://note/")
    );
    assert_eq!(json["out"][1]["to_note_id"], 1);
    cli.run(&["backlinks", "note", "1"]).has("“Finale”");
}

#[test]
fn a_reference_made_from_the_command_line_opens_its_passage() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Gen-Summary.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);

    let made = cli.run(&["ref", "passage", "1", "--json"]);
    let json: serde_json::Value = serde_json::from_str(&made.stdout).expect("json");
    let uri = json["uri"].as_str().unwrap().to_string();
    assert!(uri.starts_with("bookmole://passage/"), "{uri}");
    cli.run(&["ref", "passage", "1"]).has(&uri);

    let shown = cli.run(&["passage", &uri, "--json"]);
    let passage: serde_json::Value = serde_json::from_str(&shown.stdout).expect("json");
    assert_eq!(passage["id"], 1);
    assert_eq!(passage["ref"].as_str(), Some(uri.as_str()));
    cli.run(&["passage", json["ref"].as_str().unwrap()])
        .has("#1 ");

    let wrong = cli.try_run(&["passage", "middlemarch"]);
    assert!(!wrong.ok);
    wrong.has("is not a passage id, reference or bookmole://passage/ link");
    let missing = cli.try_run(&["passage", "9999"]);
    assert!(!missing.ok);
    missing.has("no passage here is `9999`");
}

#[test]
fn a_search_that_finds_nothing_is_never_an_error() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Gen-Summary.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);

    let none = cli.run(&["find", "thermodynamics"]);
    none.has("no notes or highlights match");
    assert!(
        !none.stdout.contains('0'),
        "absence is not zero: {}",
        none.stdout
    );

    cli.run(&["find", "   "]).has("nothing to search for");
    cli.run(&["find", "don't"])
        .has("no notes or highlights match");
    cli.run(&["find", "C++"])
        .has("no notes or highlights match");
}

/// The sort-key back-fill verb exists, opens the engine and exits 0; every book is filed on the way
/// in, so the already-done line must not be a zero.
#[test]
fn the_sort_key_back_fill_is_reachable_from_the_binary() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Gen-Summary.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);

    cli.run(&["sort-keys"])
        .has("already files")
        .lacks("0 books");
}

#[test]
fn cards_export_writes_anki_headers_and_a_stable_guid() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Middlemarch.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);

    let out = cli.root.path().join("deck.txt");
    cli.run(&["cards", "export", "--out", out.to_str().unwrap()])
        .has("1 card ->")
        .has("deck.txt");
    let first = std::fs::read_to_string(&out).unwrap();
    let lines: Vec<&str> = first.lines().collect();
    assert_eq!(
        &lines[..6],
        [
            "#separator:tab",
            "#html:true",
            "#notetype:Basic",
            "#deck column:3",
            "#tags column:4",
            "#guid column:5",
        ]
    );
    assert_eq!(lines.len(), 7, "{first}");
    assert_eq!(lines[6].split('\t').count(), 5, "{first}");

    cli.run(&["cards", "export", "--out", out.to_str().unwrap()])
        .has("nothing written: every card had gone out in an earlier file")
        .has("--all");
    assert_eq!(std::fs::read_to_string(&out).unwrap(), first, "rewritten");

    let again = cli.root.path().join("again.txt");
    cli.run(&["cards", "export", "--all", "--out", again.to_str().unwrap()]);
    let guid = |t: &str| {
        t.lines()
            .nth(6)
            .unwrap()
            .rsplit('\t')
            .next()
            .unwrap()
            .to_string()
    };
    assert_eq!(
        guid(&first),
        guid(&std::fs::read_to_string(&again).unwrap())
    );
}

#[test]
fn an_export_that_cannot_be_written_sends_no_card() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Middlemarch.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);

    let out = cli.root.path().join("no such folder/deck.txt");
    let failed = cli.try_run(&["cards", "export", "--out", out.to_str().unwrap()]);
    assert!(!failed.ok);
    let out = cli.root.path().join("deck.txt");
    cli.run(&["cards", "export", "--out", out.to_str().unwrap()])
        .has("1 card ->");
}

/// A code no reader could show is refused before anything is sent.
#[test]
fn a_pairing_that_fails_exits_non_zero() {
    let cli = Cli::new();
    let out = cli.try_run(&["ko", "pair", "nope"]);
    assert!(!out.ok, "{}", out.stdout);
    assert!(out.stderr.contains("not a pairing code"), "{}", out.stderr);
    assert!(out.stderr.contains("on the reader"), "{}", out.stderr);
}

#[test]
fn the_menu_ends_with_its_input() {
    let cli = Cli::new();
    let mut child = cli
        .command()
        .arg("repl")
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("the binary runs");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if std::time::Instant::now() > until {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("still asking after its input ended");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert!(status.success());
}

/// The sandbox's home is empty until a library is opened at the default location in it.
#[test]
fn an_empty_data_dir_opens_no_library() {
    let cli = Cli::new();
    let out = cli
        .command()
        .args(["--data-dir", "", "list"])
        .env_remove("BOOKMOLE_DATA_DIR")
        .output()
        .expect("the binary runs");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(stderr.contains("--data-dir"), "{stderr}");
    let home = std::fs::read_dir(cli.root.path().join("home")).unwrap();
    assert_eq!(
        home.count(),
        0,
        "something was made at the default location"
    );
}

fn run_at(cli: &Cli, data: &Path, extra: &[&str], args: &[&str]) -> Out {
    let out = cli
        .command()
        .args(extra)
        .args(["--data-dir", data.to_str().unwrap()])
        .args(args)
        .output()
        .expect("the binary runs");
    let out = Out {
        ok: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    };
    assert!(
        out.ok,
        "`bookmole {}` failed\n--- stdout ---\n{}\n--- stderr ---\n{}",
        args.join(" "),
        out.stdout,
        out.stderr
    );
    out
}

/// `~/Dropbox` under the sandbox `HOME` is a synced root on macOS and Linux; no real folder is
/// touched.
#[test]
fn a_library_in_a_synced_folder_is_named_once_on_stderr() {
    const SAID: &str = "The library is in Dropbox";
    let cli = Cli::new();
    let synced = cli.root.path().join("home/Dropbox/rb");

    let out = run_at(&cli, &synced, &[], &["list"]);
    out.has("library is empty");
    assert_eq!(out.stderr.matches(SAID).count(), 1, "{}", out.stderr);
    assert!(
        !out.stdout.contains(SAID),
        "stdout is for scripts: {}",
        out.stdout
    );
    assert!(out.stderr.contains("BOOKMOLE_DATA_DIR"), "{}", out.stderr);
    assert!(synced.join("database/app.db").is_file(), "it opened anyway");

    run_at(&cli, &synced, &["--quiet"], &["list"]).lacks(SAID);
    run_at(&cli, &cli.data_dir(), &[], &["list"]).lacks("The library is in");
}

#[test]
fn the_book_store_is_reachable_from_the_binary_and_previews_before_it_copies() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Middlemarch.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);

    cli.run(&["files"]).has("calibre").has("(default)");
    let book = cli.root.path().join("download.epub");
    std::fs::write(&book, b"not really an epub").unwrap();
    cli.run(&["files", "add", "Middlemarch", book.to_str().unwrap()])
        .has("added")
        .has("Middlemarch.epub");
    cli.run(&["files", "list", "Middlemarch"]).has("here");
    cli.run(&["files", "list"]).has("here").has("Middlemarch");

    cli.run(&["files", "home", "bookmole"])
        .has("twice the disk")
        .has("--yes");
    cli.run(&["files"]).has("calibre");
    cli.run(&["files", "home", "bookmole", "--yes"])
        .has("Bookmole is the home");
    cli.run(&["files", "status"])
        .has("bookmole")
        .lacks("not finished");
    cli.run(&["files", "unreferenced"]).has("belongs to a book");

    std::fs::remove_file(cli.data_dir().join("books/.bookmole-store")).unwrap();
    cli.run(&["files"]).has("--adopt");
    let elsewhere = cli.root.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("letter.txt"), b"dear reader").unwrap();
    let refused = cli.try_run(&["files", "location", elsewhere.to_str().unwrap()]);
    assert!(!refused.ok);
    assert!(refused.stderr.contains("--adopt"), "{}", refused.stderr);
    cli.run(&["files", "location", "--default", "--adopt"])
        .has("adopted: 1 recorded file(s) found in place");
}

/// The note changes under an open editor (here its file, as a sync writes it): nothing is saved,
/// the editor opens again with both versions marked, and what the reader keeps is saved.
#[cfg(unix)]
#[test]
fn a_reflection_changed_while_its_editor_was_open_is_shown_both_ways_before_saving() {
    use std::os::unix::fs::PermissionsExt;

    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Unmatched.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);
    let id = cli.run(&["list"]).book_id();
    cli.run(&["reflect", &id, "--no-edit"]);

    let vault = cli.data_dir().join("vault");
    let count = cli.root.path().join("editor-runs");
    let editor = cli.root.path().join("editor.sh");
    std::fs::write(
        &editor,
        format!(
            r#"#!/bin/sh
n=$(cat '{count}' 2>/dev/null || echo 0); n=$((n+1)); echo $n > '{count}'
if [ "$n" = 1 ]; then
  find '{vault}' -name '*.md' -exec sh -c 'printf "\nWritten elsewhere meanwhile.\n" >> "$1"' _ {{}} \;
  printf 'Typed here.\n' > "$1"
else
  grep -q 'Typed here.' "$1" && grep -q 'Written elsewhere meanwhile.' "$1" || exit 1
  printf 'Typed here, and kept what came.\n' > "$1"
fi
"#,
            count = count.display(),
            vault = vault.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755)).unwrap();

    let out = cli
        .command()
        .env("EDITOR", &editor)
        .args([
            "--data-dir",
            cli.data_dir().to_str().unwrap(),
            "reflect",
            &id,
        ])
        .output()
        .expect("the binary runs");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("changed on another device"), "{stderr}");
    assert_eq!(std::fs::read_to_string(&count).unwrap().trim(), "2");
    cli.run(&["reflect", &id, "--show"])
        .has("Typed here, and kept what came.")
        .lacks("Written elsewhere meanwhile.");
}

impl Cli {
    /// The library with every provider off, so nothing the binary does here can reach one: what
    /// a file names stays waiting to be looked up.
    fn offline(self) -> Cli {
        let data = self.data_dir();
        std::fs::create_dir_all(&data).unwrap();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let engine = bookmole::Engine::open(bookmole::EngineConfig::rooted_at(data))
                .await
                .unwrap();
            for p in bookmole::ProviderId::ALL {
                engine.set_search_provider_enabled(p, false).await.unwrap();
            }
        });
        self
    }

    /// A small PDF stating `title`, naming `doi` in its `/Info` when given.
    fn pdf(&self, name: &str, title: &str, doi: Option<&str>) -> PathBuf {
        let mut info = vec![("Title".to_string(), title.as_bytes().to_vec())];
        if let Some(doi) = doi {
            info.push(("doi".into(), doi.as_bytes().to_vec()));
        }
        let bytes = bookmole::pdf::SyntheticPdf {
            pages: 3,
            info,
            ..Default::default()
        }
        .build();
        let path = self.root.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }
}

#[test]
fn a_file_naming_no_identifier_is_added_unidentified_and_its_kind_can_be_set() {
    let cli = Cli::new().offline();
    let path = cli.pdf("notes.pdf", "Notes on Middlemarch", None);
    let added = cli.run(&["import", path.to_str().unwrap()]);
    added
        .has("added #")
        .has("Notes on Middlemarch")
        .has("not identified")
        .lacks("not looked up yet");
    let id = added.book_id();

    cli.run(&["set", &id, "--kind", "Essay"])
        .has("kind")
        .has("essay");
    cli.run(&["show", &id]).has("kind").has("essay");

    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let engine = bookmole::Engine::open(bookmole::EngineConfig::rooted_at(cli.data_dir()))
            .await
            .unwrap();
        engine
            .set_item_field(id.parse().unwrap(), "container-title", "Blackwood's")
            .await
            .unwrap();
    });
    let refused = cli.try_run(&["set", &id, "--kind", "essay", "--clear-kind"]);
    assert!(!refused.ok);
    cli.run(&[
        "set",
        &id,
        "--clear-kind",
        "--clear-detail",
        "container-title",
        "--clear-detail",
        "volume",
    ])
    .has("no longer said to be essay")
    .has("container-title cleared")
    .has("had no volume");
    cli.run(&["show", &id]).lacks("essay").lacks("Blackwood's");
    cli.run(&["set", &id, "--clear-kind"])
        .has("its kind was not known");
    let refused = cli.try_run(&["set", &id, "--kind", "essay", "--reset-kind"]);
    assert!(!refused.ok);
    cli.run(&[
        "set",
        &id,
        "--reset-kind",
        "--reset-detail",
        "container-title",
    ])
    .has("its kind is the providers' again; none has said one")
    .has("container-title is the providers' again");
    cli.run(&["show", &id]).lacks("essay").lacks("Blackwood's");

    cli.run(&["import", path.to_str().unwrap()])
        .has("already in the library");

    let fb2 = cli.root.path().join("Romola.fb2");
    std::fs::write(&fb2, b"<FictionBook/>").unwrap();
    cli.run(&["import", fb2.to_str().unwrap()])
        .has("added #")
        .has("Romola")
        .has("not identified");
    let txt = cli.root.path().join("Romola notes.txt");
    std::fs::write(&txt, b"Savonarola").unwrap();
    let refused = cli.try_run(&["import", txt.to_str().unwrap()]);
    assert!(!refused.ok);
    refused
        .has("Romola notes.txt is a .txt file, which is not added")
        .has("a PDF (.pdf), an EPUB (.epub, .kepub)");
}

#[test]
fn a_pdf_that_cannot_be_read_is_added_and_both_import_and_highlights_say_why_it_has_no_marks() {
    let cli = Cli::new().offline();
    let mut arrays = b"[".to_vec();
    arrays.extend(std::iter::repeat_n(*b"[]", 1_100_000).flatten());
    arrays.push(b']');
    let objects: [&[u8]; 5] = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
        b"<< /Title (Notes on Middlemarch) >>",
        &arrays,
    ];
    let mut bytes = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (n, body) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend_from_slice(format!("{} 0 obj\n", n + 1).as_bytes());
        bytes.extend_from_slice(body);
        bytes.extend_from_slice(b"\nendobj\n");
    }
    let xref = bytes.len();
    bytes.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
    for at in offsets {
        bytes.extend_from_slice(format!("{at:010} 00000 n \n").as_bytes());
    }
    bytes.extend_from_slice(
        format!("trailer\n<< /Size 6 /Root 1 0 R /Info 4 0 R >>\nstartxref\n{xref}\n%%EOF\n")
            .as_bytes(),
    );
    let path = cli.root.path().join("Middlemarch_dense.pdf");
    std::fs::write(&path, bytes).unwrap();

    let added = cli.run(&["import", path.to_str().unwrap()]);
    added
        .has("added #")
        .has("Middlemarch dense")
        .lacks("Notes on Middlemarch")
        .has("its marks were not read: too complex to read");
    let id = added.book_id();
    cli.run(&["highlights", &id])
        .has("its PDF was not read: too complex to read")
        .lacks("ko import");

    let broken = cli.root.path().join("Middlemarch_broken.pdf");
    std::fs::write(&broken, b"%PDF-1.4\nnot a document\n%%EOF\n").unwrap();
    let added = cli.run(&["import", broken.to_str().unwrap(), "--new"]);
    added.has("its marks were not read: not a readable PDF");
    cli.run(&["highlights", &added.book_id()])
        .has("its PDF was not read: not a readable PDF")
        .lacks("ko import");

    let plain = cli.pdf("notes.pdf", "Middlemarch, a Study", None);
    let plain = cli
        .run(&["import", plain.to_str().unwrap(), "--new"])
        .lacks("not read")
        .book_id();
    cli.run(&["highlights", &plain]).has("ko import");
}

#[test]
fn no_control_a_file_or_the_reader_stored_reaches_the_terminal() {
    let raw = |out: &Out| format!("{}{}", out.stdout, out.stderr).contains(['\u{1b}', '\u{7}']);
    let cli = Cli::new().offline();
    let mut title = vec![0xFE, 0xFF];
    title.extend(
        "Middle\u{1b}[31mmarch\u{1b}]0;owned\u{7} a Study"
            .encode_utf16()
            .flat_map(u16::to_be_bytes),
    );
    let bytes = bookmole::pdf::SyntheticPdf {
        pages: 3,
        info: vec![("Title".into(), title)],
        ..Default::default()
    }
    .build();
    let path = cli.root.path().join("study.pdf");
    std::fs::write(&path, bytes).unwrap();
    let added = cli.run(&["import", path.to_str().unwrap()]);
    added.has("Middle[31mmarch]0;owned a Study");
    let id = added.book_id();
    for out in [
        &added,
        &cli.run(&["highlights", &id]),
        &cli.run(&["show", &id]),
    ] {
        assert!(!raw(out), "{}{}", out.stdout, out.stderr);
    }

    let note = cli.run(&["note", "Dorothea said", "--title", "Middle\u{1b}[31mmarch"]);
    note.has("Middle\\u{1b}[31mmarch");
    let missing = cli.try_run(&["show", "Middle\u{1b}]0;owned\u{7}"]);
    assert!(!missing.ok);
    missing.has("Middle\\u{1b}]0;owned\\u{7}");
    for out in [&note, &missing] {
        assert!(!raw(out), "{}{}", out.stdout, out.stderr);
    }
}

#[test]
fn a_chapter_is_said_to_be_a_part_of_a_volume_and_show_lists_both_ways() {
    let cli = Cli::new().offline();
    let add = |name: &str, title: &str| {
        let path = cli.pdf(name, title, None);
        cli.run(&["import", path.to_str().unwrap(), "--new"])
            .book_id()
    };
    let volume = add("volume.pdf", "The Cambridge Companion to George Eliot");
    let chapter = add("chapter.pdf", "George Eliot and Science");

    cli.run(&[
        "part",
        &chapter,
        "--of",
        &volume,
        "--pages",
        "98-118",
        "--position",
        "6",
    ])
    .has("is a part of")
    .lacks("no longer recorded");
    cli.run(&["show", &chapter])
        .has("part of")
        .has("The Cambridge Companion to George Eliot, 98-118, place 6");
    cli.run(&["show", &volume])
        .has("parts")
        .has("George Eliot and Science, 98-118, place 6");

    // Said again with less, what was left out is cleared, and the output says so.
    cli.run(&["part", &chapter, "--of", &volume, "--position", "6"])
        .has("its pages there (98-118) are no longer recorded")
        .lacks("its place");
    cli.run(&["show", &volume])
        .has("George Eliot and Science, place 6");
    cli.run(&["part", &chapter, "--of", &volume, "--pages", "98-118"])
        .has("its place (6) is no longer recorded");

    let ring = cli.try_run(&["part", &volume, "--of", &chapter]);
    assert!(!ring.ok);
    ring.has("a part of the other").has("--remove");
    for refused in [
        cli.try_run(&["part", &chapter, "--of", &chapter]),
        cli.try_run(&[
            "part",
            &chapter,
            "--of",
            &volume,
            "--pages",
            &"9".repeat(129),
        ]),
        cli.try_run(&["part", &chapter, "--of", &volume, "--position=-1"]),
    ] {
        assert!(!refused.ok);
        refused.has("--");
    }

    // A tie to a book in Recently deleted can be taken back, and is gone when the book returns.
    cli.run(&["rm", &volume, "--yes"]);
    let removed = cli.try_run(&["part", &chapter, "--of", &volume, "--pages", "1"]);
    assert!(!removed.ok);
    removed.has("restore");
    cli.run(&["part", &chapter, "--of", &volume, "--remove"])
        .has("no longer a part of");
    cli.run(&["restore", &volume]);
    cli.run(&["show", &volume])
        .lacks("George Eliot and Science");
    cli.run(&["part", &chapter, "--of", &volume, "--pages", "98-118"])
        .has("is a part of");

    cli.run(&["part", &chapter, "--of", &volume, "--remove"])
        .has("no longer a part of");
    cli.run(&["part", &chapter, "--of", &volume, "--remove"])
        .has("was not a part of");
    cli.run(&["show", &volume])
        .lacks("George Eliot and Science");
}

#[test]
fn a_bibliography_and_quotes_on_stdout_are_the_data_as_written_with_no_control() {
    let cli = Cli::new().offline();
    let odd = "Middle\u{1b}[31mmarch\u{7} \u{202e}a Study";
    let csv = cli.root.path().join("goodreads.csv");
    std::fs::write(
        &csv,
        format!(
            "Book Id,Title,Author,Author l-f,Additional Authors,ISBN,ISBN13,My Rating,\
             Average Rating,Publisher,Binding,Number of Pages,Year Published,\
             Original Publication Year,Date Read,Date Added,Bookshelves,\
             Bookshelves with positions,Exclusive Shelf,My Review,Spoiler,Private Notes,\
             Read Count,Owned Copies\n\
             2000000,{odd},George Eliot,\"Eliot, George\",,,,0,0,,,,1871,,,2024/01/01,,,\
             to-read,,,,0,0\n"
        ),
    )
    .unwrap();
    cli.run(&["goodreads", "import", csv.to_str().unwrap()]);
    let controls = |text: &str| text.contains(['\u{1b}', '\u{7}']);

    for (name, csl) in [("refs.bib", false), ("refs.json", true)] {
        let out = cli.data_dir().join(name);
        let mut args = vec!["bib"];
        if csl {
            args.push("--csl");
        }
        let printed = cli.run(&args).stdout.clone();
        args.extend(["--out", out.to_str().unwrap()]);
        cli.run(&args);
        let written = std::fs::read_to_string(&out).unwrap();
        assert_eq!(printed, written);
        assert!(!controls(&written), "{written:?}");
        assert!(written.contains("[31mmarch \u{202e}a Study"), "{written}");
        if csl {
            let parsed: serde_json::Value = serde_json::from_str(&written).unwrap();
            assert_eq!(parsed[0]["title"], "Middle[31mmarch \u{202e}a Study");
        }
    }

    let id = cli.run(&["list"]).book_id();
    let quotes = cli.run(&["quotes", &id]);
    assert!(!controls(&quotes.stdout), "{:?}", quotes.stdout);
    assert!(
        quotes.stdout.contains("\u{202e}a Study"),
        "{}",
        quotes.stdout
    );
}

#[test]
fn a_bibliography_and_quotes_cite_a_book_by_one_key() {
    let cli = Cli::new().offline();
    let path = cli.pdf("paper.pdf", "Provincial Life in Middlemarch", None);
    let id = cli
        .run(&["import", path.to_str().unwrap(), "--new"])
        .book_id();

    cli.run(&["citekey", &id])
        .has("has no citation key of its own")
        .has("@provincial");
    cli.run(&["bib"])
        .has("{provincial,")
        .has("title = {Provincial Life in Middlemarch}");
    cli.run(&["citekey", &id, "@Brooke1871"])
        .has("is cited as @Brooke1871");
    let refused = cli.try_run(&["citekey", &id, "not a key"]);
    assert!(!refused.ok);

    cli.run(&["bib", "@brooke1871"]).has("{Brooke1871,");
    cli.run(&["bib", "--csl"])
        .has("\"id\": \"Brooke1871\"")
        .has("\"title\": \"Provincial Life in Middlemarch\"");

    let out = cli.data_dir().join("refs.bib");
    cli.run(&["bib", "--out", out.to_str().unwrap()])
        .has("wrote 1 item");
    let written = std::fs::read_to_string(&out).unwrap();
    assert!(written.contains("{Brooke1871,"), "{written}");
    let again = cli.try_run(&["bib", "--out", out.to_str().unwrap()]);
    assert!(!again.ok);
    again.has("--force");
    cli.run(&["bib", "--out", out.to_str().unwrap(), "--force"]);

    let cited = cli.data_dir().join("cited.bib");
    cli.run(&["quotes", &id, "--bib", cited.to_str().unwrap()])
        .has("# Provincial Life in Middlemarch")
        .has("[@Brooke1871]");
    assert!(
        std::fs::read_to_string(&cited)
            .unwrap()
            .contains("{Brooke1871,")
    );
    let into_dir = cli.try_run(&["bib", "--out", cli.data_dir().to_str().unwrap()]);
    assert!(!into_dir.ok);
    into_dir.has("is a directory");
    let leftovers: Vec<_> = std::fs::read_dir(cli.data_dir())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".bookmole-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    #[cfg(unix)]
    {
        let kept = cli.data_dir().join("kept.txt");
        std::fs::write(&kept, "Dorothea's notes").unwrap();
        let link = cli.data_dir().join("linked.bib");
        std::os::unix::fs::symlink(&kept, &link).unwrap();
        let refused = cli.try_run(&["bib", "--out", link.to_str().unwrap()]);
        assert!(!refused.ok);
        refused.has("--force");
        cli.run(&["bib", "--out", link.to_str().unwrap(), "--force"]);
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), "Dorothea's notes");
        assert!(!link.symlink_metadata().unwrap().is_symlink());
    }

    cli.run(&["rm", &id, "--yes"]);
    let gone = cli.try_run(&["bib"]);
    assert!(!gone.ok);
    gone.has("every book is in Recently deleted")
        .has(&format!("bookmole restore {id}"))
        .lacks("the library is empty");
    let named = cli.try_run(&["bib", &id]);
    assert!(!named.ok);
    named.has("bookmole removed");
}

#[test]
fn a_file_whose_lookup_cannot_be_made_waits_and_identify_says_so() {
    let cli = Cli::new().offline();
    let path = cli.pdf(
        "paper.pdf",
        "Provincial Life in Middlemarch",
        Some("10.5555/middlemarch.1"),
    );
    let added = cli.run(&["import", path.to_str().unwrap()]);
    added
        .has("added #")
        .has("not looked up yet: doi 10.5555/middlemarch.1")
        .lacks("not identified");
    let id = added.book_id();

    cli.run(&["identify"]).has("nothing newly identified");
    cli.run(&["identify", &id])
        .has("not looked up yet: doi 10.5555/middlemarch.1");
    for flag in ["--dismiss", "--accept"] {
        let missing = cli.try_run(&["identify", flag, "99"]);
        assert!(!missing.ok, "{flag}");
        missing.has("no record offered as 99");
    }

    let shown = cli.run(&["show", &id]);
    shown.has("Provincial Life in Middlemarch").lacks("10.5555");
}

#[test]
fn add_names_what_it_cannot_read_and_show_prints_an_items_identifiers() {
    let cli = Cli::new().offline();
    let refused = cli.try_run(&["add", "Middlemarch"]);
    assert!(!refused.ok);
    refused.has("is not an ISBN, a DOI or an arXiv id");

    let pending = cli.try_run(&["add", "doi:10.5555/middlemarch.1"]);
    assert!(!pending.ok, "no provider can answer");
    pending
        .has("no provider that knows doi 10.5555/middlemarch.1 is turned on")
        .lacks("no record found");

    let doi = cli.try_run(&["add", "10.5555/x:0306406152"]);
    assert!(!doi.ok);
    doi.has("doi 10.5555/x:0306406152").lacks("ISBN");

    let bad = cli.try_run(&["add", "9780306406158"]);
    assert!(!bad.ok);
    bad.has("invalid ISBN").lacks("is not an ISBN");

    let isbn = cli.try_run(&["add", "978-0-14-143954-9"]);
    assert!(!isbn.ok, "no provider can answer");
    isbn.has("no edition found for ISBN 978-0-14-143954-9");

    let path = cli.pdf("notes.pdf", "Notes on Middlemarch", None);
    let id = cli.run(&["import", path.to_str().unwrap()]).book_id();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let engine = bookmole::Engine::open(bookmole::EngineConfig::rooted_at(cli.data_dir()))
            .await
            .unwrap();
        let id: i64 = id.parse().unwrap();
        engine
            .link_item_identifier(id, "arxiv", "2401.00001")
            .await
            .unwrap();
        engine
            .set_item_field(id, "container-title", "Journal of Provincial Studies")
            .await
            .unwrap();
    });
    cli.run(&["show", &id])
        .has("arxiv")
        .has("2401.00001")
        .has("container-title")
        .has("Journal of Provincial Studies");
}

/// Zotero as its local API answers: a work only near a book here, with an annotation under its
/// attachment, and an article.
const ZOTERO_ITEMS: &str = r##"[
  {"key": "BOOKKEY4", "version": 7, "data": {"key": "BOOKKEY4", "version": 7, "itemType": "book",
    "title": "Middlemarch", "creators": [{"creatorType": "author", "firstName": "George", "lastName": "Eliot"}]}},
  {"key": "PDFATTA3", "version": 8, "data": {"key": "PDFATTA3", "version": 8, "itemType": "attachment",
    "parentItem": "BOOKKEY4", "contentType": "application/pdf"}},
  {"key": "ANNOTAT1", "version": 9, "data": {"key": "ANNOTAT1", "version": 9, "itemType": "annotation",
    "parentItem": "PDFATTA3", "annotationType": "highlight",
    "annotationText": "We are all of us born in moral stupidity", "annotationColor": "#ffd400",
    "annotationPosition": "{\"pageIndex\":0,\"rects\":[[72,700,300,712]]}"}},
  {"key": "ARTICLE2", "version": 10, "data": {"key": "ARTICLE2", "version": 10, "itemType": "journalArticle",
    "title": "Sketches of Rome for a Gentleman's Journal", "DOI": "10.5555/own.1",
    "creators": [{"creatorType": "author", "firstName": "Will", "lastName": "Ladislaw"}]}}
]"##;

#[test]
fn zotero_read_makes_books_names_what_it_left_and_link_places_it() {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let cli = Cli::new().offline();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let near = rt.block_on(async {
        let engine = bookmole::Engine::open(bookmole::EngineConfig::rooted_at(cli.data_dir()))
            .await
            .unwrap();
        engine
            .save_book(&bookmole::Book {
                title: Some("Middlemarch: A Study of Provincial Life".into()),
                authors: vec!["Eliot, George".into()],
                ..Default::default()
            })
            .await
            .unwrap()
            .id
            .unwrap()
    });
    let server = rt.block_on(async {
        let server = MockServer::start().await;
        let answer = |body: &str| {
            ResponseTemplate::new(200)
                .insert_header("Last-Modified-Version", "40")
                .insert_header("Total-Results", "4")
                .set_body_string(body)
        };
        Mock::given(method("GET"))
            .and(path("/api/users/0/items/trash"))
            .respond_with(answer("{}"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/users/0/items"))
            .and(query_param("format", "versions"))
            .respond_with(answer(
                r#"{"BOOKKEY4": 7, "PDFATTA3": 8, "ANNOTAT1": 9, "ARTICLE2": 10}"#,
            ))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/users/0/items"))
            .respond_with(move |request: &wiremock::Request| {
                let first = request
                    .url
                    .query_pairs()
                    .all(|(k, v)| k != "start" || v == "0");
                answer(if first { ZOTERO_ITEMS } else { "[]" })
            })
            .mount(&server)
            .await;
        server
    });
    let base = format!("{}/api", server.uri());

    cli.run(&["zotero", "read", "--base", &base])
        .has("new      #")
        .has("Sketches of Rome for a Gentleman's Journal")
        .has("undecided BOOKKEY4 Middlemarch")
        .has(&format!(
            "maybe #{near}: Middlemarch: A Study of Provincial Life"
        ))
        .has("bookmole zotero link BOOKKEY4 <book>")
        .has("1 annotation waits");
    cli.run(&["zotero", "link", "BOOKKEY4", &near.to_string()])
        .has(&format!("placed   #{near} Middlemarch (as you said)"))
        .has("1 highlight added");

    let refusing = rt.block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        server
    });
    let out = cli.try_run(&[
        "zotero",
        "read",
        "--base",
        &format!("{}/api", refusing.uri()),
    ]);
    assert!(!out.ok);
    out.has("allow other applications");
    let out = cli.try_run(&["zotero", "read", "--base", "http://127.0.0.1:9/api"]);
    assert!(!out.ok);
    out.has("Zotero did not answer");
}

const ZOTERO_DUPLICATES: &str = r##"[
  {"key": "WORKAAA1", "version": 1, "data": {"key": "WORKAAA1", "version": 1, "itemType": "journalArticle",
    "title": "Provincial Life in Middlemarch", "DOI": "10.5555/own.1",
    "creators": [{"creatorType": "author", "firstName": "Dorothea", "lastName": "Brooke"}]}},
  {"key": "PDFAAAA1", "version": 1, "data": {"key": "PDFAAAA1", "version": 1, "itemType": "attachment",
    "parentItem": "WORKAAA1", "contentType": "application/pdf"}},
  {"key": "ANNA0001", "version": 1, "data": {"key": "ANNA0001", "version": 1, "itemType": "annotation",
    "parentItem": "PDFAAAA1", "annotationType": "highlight", "annotationText": "first passage",
    "annotationPosition": "{\"pageIndex\":1,\"rects\":[[72,700,300,712]]}"}},
  {"key": "WORKBBB2", "version": 1, "data": {"key": "WORKBBB2", "version": 1, "itemType": "journalArticle",
    "title": "Provincial Life in Middlemarch", "DOI": "10.5555/own.1",
    "creators": [{"creatorType": "author", "firstName": "Dorothea", "lastName": "Brooke"}]}},
  {"key": "PDFBBBB2", "version": 1, "data": {"key": "PDFBBBB2", "version": 1, "itemType": "attachment",
    "parentItem": "WORKBBB2", "contentType": "application/pdf"}},
  {"key": "ANNB0001", "version": 1, "data": {"key": "ANNB0001", "version": 1, "itemType": "annotation",
    "parentItem": "PDFBBBB2", "annotationType": "highlight", "annotationText": "B one",
    "annotationPosition": "{\"pageIndex\":1,\"rects\":[[72,700,300,712]]}"}}
]"##;

/// Two works of one paper naming one DOI: the second's book joins the first's as it is made, so
/// the read says one book made and the second placed on it, never a book that is not there; a
/// count of one is said as one.
#[test]
fn zotero_read_says_a_work_joined_at_once_is_on_the_book_it_joined() {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let cli = Cli::new().offline();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(async {
        let server = MockServer::start().await;
        let answer = |body: &str| {
            ResponseTemplate::new(200)
                .insert_header("Last-Modified-Version", "1")
                .insert_header("Total-Results", "6")
                .set_body_string(body)
        };
        Mock::given(method("GET"))
            .and(path("/api/users/0/items/trash"))
            .respond_with(answer("{}"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/users/0/items"))
            .and(query_param("format", "versions"))
            .respond_with(answer(
                r#"{"WORKAAA1": 1, "PDFAAAA1": 1, "ANNA0001": 1, "WORKBBB2": 1, "PDFBBBB2": 1, "ANNB0001": 1}"#,
            ))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/users/0/items"))
            .respond_with(move |request: &wiremock::Request| {
                let first = request
                    .url
                    .query_pairs()
                    .all(|(k, v)| k != "start" || v == "0");
                answer(if first { ZOTERO_DUPLICATES } else { "[]" })
            })
            .mount(&server)
            .await;
        server
    });
    let base = format!("{}/api", server.uri());
    let out = cli.run(&["zotero", "read", "--base", &base]);
    out.has("new      #1 Provincial Life in Middlemarch")
        .has("placed   #1 Provincial Life in Middlemarch (the book holding its DOI or arXiv id)")
        .lacks("new      #2")
        .has("6 items read from Zotero; 1 book made, 1 placed on a book you had")
        .has("2 highlights added")
        .lacks("wait");
    cli.run(&["zotero", "read", "--base", &base])
        .has("0 items read from Zotero; 0 books made, 0 placed on books you had")
        .lacks("wait");
}

/// A Zotero listing nothing is said, with nothing taken as deleted; a read Zotero stops part way
/// says what stopped it and fails.
#[test]
fn zotero_read_says_when_zotero_listed_nothing_or_the_read_stopped() {
    use wiremock::matchers::{method, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let cli = Cli::new().offline();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (empty, busy) = rt.block_on(async {
        let empty = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("format", "versions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("Total-Results", "0")
                    .set_body_string("{}"),
            )
            .with_priority(1)
            .mount(&empty)
            .await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("Total-Results", "0")
                    .set_body_string("[]"),
            )
            .mount(&empty)
            .await;
        let busy = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("format", "versions"))
            .respond_with(ResponseTemplate::new(503).set_body_string("database is locked"))
            .with_priority(1)
            .mount(&busy)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("[]"))
            .mount(&busy)
            .await;
        (empty, busy)
    });
    let out = cli.run(&["zotero", "read", "--base", &format!("{}/api", empty.uri())]);
    out.has("Zotero listed no items").lacks("removed");
    let out = cli.try_run(&["zotero", "read", "--base", &format!("{}/api", busy.uri())]);
    assert!(!out.ok);
    out.has("stopped part way").has("503");
}

#[test]
fn a_highlight_a_newer_build_wrote_is_listed_and_found() {
    let cli = Cli::new();
    let data = cli.data_dir();
    std::fs::create_dir_all(&data).unwrap();
    let book = tokio::runtime::Runtime::new().unwrap().block_on(async {
        let engine = bookmole::Engine::open(bookmole::EngineConfig::rooted_at(data))
            .await
            .unwrap();
        let book = engine
            .save_book(&bookmole::Book {
                title: Some("Middlemarch".into()),
                ..Default::default()
            })
            .await
            .unwrap()
            .id
            .unwrap();
        engine
            .storage()
            .write_as_newer_build(&format!(
                "INSERT INTO highlights
                    (book_id, text, page, pos0, source, identity_hash, created_at, origin, pos_kind)
                 VALUES ({book}, 'a meaning which is not a meaning', 3, 'q1:0.5', 'scanned_margin',
                         'newer-1', 1, 'scanned_margin', 'pdf_quad')"
            ))
            .await
            .unwrap();
        book
    });
    let book = book.to_string();
    cli.run(&["highlights", &book])
        .has("a meaning which is not a meaning");
    cli.run(&["find", "meaning", "--highlights"])
        .has("which is not a >>meaning<<");
    cli.run(&["show", &book]);
}

#[test]
fn a_note_of_a_kind_a_newer_build_wrote_is_listed_with_its_word() {
    let cli = Cli::new();
    let data = cli.data_dir();
    std::fs::create_dir_all(&data).unwrap();
    let note = tokio::runtime::Runtime::new().unwrap().block_on(async {
        let engine = bookmole::Engine::open(bookmole::EngineConfig::rooted_at(data))
            .await
            .unwrap();
        let note = engine
            .create_note(bookmole::NewNoteInput {
                title: Some("Dorothea's error".into()),
                body: "She took him for a Locke.".into(),
                ..Default::default()
            })
            .await
            .unwrap()
            .id;
        engine
            .storage()
            .write_as_newer_build(&format!(
                "UPDATE notes SET kind = 'thesis' WHERE id = {note}"
            ))
            .await
            .unwrap();
        note
    });
    cli.run(&["notes"]).has("Dorothea's error [thesis]");
    cli.run(&["links", &note.to_string()])
        .has("Dorothea's error");
    cli.run(&["find", "Locke", "--notes"]).has("Locke");
}

#[test]
fn a_note_takes_a_kind_when_written_and_another_kind_later() {
    let cli = Cli::new();
    let data = cli.data_dir();
    std::fs::create_dir_all(&data).unwrap();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let engine = bookmole::Engine::open(bookmole::EngineConfig::rooted_at(data))
            .await
            .unwrap();
        engine
            .save_book(&bookmole::Book {
                title: Some("Middlemarch".into()),
                ..Default::default()
            })
            .await
            .unwrap();
    });

    cli.run(&[
        "note",
        "Why does she marry him?",
        "--kind",
        "question",
        "--title",
        "Why Casaubon",
    ]);
    cli.run(&["notes"]).has("Why Casaubon [question]");

    let loose = cli.try_run(&["note", "Of the book as a whole.", "--kind", "literature"]);
    assert!(
        !loose.ok,
        "a literature note with no book must not be saved"
    );
    loose.has("--kind literature --book <book>");

    cli.run(&[
        "note",
        "Read as a study of vocation.",
        "--kind",
        "literature",
        "--book",
        "Middlemarch",
        "--title",
        "Middlemarch as a source",
    ]);
    let second = cli.try_run(&[
        "note",
        "Another source note.",
        "--kind",
        "literature",
        "--book",
        "Middlemarch",
    ]);
    assert!(
        !second.ok,
        "a second literature note for one item must be refused"
    );
    second
        .has("already has a literature note")
        .has("Middlemarch as a source");

    cli.run(&["note", "kind", "Why Casaubon", "claim"])
        .has("is now a claim (was a question)");
    cli.run(&["note", "kind", "Why Casaubon", "claim"])
        .has("is already a claim");
    cli.run(&["notes"])
        .has("Why Casaubon [claim]")
        .has("Middlemarch as a source [literature]");
    let refused = cli.try_run(&["note", "kind", "Why Casaubon", "literature"]);
    assert!(!refused.ok);
    refused.has("a literature note belongs to an item");
    let unknown = cli.try_run(&["note", "kind", "Why Casaubon", "thesis"]);
    assert!(!unknown.ok);
    unknown.has("thesis");
}

#[test]
fn a_query_runs_from_the_command_line_and_points_at_its_mistakes() {
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Gen-Summary.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);

    cli.run(&["query", "--passages", "passage"]).has("passage");
    cli.run(&["query", "-has:cover"]).has("#");

    let json = cli.run(&["query", "--passages", "item:()", "--limit", "1", "--json"]);
    assert!(
        json.stdout.starts_with("{\"canonical\":\"item:()\""),
        "{}",
        json.stdout
    );
    assert!(
        json.stdout.contains("\"scope\":\"passages\""),
        "{}",
        json.stdout
    );

    cli.run(&["query", "--notes", "kind:question"])
        .has("nothing among notes matches `kind:question`");

    let wrong = cli.try_run(&["query", "grief shelf:read"]);
    assert!(!wrong.ok);
    assert!(wrong.stdout.is_empty(), "{}", wrong.stdout);
    wrong
        .has("there is no field `shelf`")
        .has("  grief shelf:read\n        ^^^^^");

    let inverted = cli.try_run(&["query", "year:1880..1850"]);
    assert!(!inverted.ok);
    inverted
        .has("the range given for `year` ends before it starts")
        .has("  year:1880..1850\n       ^^^^^^^^^^");
    let later = cli.try_run(&["query", "added:2999..7d"]);
    assert!(!later.ok);
    later.has("  added:2999..7d\n        ^^^^^^^^");
}

/// Ctrl-C while following prints the cursor to carry on from, after what was printed.
#[cfg(unix)]
#[test]
fn an_interrupted_follow_says_where_to_carry_on() {
    use std::io::{BufRead as _, BufReader, Read as _};
    let cli = Cli::new();
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Gen-Summary.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);
    let mut child = cli
        .command()
        .args(["--data-dir", cli.data_dir().to_str().unwrap()])
        .args(["events", "--follow"])
        .current_dir(cli.data_dir())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("the binary runs");
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    while !line.starts_with("next:") {
        line.clear();
        assert!(
            stderr.read_line(&mut line).unwrap() > 0,
            "ended before a page"
        );
    }
    let next = line
        .split("--after ")
        .nth(1)
        .and_then(|rest| rest.split('`').next())
        .unwrap()
        .to_owned();
    sandbox::interrupt(&child);
    let mut rest = String::new();
    stderr.read_to_string(&mut rest).unwrap();
    assert!(child.wait().unwrap().success(), "{rest}");
    assert!(
        rest.contains(&format!(
            "stopped — `bookmole events --after {next} --follow`"
        )),
        "{rest}"
    );
}

#[test]
fn events_print_what_changed_and_the_cursor_carries_on_from_there() {
    let cli = Cli::new();
    cli.run(&["events"])
        .has("no events yet")
        .has("bookmole events --follow");
    let device = cli.root.path().join("device");
    let sidecar = place(&device, "Gen-Summary.sdr");
    cli.run(&["ko", "pull", sidecar.to_str().unwrap()]);

    let all = cli.run(&["events"]);
    assert!(all.stdout.contains("item added"), "{}", all.stdout);
    assert!(all.stdout.contains("passage added"), "{}", all.stdout);
    assert!(!all.stderr.contains("item added"), "data goes to stdout");
    let next = all
        .stderr
        .split("bookmole events --after ")
        .nth(1)
        .and_then(|rest| rest.split('`').next())
        .unwrap_or_else(|| panic!("no next cursor:\n{}", all.stderr))
        .to_owned();
    cli.run(&["events", "--after", &next])
        .has("nothing new")
        .has(&format!("bookmole events --after {next} --follow"));

    let json = cli.run(&["events", "--json", "--limit", "1"]);
    let page: serde_json::Value = serde_json::from_str(json.stdout.trim()).unwrap();
    assert_eq!(page["events"].as_array().unwrap().len(), 1);
    assert_eq!(page["events"][0]["kind"], "item_added");
    assert!(
        json.stderr.contains("bookmole events --after"),
        "{}",
        json.stderr
    );

    let (epoch, _) = next.split_once('.').unwrap();
    let expired = cli.try_run(&["events", "--after", &format!("{epoch}.99999999")]);
    assert!(!expired.ok);
    expired.has("no longer kept").has("bookmole events --after");
    let bad = cli.try_run(&["events", "--limit", "0"]);
    assert!(!bad.ok);
    bad.has("--limit takes 1 to 1000");
}
