//! PDFs are read in a helper: a child process of this same program, started with
//! [`HELPER_ARG`], which bounds itself before it reads anything. A file that would make the
//! reading take too much memory or time ends the helper, not the program, and is refused: as too
//! large to read on this device where the helper ran out of memory, as too complex to read
//! otherwise. The file is still added to the library, as any unreadable one is. One helper reads
//! file after file until a file ends it or it has been idle for [`IDLE_EXIT`], so an import of
//! many papers starts it once.
//!
//! Every program that links the engine calls [`run_helper_if_asked`] first thing in `main`.
//! Started as a helper, the call serves and never returns; otherwise it returns, and the program
//! reads PDFs in helpers from then on. A helper that does not start, or does not answer as one
//! within [`START_TIMEOUT`], leaves the file unread, with a diagnostic that says so, and the next
//! read starts another: a file is never read in the program instead.
//!
//! What bounds a helper ([`Limits::default`]):
//! - Heap, on every platform: the helper counts the bytes it asks for and ends itself past
//!   [`heap_limit`], a quarter of the machine's memory between [`HEAP_FLOOR`] and
//!   [`HEAP_CEILING`] (the floor where the machine's memory is not known, as on Windows). macOS
//!   enforces no address-space limit, so there this is the memory bound.
//! - Address space, Linux: `RLIMIT_AS` at one and a half times the heap cap, room for the
//!   program's own mappings and the allocator's slack: a firm bound under the count.
//! - CPU time, Linux and macOS: `RLIMIT_CPU`, raised before each file to what the files before it
//!   used and [`FILE_TIMEOUT`] more.
//! - Wall-clock time, everywhere: this process kills a helper that has not answered within
//!   [`FILE_TIMEOUT`], and the helper ends itself [`GRACE`] after that, should this process be
//!   gone.
//! - Windows has the heap count and both clocks; no system memory limit (Job Object) yet.
//!
//! A helper starts with none of the program's environment (on Windows, only `SystemRoot`), in the
//! system's temporary folder, and is sent every path made absolute. These are limits, not a
//! sandbox: a helper may still do whatever its user may.
//!
//! A file a helper stopped on is refused at once while it is unchanged, for [`REFUSAL_MEMORY`],
//! so the other reads an import makes of it do not wait on a helper each. Whether a file can be
//! read at all ([`crate::preview::pdf_refusal`]), which a reader waits on, is asked of a helper of
//! its own, so an import cannot hold it up: two helpers at most.
//!
//! PDFs are read in this process only where a program cannot start another (iOS and its siblings,
//! Android, chosen at compile time) and in a program that never called [`run_helper_if_asked`],
//! which says so once in the log. There only the reading's own caps bound it: the file's size
//! ([`FILE_LIMIT`]), and a walk of the page tree that trusts no page count a file states and
//! follows no chain of parents deeper than a page tree.

mod alloc;
mod child;
mod wire;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
use std::time::{Duration, Instant, SystemTime};

use crate::diagnostic::{Diagnostic, DiagnosticKind, ErrorClass};
use crate::error::{EngineError, Result};
use crate::pdf::{PdfEvidence, PdfInfo};
use crate::preview::PdfScan;
use wire::{Answer, Body, Read, Request, Setup, WirePath};

/// Whether this build starts helpers.
const SPAWNS: bool = cfg!(not(any(
    target_os = "ios",
    target_os = "tvos",
    target_os = "watchos",
    target_os = "visionos",
    target_os = "android"
)));

/// The only argument of a program started as a helper.
pub const HELPER_ARG: &str = "--bookmole-pdf-helper";
/// Changes whenever the lines between a program and its helper change.
const PROTOCOL: u32 = 1;

/// Least heap a helper is allowed: its cap where the machine's memory is not known.
pub const HEAP_FLOOR: u64 = 1 << 30;
/// Most heap a helper is allowed, however much memory the machine has.
pub const HEAP_CEILING: u64 = 4 << 30;
/// Largest PDF read, in a helper or not.
pub const FILE_LIMIT: u64 = 256 << 20;
/// Longest one file is read for.
pub const FILE_TIMEOUT: Duration = Duration::from_secs(30);
/// How much longer than [`FILE_TIMEOUT`] a helper gives a file before it ends itself.
pub const GRACE: Duration = Duration::from_secs(5);
/// How long a helper has to say it is one, and to take a request.
pub const START_TIMEOUT: Duration = Duration::from_secs(10);
/// A helper waiting this long for a request ends.
pub const IDLE_EXIT: Duration = Duration::from_secs(30);
/// Longest answer read from a helper.
pub const MAX_ANSWER_BYTES: usize = 64 << 20;
/// Most values an answer may hold, counted before it is parsed: held, an answer of many small
/// values takes far more memory than its bytes.
pub const MAX_ANSWER_VALUES: usize = 1 << 20;
/// Longest line a helper reads from the program.
const MAX_REQUEST_BYTES: usize = 64 << 10;
/// How long a file a helper stopped on is refused at once, while it is unchanged.
pub const REFUSAL_MEMORY: Duration = Duration::from_secs(600);
/// Most files a program remembers a helper stopping on.
const REMEMBERED: usize = 64;

/// A helper's exit code: it held more than its heap cap.
pub const EXIT_HEAP: i32 = 70;
/// A helper's exit code: the system refused it memory (its address-space limit).
pub const EXIT_SYSTEM_MEMORY: i32 = 71;
/// A helper's exit code: one file took past its deadline.
pub const EXIT_DEADLINE: i32 = 72;
/// A helper's exit code: the program sent what it cannot read.
pub const EXIT_GARBLED: i32 = 73;

const TOO_COMPLEX: &str = "too complex to read";
const TOO_LARGE: &str = "too large to read on this device";
const NOT_STARTED: &str = "not read: the PDF reader did not start";

/// Set by [`run_helper_if_asked`]: this program answers as a helper when started as one.
static ARMED: AtomicBool = AtomicBool::new(false);

/// The heap cap a helper is given on this machine: [`heap_limit_for`] its memory.
pub fn heap_limit() -> u64 {
    heap_limit_for(alloc::physical_memory())
}

/// A quarter of `memory`, between [`HEAP_FLOOR`] and [`HEAP_CEILING`]; the floor where it is
/// not known.
pub fn heap_limit_for(memory: Option<u64>) -> u64 {
    memory.map_or(HEAP_FLOOR, |m| (m / 4).clamp(HEAP_FLOOR, HEAP_CEILING))
}

/// Called first thing in `main` by every program that links the engine. Started as a helper
/// (with [`HELPER_ARG`] as its only argument), the program reads PDFs for the one that started it
/// and exits, never returning from here. Otherwise this returns at once, and the program reads
/// PDFs in helpers from then on. Where a program cannot start another, it does nothing.
pub fn run_helper_if_asked() {
    if !SPAWNS {
        return;
    }
    let mut args = std::env::args_os();
    if args.len() == 2 && args.nth(1).is_some_and(|a| a == HELPER_ARG) {
        std::process::exit(child::serve());
    }
    ARMED.store(true, Relaxed);
}

fn handshake() -> String {
    format!(
        "bookmole-pdf-helper {PROTOCOL} {}",
        env!("CARGO_PKG_VERSION")
    )
}

/// What bounds a helper, and how long the program waits on one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Most heap the helper holds at once; past it, it ends with [`EXIT_HEAP`].
    pub heap_bytes: Option<u64>,
    /// Linux: the helper's address space; past it, it ends with [`EXIT_SYSTEM_MEMORY`].
    pub address_space_bytes: Option<u64>,
    /// Unix: CPU seconds one file may take; past them the system ends the helper (`SIGXCPU`).
    pub cpu_seconds: Option<u64>,
    /// How long the helper gives one file before it ends with [`EXIT_DEADLINE`].
    pub helper_deadline: Option<Duration>,
    /// How long the program waits for one file before it kills the helper.
    pub file_timeout: Duration,
    /// How long the program waits for a helper to say it is one, and to take a request.
    pub start_timeout: Duration,
    /// How long a helper waits for a request before it ends.
    pub idle_exit: Duration,
    /// Longest answer read; a longer one is a refusal.
    pub max_answer_bytes: usize,
    /// Most values an answer holds; one holding more is a refusal.
    pub max_answer_values: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        let heap = heap_limit();
        Limits {
            heap_bytes: Some(heap),
            address_space_bytes: Some(heap / 2 * 3),
            cpu_seconds: Some((FILE_TIMEOUT + GRACE).as_secs()),
            helper_deadline: Some(FILE_TIMEOUT + GRACE),
            file_timeout: FILE_TIMEOUT,
            start_timeout: START_TIMEOUT,
            idle_exit: IDLE_EXIT,
            max_answer_bytes: MAX_ANSWER_BYTES,
            max_answer_values: MAX_ANSWER_VALUES,
        }
    }
}

impl Limits {
    fn setup(&self) -> Setup {
        let ms = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        Setup {
            heap_bytes: self.heap_bytes,
            address_space_bytes: self.address_space_bytes,
            cpu_seconds: self.cpu_seconds,
            deadline_ms: self.helper_deadline.map(ms),
            idle_ms: ms(self.idle_exit),
        }
    }
}

/// Where one file was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// In a helper, which answered.
    Helper,
    /// In a helper, which stopped on it, now or within [`REFUSAL_MEMORY`] while the file is
    /// unchanged: the file is refused.
    Refused(Stop),
    /// Nowhere: no helper started, or none answered as one.
    Unread,
    /// In this process.
    Here,
}

/// How a helper stopped on a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// It exited with this code: one of the `EXIT_` codes where a limit of its own ended it.
    Exited(i32),
    /// Unix: a signal ended it, `SIGXCPU` for its CPU limit and `SIGABRT` for a stack overflow.
    Signal(i32),
    /// It ended without saying how.
    Ended,
    /// It took longer than [`Limits::file_timeout`] and was killed.
    TimedOut,
    /// It answered with what is not an answer to the request.
    Garbled,
    /// Its answer was longer than [`Limits::max_answer_bytes`], or held more values than
    /// [`Limits::max_answer_values`].
    TooLong,
}

impl Stop {
    fn of(status: Option<ExitStatus>) -> Stop {
        let Some(status) = status else {
            return Stop::Ended;
        };
        #[cfg(unix)]
        if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
            return Stop::Signal(signal);
        }
        status.code().map_or(Stop::Ended, Stop::Exited)
    }
}

/// What a reader is told of a file that was not read: by its helper's stop, or no helper.
fn unread(route: Route) -> &'static str {
    match route {
        Route::Refused(Stop::Exited(EXIT_HEAP | EXIT_SYSTEM_MEMORY)) => TOO_LARGE,
        Route::Refused(_) => TOO_COMPLEX,
        Route::Unread | Route::Helper | Route::Here => NOT_STARTED,
    }
}

fn unread_diagnostic(path: &Path, route: Route) -> Diagnostic {
    Diagnostic::pdf_unreadable(path.to_path_buf(), ErrorClass::Other, unread(route))
}

/// Why a PDF's text was not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfUnread {
    /// Reading it takes more memory than this device gives a reading, or the file is larger than
    /// [`FILE_LIMIT`].
    TooLarge,
    /// Reading it took too long, or stopped the reader some other way.
    TooComplex,
    Encrypted,
    /// It is damaged, or not a PDF.
    Unreadable,
    /// The PDF reader did not start. The next read starts it again.
    ReaderNotStarted,
}

impl PdfUnread {
    /// Why a reading that ended in `d` read nothing.
    pub(crate) fn of(d: &Diagnostic) -> PdfUnread {
        if matches!(d.kind, DiagnosticKind::PdfEncrypted { .. }) {
            return PdfUnread::Encrypted;
        }
        match d.detail.as_str() {
            TOO_LARGE | crate::preview::FILE_TOO_LARGE => PdfUnread::TooLarge,
            TOO_COMPLEX => PdfUnread::TooComplex,
            NOT_STARTED => PdfUnread::ReaderNotStarted,
            _ => PdfUnread::Unreadable,
        }
    }
}

/// [`crate::pdf::pdf_info`], read in a helper.
pub(crate) fn info(path: &Path) -> Result<PdfInfo> {
    global().batch.info(path).0
}

/// [`crate::pdf::pdf_evidence`], read in a helper.
pub(crate) fn evidence(path: &Path) -> std::result::Result<PdfEvidence, Diagnostic> {
    global().batch.evidence(path).0
}

/// [`crate::preview::scan_pdf_annotations`], read in a helper.
pub(crate) fn marks(path: &Path) -> std::result::Result<PdfScan, Diagnostic> {
    global().batch.marks(path).0
}

/// [`crate::preview::pdf_refusal`], read in the helper kept for what a reader waits on.
pub(crate) fn refusal(path: &Path) -> Option<Diagnostic> {
    global().interactive.refusal(path).0
}

/// A program's two helpers: one for imports and one for what a reader waits on, which knows the
/// files the other stopped on.
struct Helpers {
    batch: Helper,
    interactive: Helper,
}

impl Helpers {
    fn new(launch: Launch, limits: Limits, armed: fn() -> bool) -> Helpers {
        let shared = Arc::new(Mutex::new(Shared::default()));
        Helpers {
            batch: Helper::new(Arc::clone(&launch), limits, armed, Arc::clone(&shared)),
            interactive: Helper::new(launch, limits, armed, shared),
        }
    }
}

fn global() -> &'static Helpers {
    static GLOBAL: OnceLock<Helpers> = OnceLock::new();
    GLOBAL.get_or_init(|| {
        Helpers::new(Arc::new(this_program), Limits::default(), || {
            ARMED.load(Relaxed)
        })
    })
}

/// This program, as the file it was started from: on Linux the very file, even where an update
/// has since replaced it at its path.
fn this_program() -> Option<Command> {
    #[cfg(target_os = "linux")]
    if Path::new("/proc/self/exe").exists() {
        use std::os::unix::process::CommandExt;
        let mut command = Command::new("/proc/self/exe");
        if let Some(name) = std::env::args_os().next() {
            command.arg0(name);
        }
        return Some(command);
    }
    std::env::current_exe().ok().map(Command::new)
}

/// Where a helper works: the system's temporary folder, or the root where that is missing. Nothing
/// is written there, so it needs no folder of its own.
#[allow(clippy::disallowed_methods)]
fn working_folder() -> PathBuf {
    let temp = std::env::temp_dir();
    if temp.is_dir() {
        temp
    } else {
        PathBuf::from("/")
    }
}

type Launch = Arc<dyn Fn() -> Option<Command> + Send + Sync>;

pub(crate) struct Helper {
    launch: Launch,
    limits: Limits,
    armed: fn() -> bool,
    shared: Arc<Mutex<Shared>>,
    state: Mutex<State>,
    pid: AtomicU32,
}

#[derive(Default)]
struct State {
    running: Option<Running>,
    last_id: u64,
}

/// What a program's helpers share.
#[derive(Default)]
struct Shared {
    /// Files a helper stopped on, oldest first.
    refused: Vec<Remembered>,
    said_unarmed: bool,
}

struct Remembered {
    file: FileKey,
    at: Instant,
    stop: Stop,
}

/// A file as it was read: at another length or time of change it is another file.
#[derive(PartialEq, Eq)]
struct FileKey {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
}

impl FileKey {
    fn of(path: &Path) -> Option<FileKey> {
        let meta = std::fs::metadata(path).ok()?;
        Some(FileKey {
            path: path.to_path_buf(),
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }
}

impl Shared {
    fn refused(&mut self, file: &FileKey) -> Option<Stop> {
        self.refused.retain(|r| r.at.elapsed() < REFUSAL_MEMORY);
        self.refused
            .iter()
            .find(|r| r.file == *file)
            .map(|r| r.stop)
    }

    fn remember(&mut self, file: FileKey, stop: Stop) {
        self.refused.retain(|r| r.file != file);
        if self.refused.len() >= REMEMBERED {
            self.refused.remove(0);
        }
        self.refused.push(Remembered {
            file,
            at: Instant::now(),
            stop,
        });
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

enum Asked<T> {
    Answered(T),
    /// The helper did not take the request: it had ended, or is no helper.
    NotTaken,
    /// The helper took the request and stopped on it.
    Stopped(Stop),
}

impl Helper {
    fn new(
        launch: Launch,
        limits: Limits,
        armed: fn() -> bool,
        shared: Arc<Mutex<Shared>>,
    ) -> Self {
        Helper {
            launch,
            limits,
            armed,
            shared,
            state: Mutex::new(State::default()),
            pid: AtomicU32::new(0),
        }
    }

    fn info(&self, path: &Path) -> (Result<PdfInfo>, Route) {
        let (read, route) = self.read(path, Read::Info, |b| match b {
            Body::Info(r) => Some(r.map(Into::into)),
            _ => None,
        });
        let read = match read {
            Some(r) => r,
            None if route == Route::Here => crate::pdf::info_here(path),
            None => Err(unread(route).into()),
        };
        let read = read.map_err(|e| EngineError::Pdf(format!("{}: {e}", path.display())));
        (read, route)
    }

    fn evidence(&self, path: &Path) -> (std::result::Result<PdfEvidence, Diagnostic>, Route) {
        let (read, route) = self.read(path, Read::Evidence, |b| match b {
            Body::Evidence(Ok(e)) => e.evidence().map(Ok),
            Body::Evidence(Err(r)) => r.diagnostic(path).map(Err),
            _ => None,
        });
        let read = match read {
            Some(r) => r,
            None if route == Route::Here => crate::pdf::evidence_here(path),
            None => Err(unread_diagnostic(path, route)),
        };
        (read, route)
    }

    fn marks(&self, path: &Path) -> (std::result::Result<PdfScan, Diagnostic>, Route) {
        let (read, route) = self.read(path, Read::Marks, |b| match b {
            Body::Marks(Ok(s)) => s.scan().map(Ok),
            Body::Marks(Err(r)) => r.diagnostic(path).map(Err),
            _ => None,
        });
        let read = match read {
            Some(r) => r,
            None if route == Route::Here => crate::preview::marks_here(path),
            None => Err(unread_diagnostic(path, route)),
        };
        (read, route)
    }

    fn refusal(&self, path: &Path) -> (Option<Diagnostic>, Route) {
        let (read, route) = self.read(path, Read::Refusal, |b| match b {
            Body::Refusal(None) => Some(None),
            Body::Refusal(Some(r)) => r.diagnostic(path).map(Some),
            _ => None,
        });
        let read = match read {
            Some(r) => r,
            None if route == Route::Here => crate::preview::refusal_here(path),
            None => Some(unread_diagnostic(path, route)),
        };
        (read, route)
    }

    /// The helper's answer, taken by `take`, which says `None` to what is no answer to `read`.
    /// `None` with [`Route::Here`] where this process is to read the file itself.
    fn read<T>(
        &self,
        path: &Path,
        read: Read,
        take: impl Fn(Body) -> Option<T>,
    ) -> (Option<T>, Route) {
        if !SPAWNS || !(self.armed)() {
            let mut shared = lock(&self.shared);
            if !shared.said_unarmed {
                shared.said_unarmed = true;
                tracing::warn!(
                    "PDFs are read in this process, without a helper's limits: the program does \
                     not call run_helper_if_asked first in main"
                );
            }
            return (None, Route::Here);
        }
        let full = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let file = FileKey::of(&full);
        if let Some(stop) = file.as_ref().and_then(|f| lock(&self.shared).refused(f)) {
            return (None, Route::Refused(stop));
        }
        let mut state = lock(&self.state);
        // Twice: a helper kept from an earlier file may have ended while idle.
        for _ in 0..2 {
            let kept = state.running.take().and_then(|r| {
                if r.quiet() {
                    return Some(r);
                }
                tracing::debug!("the PDF helper wrote while it had no request; starting another");
                self.end(r, false);
                None
            });
            let mut running = match kept {
                Some(r) => r,
                None => match self.start() {
                    Ok(r) => r,
                    Err(why) => {
                        tracing::warn!(why, "a PDF is not read: the PDF helper did not start");
                        return (None, Route::Unread);
                    }
                },
            };
            state.last_id += 1;
            match running.ask(state.last_id, &full, read, &self.limits, &take) {
                Asked::Answered(t) => {
                    state.running = Some(running);
                    return (Some(t), Route::Helper);
                }
                Asked::NotTaken => {
                    tracing::debug!("the PDF helper did not take a request; starting another");
                    self.end(running, false);
                }
                Asked::Stopped(stop) => {
                    let stop = match stop {
                        Stop::Ended => Stop::of(self.end(running, true)),
                        other => {
                            self.end(running, false);
                            other
                        }
                    };
                    tracing::info!(?stop, "the PDF helper stopped on a file, which is refused");
                    if let Some(file) = file {
                        lock(&self.shared).remember(file, stop);
                    }
                    return (None, Route::Refused(stop));
                }
            }
        }
        tracing::warn!("a PDF is not read: the PDF helper does not take requests");
        (None, Route::Unread)
    }

    fn start(&self) -> std::result::Result<Running, &'static str> {
        let mut command = (self.launch)().ok_or("this program's file is unknown")?;
        // None of the program's environment, where keys and tokens are, and a working folder in
        // which a path the file names finds nothing of the program's.
        command
            .arg(HELPER_ARG)
            .env_clear()
            .current_dir(working_folder())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // Windows' own libraries look for it; it names the system's folder and nothing else.
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
        // Out of the terminal's process group, so an interrupt meant for the program does not
        // end a reading and refuse its file.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
        let mut process = command.spawn().map_err(|_| "it could not be started")?;
        let (Some(stdin), Some(stdout)) = (process.stdin.take(), process.stdout.take()) else {
            let _ = process.kill();
            let _ = process.wait();
            return Err("it has no pipes");
        };
        // Handed over one at a time: what a helper writes unasked waits in its pipe, not here.
        let (tx, lines) = mpsc::sync_channel(0);
        let max = self.limits.max_answer_bytes;
        if std::thread::Builder::new()
            .name("pdf-helper-lines".into())
            .spawn(move || read_lines(stdout, &tx, max))
            .is_err()
        {
            let _ = process.kill();
            let _ = process.wait();
            return Err("its answers cannot be read");
        }
        self.pid.store(process.id(), Relaxed);
        let mut running = Running {
            process,
            stdin,
            lines,
            reaped: false,
        };
        match running.next(self.limits.start_timeout) {
            Some(Line::Text(l)) if l == handshake().as_bytes() => {}
            _ => {
                self.end(running, false);
                return Err("it did not answer as a helper of this build");
            }
        }
        let setup = serde_json::to_vec(&self.limits.setup()).map_err(|_| "its limits")?;
        if running.send(setup).is_err()
            || !matches!(running.next(self.limits.start_timeout), Some(Line::Text(l)) if l == b"ready")
        {
            self.end(running, false);
            return Err("it did not take its limits");
        }
        Ok(running)
    }

    /// Ends a helper; with `ended`, one that has closed its output, so it is given a moment to
    /// say how before it is killed.
    fn end(&self, mut running: Running, ended: bool) -> Option<ExitStatus> {
        self.pid.store(0, Relaxed);
        running.finish(ended)
    }
}

enum Line {
    Text(Vec<u8>),
    TooLong,
    End,
}

/// Each line of a helper's output, without its newline, until it ends or writes a line longer
/// than `max`.
fn read_lines(out: ChildStdout, tx: &mpsc::SyncSender<Line>, max: usize) {
    let mut out = BufReader::new(out);
    loop {
        let mut l = Vec::new();
        let line = match std::io::Read::take(&mut out, max as u64 + 1).read_until(b'\n', &mut l) {
            Ok(_) if l.last() == Some(&b'\n') => {
                l.pop();
                Line::Text(l)
            }
            Ok(_) if l.len() > max => Line::TooLong,
            _ => Line::End,
        };
        let last = !matches!(line, Line::Text(_));
        if tx.send(line).is_err() || last {
            return;
        }
    }
}

/// How many values a line of JSON holds, near enough, counted without parsing it: one for each
/// `,`, `[` and `{` outside a string.
fn values(line: &[u8]) -> usize {
    let (mut n, mut in_string, mut escaped) = (0, false, false);
    for &b in line {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else {
            match b {
                b'"' => in_string = true,
                b',' | b'[' | b'{' => n += 1,
                _ => {}
            }
        }
    }
    n
}

struct Running {
    process: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<Line>,
    reaped: bool,
}

impl Running {
    fn send(&mut self, mut line: Vec<u8>) -> std::io::Result<()> {
        line.push(b'\n');
        self.stdin.write_all(&line)?;
        self.stdin.flush()
    }

    /// The next line within `wait`; `None` if none came.
    fn next(&self, wait: Duration) -> Option<Line> {
        match self.lines.recv_timeout(wait) {
            Ok(l) => Some(l),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => Some(Line::End),
        }
    }

    /// Whether the helper has said nothing, and not ended, since its last answer.
    fn quiet(&self) -> bool {
        matches!(self.lines.try_recv(), Err(mpsc::TryRecvError::Empty))
    }

    fn ask<T>(
        &mut self,
        id: u64,
        path: &Path,
        read: Read,
        limits: &Limits,
        take: impl Fn(Body) -> Option<T>,
    ) -> Asked<T> {
        let request = Request {
            id,
            read,
            path: WirePath::of(path),
        };
        let Ok(line) = serde_json::to_vec(&request) else {
            return Asked::NotTaken;
        };
        if self.send(line).is_err() {
            return Asked::NotTaken;
        }
        match self.next(limits.start_timeout) {
            Some(Line::Text(l)) if l == format!("ack {id}").as_bytes() => {}
            _ => return Asked::NotTaken,
        }
        match self.next(limits.file_timeout) {
            Some(Line::Text(l)) if values(&l) > limits.max_answer_values => {
                Asked::Stopped(Stop::TooLong)
            }
            Some(Line::Text(l)) => match serde_json::from_slice::<Answer>(&l) {
                Ok(a) if a.id == id && a.body.read() == read => match take(a.body) {
                    Some(t) => Asked::Answered(t),
                    None => Asked::Stopped(Stop::Garbled),
                },
                _ => Asked::Stopped(Stop::Garbled),
            },
            Some(Line::TooLong) => Asked::Stopped(Stop::TooLong),
            Some(Line::End) => Asked::Stopped(Stop::Ended),
            None => Asked::Stopped(Stop::TimedOut),
        }
    }

    fn finish(&mut self, ended: bool) -> Option<ExitStatus> {
        if self.reaped {
            return None;
        }
        self.reaped = true;
        if ended {
            let until = Instant::now() + Duration::from_secs(2);
            while Instant::now() < until {
                match self.process.try_wait() {
                    Ok(Some(status)) => return Some(status),
                    Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                    Err(_) => break,
                }
            }
        }
        let _ = self.process.kill();
        self.process.wait().ok()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.finish(false);
    }
}

/// A program's helpers started by a command of the test's own, so a test can read through a
/// program that calls [`run_helper_if_asked`] and through ones that misbehave.
#[cfg(any(test, feature = "internals"))]
pub struct TestHelper(Helpers);

#[cfg(any(test, feature = "internals"))]
impl TestHelper {
    /// `command` names the program; the helper's argument and pipes are added to it.
    pub fn new(command: impl Fn() -> Command + Send + Sync + 'static, limits: Limits) -> Self {
        TestHelper(Helpers::new(
            Arc::new(move || Some(command())),
            limits,
            || true,
        ))
    }

    /// Reads in this process, as a program that never called [`run_helper_if_asked`] does.
    pub fn in_process() -> Self {
        TestHelper(Helpers::new(Arc::new(|| None), Limits::default(), || false))
    }

    pub fn info(&self, path: &Path) -> (Result<PdfInfo>, Route) {
        self.0.batch.info(path)
    }

    pub fn evidence(&self, path: &Path) -> (std::result::Result<PdfEvidence, Diagnostic>, Route) {
        self.0.batch.evidence(path)
    }

    pub fn marks(&self, path: &Path) -> (std::result::Result<PdfScan, Diagnostic>, Route) {
        self.0.batch.marks(path)
    }

    /// Read in the helper kept for what a reader waits on.
    pub fn refusal(&self, path: &Path) -> (Option<Diagnostic>, Route) {
        self.0.interactive.refusal(path)
    }

    /// The process of the import helper running now, if one is.
    pub fn pid(&self) -> Option<u32> {
        Some(self.0.batch.pid.load(Relaxed)).filter(|p| *p != 0)
    }
}

#[cfg(test)]
mod tests;
