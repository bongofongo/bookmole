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
//! within [`START_TIMEOUT`], leaves the file unread, with a diagnostic that says so (and the log
//! says why, once), and the next read starts another: a file is never read in the program
//! instead.
//!
//! What bounds a helper ([`Limits::default`]):
//! - Heap, on every platform: the helper counts the bytes it asks for and ends itself past
//!   [`heap_limit`], a quarter of the machine's memory between [`HEAP_FLOOR`] and
//!   [`HEAP_CEILING`] (the floor where the machine's memory is not known, as on Windows). macOS
//!   enforces no address-space limit, so there this is the memory bound.
//! - Address space, Linux: `RLIMIT_AS` at one and a half times the heap cap, room for the
//!   program's own mappings and the allocator's slack: a firm bound under the count.
//! - CPU time, Linux and macOS: `RLIMIT_CPU`, raised before each file to what the files before it
//!   used and [`FILE_TIMEOUT`] more. On Linux its hard limit is a second past that, so `SIGKILL`
//!   follows `SIGXCPU`; raising a hard limit takes a privilege, so a helper whose next file would
//!   need it raised is ended, and another reads the file.
//! - Wall-clock time, everywhere: this process kills a helper that has not answered within
//!   [`FILE_TIMEOUT`], and the helper ends itself [`GRACE`] after that, should this process be
//!   gone.
//! - Windows has the heap count and both clocks; no system memory limit (Job Object) yet.
//!
//! A helper starts with none of the program's environment (on Windows, only `SystemRoot`), in the
//! system's temporary folder, and is sent every path made absolute. The program opens each file
//! first, and refuses there what is no file or is past [`crate::preview::MAX_FILE_BYTES`]; on
//! Linux it hands the helper the file open, on a socket at the helper's descriptor 3, and the path
//! only names it.
//!
//! A helper then gives up, before its first request, what it never needs (`sandbox`). On Linux
//! Landlock refuses it opening any file, a seccomp filter lets through only the few calls a read
//! needs, and its process limit refuses it any process or thread more; on Linux the program sets
//! its CPU limit before each file. It says what of that the kernel could not hold it to, which
//! the program logs once as a warning, and reads all the same. On Linux, until one has, each
//! helper is first asked to read a file the program makes, whose reading needs every call a read
//! of any file does: where one cannot, as where this system's C library needs a call the filter
//! refuses, the file it was asked for is left unread as though no helper started, and the log
//! says once why: that its sandbox refuses a call this system needs, or that it crashed or ran
//! out of time on that file. So is a file whose read the helper was refused (`EPERM`) once it
//! held the file open, for the first reason. Elsewhere a helper is held by its
//! limits and no process more, and may otherwise do whatever its user may: macOS's
//! `sandbox_init` and a Windows Job Object are still to come.
//!
//! A helper ends with the program. On Linux the kernel ends it, as it ends with the program's
//! thread that starts every helper; and the program's exit paths end each helper not reading
//! ([`end_helpers`]), which elsewhere one that ignores the end of its input would outlive.
//!
//! A program has two helpers. Each [`Operation`] (an import of one file, a file identified) reads
//! through one: the import helper for imports, folder imports and identifying in the background;
//! the interactive helper for what a reader waits on (a file identified, a PDF's annotations
//! imported or previewed from its book), so an import cannot hold a reader up. The interactive
//! helper's caps are half the import helper's. Together the two heap caps come to three eighths
//! of the machine's memory from 4 GiB to 16 GiB of it, and to 6 GiB above that. Below 4 GiB, and
//! where the machine's memory is not known (Windows), the floor sets them at 1 GiB and 512 MiB:
//! 1.5 GiB together, three quarters of a 2 GiB machine's memory.
//!
//! A helper's stop refuses the file for the rest of its operation, to that reading and to any
//! that reads more of the file: a stop in the scan of every page's annotations leaves the
//! metadata and the first pages' identifiers, read before it, standing. A second stop on the
//! unchanged file within [`REFUSAL_MEMORY`] refuses it to every operation until then. A read of a
//! file that another read, in either helper, is reading waits for that one to end, and takes its
//! stop as its own; so does a read that waited for its helper while a stop on the file landed.
//!
//! PDFs are read in this process only where a program cannot start another (iOS and its siblings,
//! Android, chosen at compile time) and in a program that never called [`run_helper_if_asked`],
//! which says so once in the log. There only the reading's own caps bound it:
//! - the file's size ([`crate::preview::MAX_FILE_BYTES`]), which lopdf reads whole into memory
//!   and which the program checks before any reading, in a helper or not;
//! - what the loaded document holds, its streams' bytes and its objects' near enough
//!   ([`crate::preview::MAX_HELD_BYTES`]), past which it is refused as too large: a file can name
//!   one stream as many objects, each a copy. A large PDF, a 38 MB textbook among them, is
//!   refused there as too large to read, where a helper, held to its heap cap instead, reads it;
//! - what one stream inflates to while loading (64 MiB), and what a reading inflates of a
//!   document's page contents and fonts across all its pages (192 MiB);
//! - a walk of the page tree that trusts no page count a file states and follows no chain of
//!   parents deeper than a page tree.
//!
//! What still stands between this and shipping a mobile build:
//! - lopdf parses every object of a document before any of it can be read, so nothing here
//!   bounds the time a file takes;
//! - lopdf passes no object of an encrypted file it can open (an empty password) through the
//!   filter that counts what a document holds, so such a file is held to its size only;
//! - a stack overflow in lopdf's recursive parser, bounded only by its own nesting limit, ends
//!   the program, as no unwinding catches it.

mod alloc;
mod child;
mod sandbox;
mod wire;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
use std::time::{Duration, Instant, SystemTime};

use crate::diagnostic::{Diagnostic, DiagnosticKind, ErrorClass};
use crate::error::{EngineError, Result};
use crate::pdf::{PdfEvidence, PdfInfo};
use crate::preview::{Pdf, PdfScan};
#[cfg(feature = "internals")]
pub use wire::Attempt;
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
const PROTOCOL: u32 = 4;

/// Least heap a helper is allowed: its cap where the machine's memory is not known.
pub const HEAP_FLOOR: u64 = 1 << 30;
/// Most heap a helper is allowed, however much memory the machine has.
pub const HEAP_CEILING: u64 = 4 << 30;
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
/// How long a program remembers a helper's stop on a file, while the file is unchanged: a second
/// stop on it within this refuses it to every operation for this long.
pub const REFUSAL_MEMORY: Duration = Duration::from_secs(600);
/// Most stops a program, or one operation, remembers.
const REMEMBERED: usize = 64;

/// A helper's exit code: it held more than its heap cap.
pub const EXIT_HEAP: i32 = 70;
/// A helper's exit code: the system refused it memory (its address-space limit).
pub const EXIT_SYSTEM_MEMORY: i32 = 71;
/// A helper's exit code: one file took past its deadline.
pub const EXIT_DEADLINE: i32 = 72;
/// A helper's exit code: the program sent what it cannot read.
pub const EXIT_GARBLED: i32 = 73;
/// A helper's exit code: a read of the file it was handed was refused (`EPERM`), its sandbox
/// refusing a call this system needs.
pub const EXIT_REFUSED: i32 = 74;

/// The signal the system's out-of-memory killer sends. The program kills a helper only when it
/// takes too long, which is [`Stop::TimedOut`].
const SIGKILL: i32 = 9;

const TOO_COMPLEX: &str = "too complex to read";
const TOO_LARGE: &str = "too large to read on this device";
const NOT_STARTED: &str = "not read: the PDF reader did not start";
/// Why no helper reads, for the log: its sandbox refuses a call this system needs, as where it
/// read the program's own file wrong or was refused a read of a file it held.
const REFUSES: &str = "its sandbox refuses a call this system needs";
/// Why no helper reads, for the log: it died on the program's own file.
#[cfg(target_os = "linux")]
const CRASHED: &str = "the PDF reader crashed on its start-up test";
/// Why no helper reads, for the log: it ran out of time on the program's own file.
#[cfg(target_os = "linux")]
const SLOW: &str = "the PDF reader did not answer in time on its start-up test";
/// What the file a helper is first asked to read says of itself: its title, in `/Info`, and its
/// page's heading.
#[cfg(any(target_os = "linux", test))]
const TRIAL_TITLE: &str = "Middlemarch";
#[cfg(any(target_os = "linux", test))]
const TRIAL_HEADING: &str = "A Study of Provincial Life";

/// Set by [`run_helper_if_asked`]: this program answers as a helper when started as one.
static ARMED: AtomicBool = AtomicBool::new(false);
/// Set by [`run_helper_if_asked`]: the name this program was started by, made absolute.
static STARTED_AS: OnceLock<PathBuf> = OnceLock::new();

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
    if let Some(name) = std::env::args_os().next()
        && let Ok(name) = std::path::absolute(name)
    {
        let _ = STARTED_AS.set(name);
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
    /// Unix: CPU seconds one file may take; past them the system ends the helper (`SIGXCPU`), on
    /// Linux a second later whatever it does with that signal (`SIGKILL`).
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
    /// These limits with half the memory: the interactive helper's.
    fn halved(self) -> Limits {
        Limits {
            heap_bytes: self.heap_bytes.map(|b| b / 2),
            address_space_bytes: self.address_space_bytes.map(|b| b / 2),
            ..self
        }
    }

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
    /// In a helper, which stopped on it: now, earlier in the same operation, in a read of it
    /// this one waited on, or twice within [`REFUSAL_MEMORY`] while the file is unchanged. The
    /// file is refused.
    Refused(Stop),
    /// Nowhere: no helper started, none answered as one, none read the program's own file, or
    /// one was refused a read of the file it held.
    Unread,
    /// In this process: read there, or refused there before it was opened.
    Here,
}

/// How a helper stopped on a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// It exited with this code: one of the `EXIT_` codes where a limit of its own ended it.
    Exited(i32),
    /// Unix: a signal ended it: `SIGXCPU` for its CPU limit; `SIGSEGV` for a stack overflow;
    /// `SIGKILL` from the system's out-of-memory killer.
    Signal(i32),
    /// Linux: the system killed it (`SIGKILL`) at its hard CPU limit, having gone on a second
    /// past `SIGXCPU`.
    CpuLimit,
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
    /// How a helper that ended by itself stopped; with `over_cpu`, one that had used the CPU
    /// time it was given, which a kill then ended for that.
    fn of(status: ExitStatus, over_cpu: bool) -> Stop {
        #[cfg(unix)]
        if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
            if signal == SIGKILL && over_cpu {
                return Stop::CpuLimit;
            }
            return Stop::Signal(signal);
        }
        #[cfg(not(unix))]
        let _ = over_cpu;
        status.code().map_or(Stop::Ended, Stop::Exited)
    }
}

/// What a reader is told of a file that was not read: by its helper's stop, or no helper.
fn unread(route: Route) -> &'static str {
    match route {
        Route::Refused(Stop::Exited(EXIT_HEAP | EXIT_SYSTEM_MEMORY) | Stop::Signal(SIGKILL)) => {
            TOO_LARGE
        }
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
    /// [`crate::preview::MAX_FILE_BYTES`].
    TooLarge,
    /// Reading it took too long, or stopped the reader some other way.
    TooComplex,
    Encrypted,
    /// It is damaged, or not a PDF.
    Unreadable,
    /// The PDF reader could not start.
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

/// Which helper an operation's reads go to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lane {
    Interactive,
    Batch,
}

/// The reads of PDFs one operation makes (an import of a file, a file identified): which helper
/// makes them, and the stops on files it met, which refuse those files for the rest of it.
#[derive(Debug, Clone)]
pub struct Operation {
    lane: Lane,
    stops: Arc<Mutex<Vec<Stopped>>>,
}

impl Operation {
    /// An operation a reader waits on: a file identified, a PDF's annotations imported or
    /// previewed from its book.
    pub fn interactive() -> Operation {
        Operation::new(Lane::Interactive)
    }

    /// An import, of a file or a folder of them, or identifying in the background.
    pub fn batch() -> Operation {
        Operation::new(Lane::Batch)
    }

    fn new(lane: Lane) -> Operation {
        Operation {
            lane,
            stops: Arc::default(),
        }
    }

    fn refused(&self, file: &FileKey, read: Read) -> Option<Stop> {
        lock(&self.stops)
            .iter()
            .rev()
            .find(|s| s.refuses(file, read))
            .map(|s| s.stop)
    }

    fn note(&self, file: &FileKey, read: Read, stop: Stop) {
        let mut stops = lock(&self.stops);
        if stops.len() >= REMEMBERED {
            stops.remove(0);
        }
        stops.push(Stopped {
            file: file.clone(),
            read,
            stop,
            at: Instant::now(),
        });
    }
}

/// [`crate::pdf::pdf_info`], read in a helper.
pub(crate) fn info(path: &Path, reads: &Operation) -> Result<PdfInfo> {
    global()
        .of(reads)
        .info(path, reads)
        .0
        .map_err(|d| info_failed(path, &d))
}

/// [`crate::preview::refusal`], read in a helper: the info read's refusal.
pub(crate) fn refusal(path: &Path, reads: &Operation) -> Option<Diagnostic> {
    global().of(reads).info(path, reads).0.err()
}

/// [`crate::pdf::pdf_identity`], read in a helper: one parse, one request.
pub(crate) fn identity(
    path: &Path,
    reads: &Operation,
) -> std::result::Result<(PdfInfo, PdfEvidence), Diagnostic> {
    global().of(reads).identity(path, reads).0
}

/// What [`crate::pdf::pdf_info`] says of a file it did not read.
fn info_failed(path: &Path, d: &Diagnostic) -> EngineError {
    EngineError::Pdf(format!("{}: {}", path.display(), d.detail))
}

/// [`crate::preview::scan_pdf_annotations`], read in a helper.
pub(crate) fn marks(path: &Path, reads: &Operation) -> std::result::Result<PdfScan, Diagnostic> {
    global().of(reads).marks(path, reads).0
}

/// A program's two helpers, which know each other's stops and reads under way.
struct Helpers {
    batch: Helper,
    interactive: Helper,
}

impl Helpers {
    /// With `trial`, each helper is first asked to read the program's own file, until one has.
    fn new(launch: Launch, limits: Limits, armed: fn() -> bool, trial: bool) -> Helpers {
        let shared = Arc::new(Mutex::new(Shared {
            trial: if trial { Trial::Due } else { Trial::Done },
            ..Shared::default()
        }));
        Helpers {
            batch: Helper::new(Arc::clone(&launch), limits, armed, Arc::clone(&shared)),
            interactive: Helper::new(launch, limits.halved(), armed, shared),
        }
    }

    fn of(&self, reads: &Operation) -> &Helper {
        match reads.lane {
            Lane::Batch => &self.batch,
            Lane::Interactive => &self.interactive,
        }
    }
}

static GLOBAL: OnceLock<Helpers> = OnceLock::new();

fn global() -> &'static Helpers {
    #[cfg(test)]
    if let Some(helpers) = tests::GLOBAL.with(std::cell::Cell::get) {
        return helpers;
    }
    GLOBAL.get_or_init(|| {
        Helpers::new(
            Arc::new(this_program),
            Limits::default(),
            || ARMED.load(Relaxed),
            true,
        )
    })
}

/// Ends this program's helpers that are not reading, for its exit paths: one that ignores the
/// end of its input would otherwise outlive the program. On Linux one still reading ends with
/// the program, as every helper does.
pub fn end_helpers() {
    if let Some(helpers) = GLOBAL.get() {
        helpers.batch.end_idle();
        helpers.interactive.end_idle();
    }
}

/// This program, as the file it was started from: on Linux the very file, even where an update
/// has since replaced it at its path. `Err` says why it cannot be started.
fn this_program() -> std::result::Result<Command, &'static str> {
    #[cfg(target_os = "linux")]
    if let Ok(exe) = std::fs::read_link("/proc/self/exe") {
        use std::os::unix::process::CommandExt;
        let mut command = Command::new("/proc/self/exe");
        if is_loader(&exe) {
            // Started as `ld.so program`: the running file is the loader, which loads the program
            // named first.
            let program = STARTED_AS.get().filter(|p| p.is_file()).ok_or(
                "the program was started through the system's loader, by a name that is not its \
                 file",
            )?;
            command.arg(program);
        } else if let Some(name) = std::env::args_os().next() {
            command.arg0(name);
        }
        return Ok(command);
    }
    std::env::current_exe()
        .map(Command::new)
        .map_err(|_| "this program's file is unknown")
}

/// Whether `exe` is the system's dynamic loader, as `/proc/self/exe` is in a program started
/// through it.
#[cfg(any(target_os = "linux", test))]
fn is_loader(exe: &Path) -> bool {
    exe.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == "ld.so" || (n.starts_with("ld-") && n.contains(".so")))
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

type Launch = Arc<dyn Fn() -> std::result::Result<Command, &'static str> + Send + Sync>;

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
    /// Helpers' stops within [`REFUSAL_MEMORY`], oldest first.
    stops: Vec<Stopped>,
    /// Reads under way, in either helper.
    flights: Vec<Arc<Flight>>,
    said_unarmed: bool,
    said_not_started: bool,
    /// What of its sandbox the last helper started was not held to, if any.
    unsandboxed: Option<String>,
    said_unsandboxed: bool,
    trial: Trial,
}

/// Whether the next helper started is first asked to read the program's own file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Trial {
    /// Asked until one has read it.
    Due,
    /// One has, or none is to be asked.
    #[default]
    Done,
}

/// A helper's stop on a file.
#[derive(Debug, Clone)]
struct Stopped {
    file: FileKey,
    read: Read,
    stop: Stop,
    at: Instant,
}

impl Stopped {
    /// Whether this stop is one on `read` of `file` too: it read no more of the file.
    fn refuses(&self, file: &FileKey, read: Read) -> bool {
        self.file == *file && self.read.depth() <= read.depth()
    }
}

/// A file as it was read: at another length or time of change it is another file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileKey {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
}

impl Shared {
    /// The stop that refuses `read` of `file` to every operation: the second on it.
    fn refused(&mut self, file: &FileKey, read: Read) -> Option<Stop> {
        self.stops.retain(|s| s.at.elapsed() < REFUSAL_MEMORY);
        let mut on_it = self.stops.iter().filter(|s| s.refuses(file, read));
        on_it.next()?;
        on_it.next_back().map(|s| s.stop)
    }

    /// A read of `file` under way that reads no more of it than `read` does.
    fn flight(&self, file: &FileKey, read: Read) -> Option<&Arc<Flight>> {
        self.flights
            .iter()
            .find(|f| f.file == *file && f.read.depth() <= read.depth())
    }

    /// A stop on `read` of `file` that landed at `since` or after.
    fn stopped_since(&self, file: &FileKey, read: Read, since: Instant) -> Option<&Stopped> {
        self.stops
            .iter()
            .rev()
            .find(|s| s.at >= since && s.refuses(file, read))
    }

    fn remember(&mut self, stopped: Stopped) {
        self.stops.retain(|s| s.at.elapsed() < REFUSAL_MEMORY);
        if self.stops.len() >= REMEMBERED {
            self.stops.remove(0);
        }
        self.stops.push(stopped);
    }
}

/// A read of a file under way, which other reads of it wait on.
struct Flight {
    file: FileKey,
    read: Read,
    /// Set when it ends: with how its helper stopped, if it did.
    landed: Mutex<Option<Option<Stop>>>,
    done: Condvar,
}

impl Flight {
    fn wait(&self) -> Option<Stop> {
        let mut landed = lock(&self.landed);
        loop {
            if let Some(stop) = *landed {
                return stop;
            }
            landed = self
                .done
                .wait(landed)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// What a read found once its helper was free.
enum Departure<'a> {
    Off(Departed<'a>),
    /// A read of the file that reads no more of it is under way in the other helper: the read
    /// waits for it, with its own helper let go.
    Behind,
    Refused(Stop),
}

/// This read's [`Flight`], landed when it is dropped: with [`Departed::stop`], which also
/// refuses the file to the read's operation and is remembered.
struct Departed<'a> {
    flight: Arc<Flight>,
    shared: &'a Mutex<Shared>,
    reads: &'a Operation,
    stop: Option<Stop>,
}

impl Drop for Departed<'_> {
    fn drop(&mut self) {
        let mut shared = lock(self.shared);
        shared.flights.retain(|f| !Arc::ptr_eq(f, &self.flight));
        if let Some(stop) = self.stop {
            let (file, read) = (&self.flight.file, self.flight.read);
            self.reads.note(file, read, stop);
            shared.remember(Stopped {
                file: file.clone(),
                read,
                stop,
                at: Instant::now(),
            });
        }
        drop(shared);
        *lock(&self.flight.landed) = Some(self.stop);
        self.flight.done.notify_all();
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

    fn info(
        &self,
        path: &Path,
        reads: &Operation,
    ) -> (std::result::Result<PdfInfo, Diagnostic>, Route) {
        let pdf = match Pdf::open(path) {
            Ok(pdf) => pdf,
            Err(d) => return (Err(d), Route::Here),
        };
        let (read, route) = self.read(&pdf, reads, Read::Info, |b| match b {
            Body::Info(Ok(i)) => Some(Ok(i.into())),
            Body::Info(Err(r)) => r.diagnostic(path).map(Err),
            _ => None,
        });
        let read = match read {
            Some(r) => r,
            None if route == Route::Here => {
                crate::pdf::info_here(&pdf, Some(crate::preview::MAX_HELD_BYTES))
            }
            None => Err(unread_diagnostic(path, route)),
        };
        (read, route)
    }

    fn identity(
        &self,
        path: &Path,
        reads: &Operation,
    ) -> (
        std::result::Result<(PdfInfo, PdfEvidence), Diagnostic>,
        Route,
    ) {
        let pdf = match Pdf::open(path) {
            Ok(pdf) => pdf,
            Err(d) => return (Err(d), Route::Here),
        };
        let (read, route) = self.read(&pdf, reads, Read::Identity, |b| match b {
            Body::Identity(Ok(i)) => i.identity().map(Ok),
            Body::Identity(Err(r)) => r.diagnostic(path).map(Err),
            _ => None,
        });
        let read = match read {
            Some(r) => r,
            None if route == Route::Here => {
                crate::pdf::identity_here(&pdf, Some(crate::preview::MAX_HELD_BYTES))
            }
            None => Err(unread_diagnostic(path, route)),
        };
        (read, route)
    }

    fn marks(
        &self,
        path: &Path,
        reads: &Operation,
    ) -> (std::result::Result<PdfScan, Diagnostic>, Route) {
        let pdf = match Pdf::open(path) {
            Ok(pdf) => pdf,
            Err(d) => return (Err(d), Route::Here),
        };
        let (read, route) = self.read(&pdf, reads, Read::Marks, |b| match b {
            Body::Marks(Ok(s)) => s.scan().map(Ok),
            Body::Marks(Err(r)) => r.diagnostic(path).map(Err),
            _ => None,
        });
        let read = match read {
            Some(r) => r,
            None if route == Route::Here => {
                crate::preview::marks_here(&pdf, Some(crate::preview::MAX_HELD_BYTES))
            }
            None => Err(unread_diagnostic(path, route)),
        };
        (read, route)
    }

    /// The helper's answer, taken by `take`, which says `None` to what is no answer to `read`.
    /// `None` with [`Route::Here`] where this process is to read the file itself.
    fn read<T>(
        &self,
        pdf: &Pdf<'_>,
        reads: &Operation,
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
        let full = std::path::absolute(pdf.path).unwrap_or_else(|_| pdf.path.to_path_buf());
        let (len, modified) = pdf.stamp();
        let file = FileKey {
            path: full.clone(),
            len,
            modified,
        };
        let asked = Instant::now();
        let (mut state, mut departed) = loop {
            if let Some(stop) = self.wait_for_others(&file, reads, read) {
                return (None, Route::Refused(stop));
            }
            let state = lock(&self.state);
            match self.depart(&file, reads, read, asked) {
                Departure::Off(departed) => break (state, departed),
                Departure::Behind => {}
                Departure::Refused(stop) => return (None, Route::Refused(stop)),
            }
        };
        // Twice: a helper kept from an earlier file may have ended while idle.
        let mut tries = 0;
        #[cfg(target_os = "linux")]
        let mut retired = false;
        while tries < 2 {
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
                        self.not_started(why);
                        return (None, Route::Unread);
                    }
                },
            };
            // A helper kept from an earlier file may have no room left under its hard limit; one
            // just started has.
            #[cfg(target_os = "linux")]
            if !running.give_cpu(&self.limits) && !std::mem::replace(&mut retired, true) {
                tracing::debug!(
                    "the PDF helper's CPU limit would have to be raised for another file; \
                     starting another"
                );
                self.end(running, false);
                continue;
            }
            tries += 1;
            state.last_id += 1;
            match running.ask(state.last_id, &full, pdf, read, &self.limits, &take) {
                Asked::Answered(t) => {
                    state.running = Some(running);
                    lock(&self.shared).said_not_started = false;
                    return (Some(t), Route::Helper);
                }
                Asked::NotTaken => {
                    tracing::debug!("the PDF helper did not take a request; starting another");
                    self.end(running, false);
                }
                Asked::Stopped(stop) => {
                    let stop = match stop {
                        Stop::Ended => self.end(running, true),
                        other => {
                            self.end(running, false);
                            other
                        }
                    };
                    if stop == Stop::Exited(EXIT_REFUSED) {
                        self.not_started(REFUSES);
                        return (None, Route::Unread);
                    }
                    tracing::info!(?stop, "the PDF helper stopped on a file, which is refused");
                    departed.stop = Some(stop);
                    return (None, Route::Refused(stop));
                }
            }
        }
        self.not_started("it does not take requests");
        (None, Route::Unread)
    }

    /// Says why no helper read a file: at warn once, until one answers again.
    fn not_started(&self, why: &'static str) {
        let mut shared = lock(&self.shared);
        if shared.said_not_started {
            tracing::debug!(why, "a PDF is not read: the PDF helper did not start");
        } else {
            shared.said_not_started = true;
            tracing::warn!(why, "a PDF is not read: the PDF helper did not start");
        }
    }

    /// Waits for each read of `file` under way that reads no more of it than `read` does, in
    /// either helper; `Some` is a stop that refuses this read.
    fn wait_for_others(&self, file: &FileKey, reads: &Operation, read: Read) -> Option<Stop> {
        loop {
            let flight = {
                let mut shared = lock(&self.shared);
                if let Some(stop) = reads
                    .refused(file, read)
                    .or_else(|| shared.refused(file, read))
                {
                    return Some(stop);
                }
                shared.flight(file, read).cloned()?
            };
            if let Some(stop) = flight.wait() {
                reads.note(file, flight.read, stop);
                return Some(stop);
            }
        }
    }

    /// This read under way, for others to wait on, once its helper is free. While it waited for
    /// its helper, a read of the file may have landed with a stop, since `asked`, or begun in the
    /// other helper.
    fn depart<'a>(
        &'a self,
        file: &FileKey,
        reads: &'a Operation,
        read: Read,
        asked: Instant,
    ) -> Departure<'a> {
        let mut shared = lock(&self.shared);
        if let Some(s) = shared.stopped_since(file, read, asked) {
            reads.note(file, s.read, s.stop);
            return Departure::Refused(s.stop);
        }
        if shared.flight(file, read).is_some() {
            return Departure::Behind;
        }
        let flight = Arc::new(Flight {
            file: file.clone(),
            read,
            landed: Mutex::new(None),
            done: Condvar::new(),
        });
        shared.flights.push(Arc::clone(&flight));
        Departure::Off(Departed {
            flight,
            shared: &self.shared,
            reads,
            stop: None,
        })
    }

    fn start(&self) -> std::result::Result<Running, &'static str> {
        let mut command = (self.launch)()?;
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
        // In a session of its own: out of the terminal's process group, so an interrupt meant for
        // the program does not end a reading and refuse its file, and with no terminal to open.
        #[cfg(unix)]
        // SAFETY: `setsid` is safe to call between fork and exec, and touches no memory.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut command, || {
                nix::unistd::setsid()
                    .map(drop)
                    .map_err(std::io::Error::from)
            });
        }
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
        // Linux: each file is handed over open, on the helper's descriptor `CHANNEL`.
        #[cfg(target_os = "linux")]
        let (channel, theirs) =
            std::os::unix::net::UnixStream::pair().map_err(|_| "it has no channel")?;
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            let fd = theirs.as_raw_fd();
            // SAFETY: `dup2` and `fcntl` are safe to call between fork and exec, and touch no
            // memory.
            unsafe {
                std::os::unix::process::CommandExt::pre_exec(&mut command, move || hand_over(fd));
            }
        }
        // Linux: ended with the program, even should the program not end it.
        #[cfg(target_os = "linux")]
        {
            let program = std::process::id();
            // SAFETY: `prctl` and `getppid` are safe to call between fork and exec, and touch no
            // memory.
            unsafe {
                std::os::unix::process::CommandExt::pre_exec(&mut command, move || {
                    use nix::libc;
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    // The program ended before the helper was to end with it.
                    if libc::getppid().cast_unsigned() != program {
                        return Err(std::io::ErrorKind::NotFound.into());
                    }
                    Ok(())
                });
            }
        }
        let mut process = spawn(command).map_err(|_| "it could not be started")?;
        #[cfg(target_os = "linux")]
        drop(theirs);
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
            #[cfg(target_os = "linux")]
            channel,
            #[cfg(target_os = "linux")]
            fresh: true,
            #[cfg(target_os = "linux")]
            soft: None,
        };
        match running.next(self.limits.start_timeout) {
            Some(Line::Text(l)) if l == handshake().as_bytes() => {}
            _ => {
                self.end(running, false);
                return Err("it did not answer as a helper of this build");
            }
        }
        let setup = serde_json::to_vec(&self.limits.setup()).map_err(|_| "its limits")?;
        let ready = match running.send(setup) {
            Ok(()) => running.next(self.limits.start_timeout),
            Err(_) => None,
        };
        let missing = match &ready {
            Some(Line::Text(l)) if l == b"ready" => None,
            Some(Line::Text(l)) => match l.strip_prefix(b"ready without ") {
                Some(m) => Some(String::from_utf8_lossy(m).into_owned()),
                None => {
                    self.end(running, false);
                    return Err("it did not take its limits");
                }
            },
            _ => {
                self.end(running, false);
                return Err("it did not take its limits");
            }
        };
        self.ready(running, missing)
    }

    /// A helper that said it is ready, without what of its sandbox is `missing`: noted, and on
    /// Linux first asked to read the program's own file while that is due.
    fn ready(
        &self,
        #[cfg_attr(not(target_os = "linux"), allow(unused_mut))] mut running: Running,
        missing: Option<String>,
    ) -> std::result::Result<Running, &'static str> {
        let trial = {
            let mut shared = lock(&self.shared);
            if let Some(m) = &missing
                && !shared.said_unsandboxed
            {
                shared.said_unsandboxed = true;
                tracing::warn!(missing = %m, "the PDF helper reads without part of its sandbox");
            }
            shared.unsandboxed = missing;
            shared.trial
        };
        #[cfg(target_os = "linux")]
        if trial == Trial::Due {
            running = self.trial(running)?;
            lock(&self.shared).trial = Trial::Done;
        }
        #[cfg(not(target_os = "linux"))]
        let _ = trial;
        Ok(running)
    }

    /// Linux: `running`, once it has read, as its sandbox holds it, a file of this program's own
    /// whose reading needs every call a read of any file does; else, having ended it, why not.
    /// Where a call the sandbox refuses is one this system needs, every file would otherwise be
    /// refused, each as though for its own sake. Where the file cannot be made, it is not asked.
    #[cfg(target_os = "linux")]
    fn trial(&self, mut running: Running) -> std::result::Result<Running, &'static str> {
        let path = Path::new("trial.pdf");
        let Some(pdf) = trial_file().ok().and_then(|f| Pdf::of(f, path).ok()) else {
            return Ok(running);
        };
        running.give_cpu(&self.limits);
        let take = |b| match b {
            Body::Identity(Ok(i)) => i.identity().map(|(_, evidence)| evidence),
            _ => None,
        };
        let stop = match running.ask(0, path, &pdf, Read::Identity, &self.limits, take) {
            Asked::Answered(e) if trial_read(&e) => return Ok(running),
            Asked::Answered(_) => {
                self.end(running, false);
                Stop::Garbled
            }
            Asked::NotTaken | Asked::Stopped(Stop::Ended) => self.end(running, true),
            Asked::Stopped(stop) => {
                self.end(running, false);
                stop
            }
        };
        tracing::debug!(?stop, "the PDF helper did not read the program's own file");
        Err(match stop {
            // The trial needs little memory: a mapping refused it is a call the sandbox refused.
            Stop::Exited(EXIT_REFUSED | EXIT_SYSTEM_MEMORY) | Stop::Garbled | Stop::TooLong => {
                REFUSES
            }
            Stop::Signal(nix::libc::SIGXCPU)
            | Stop::CpuLimit
            | Stop::TimedOut
            | Stop::Exited(EXIT_DEADLINE)
            | Stop::Ended => SLOW,
            Stop::Signal(_) | Stop::Exited(_) => CRASHED,
        })
    }

    /// Ends a helper; with `ended`, one that has closed its output, so it is given a moment to
    /// exit before it is killed. How it stopped where it exited by itself, else [`Stop::Ended`].
    fn end(&self, mut running: Running, ended: bool) -> Stop {
        self.pid.store(0, Relaxed);
        running.finish(ended)
    }

    /// Ends its helper unless it is reading, which holds the state throughout.
    fn end_idle(&self) {
        let mut state = match self.state.try_lock() {
            Ok(state) => state,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        if let Some(running) = state.running.take() {
            self.end(running, false);
        }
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
    /// Linux: where each file goes to the helper, open.
    #[cfg(target_os = "linux")]
    channel: std::os::unix::net::UnixStream,
    /// Linux: whether it has been given CPU time for no file yet.
    #[cfg(target_os = "linux")]
    fresh: bool,
    /// Linux: its soft CPU limit, in seconds, as last set: a kill past it is that limit's.
    #[cfg(target_os = "linux")]
    soft: Option<u64>,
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
        pdf: &Pdf<'_>,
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
        #[cfg(target_os = "linux")]
        if send_file(&self.channel, pdf.file()).is_err() {
            return Asked::NotTaken;
        }
        #[cfg(not(target_os = "linux"))]
        let _ = pdf;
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

    fn finish(&mut self, ended: bool) -> Stop {
        if self.reaped {
            return Stop::Ended;
        }
        self.reaped = true;
        if ended {
            let until = Instant::now() + Duration::from_secs(2);
            while Instant::now() < until {
                // Linux: the CPU time it used, read once it has ended and before it is reaped.
                #[cfg(target_os = "linux")]
                let over_cpu = match cpu_at_end(self.process.id()) {
                    Ok(None) => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Ok(Some(used)) => self.soft.is_some_and(|s| used >= Duration::from_secs(s)),
                    Err(_) => false,
                };
                #[cfg(not(target_os = "linux"))]
                let over_cpu = false;
                match self.process.try_wait() {
                    Ok(Some(status)) => return Stop::of(status, over_cpu),
                    Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                    Err(_) => break,
                }
            }
        }
        let _ = self.process.kill();
        let _ = self.process.wait();
        Stop::Ended
    }
}

/// Starts `command`, on Linux from a thread that lives as long as the program: a helper ends
/// with the thread that started it.
#[cfg(target_os = "linux")]
fn spawn(command: Command) -> std::io::Result<Child> {
    type Ask = (Command, mpsc::Sender<std::io::Result<Child>>);
    static SPAWNER: OnceLock<Option<mpsc::Sender<Ask>>> = OnceLock::new();
    let spawner = SPAWNER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Ask>();
        std::thread::Builder::new()
            .name("pdf-helper-spawner".into())
            .spawn(move || {
                for (mut command, answer) in rx {
                    let _ = answer.send(command.spawn());
                }
            })
            .ok()
            .map(|_| tx)
    });
    let unstarted = || std::io::Error::other("no thread to start it from");
    let (answer, started) = mpsc::channel();
    spawner
        .as_ref()
        .ok_or_else(unstarted)?
        .send((command, answer))
        .map_err(|_| unstarted())?;
    started.recv().map_err(|_| unstarted())?
}

#[cfg(not(target_os = "linux"))]
fn spawn(mut command: Command) -> std::io::Result<Child> {
    command.spawn()
}

/// The helper's descriptor that each file comes to it on, open, on Linux.
#[cfg(target_os = "linux")]
const CHANNEL: std::os::fd::RawFd = 3;

/// Between fork and exec: the helper's end of its channel, `fd`, as [`CHANNEL`], kept open
/// across exec.
#[cfg(target_os = "linux")]
fn hand_over(fd: std::os::fd::RawFd) -> std::io::Result<()> {
    use nix::libc;
    // SAFETY: each changes only this process's table of descriptors.
    let done = unsafe {
        if fd == CHANNEL {
            libc::fcntl(CHANNEL, libc::F_SETFD, 0)
        } else {
            libc::dup2(fd, CHANNEL)
        }
    };
    if done == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Hands the helper `file`, open, ahead of the request that reads it. Never waits: a helper that
/// has not taken the files before it, or has ended, takes no request.
#[cfg(target_os = "linux")]
fn send_file(
    channel: &std::os::unix::net::UnixStream,
    file: &std::fs::File,
) -> std::io::Result<()> {
    use nix::sys::socket::{ControlMessage, MsgFlags, UnixAddr, sendmsg};
    use std::os::fd::AsRawFd;
    let fds = [file.as_raw_fd()];
    sendmsg::<UnixAddr>(
        channel.as_raw_fd(),
        &[std::io::IoSlice::new(&[0])],
        &[ControlMessage::ScmRights(&fds)],
        MsgFlags::MSG_DONTWAIT | MsgFlags::MSG_NOSIGNAL,
        None,
    )?;
    Ok(())
}

impl Running {
    /// Linux: lets the helper's next file take [`Limits::cpu_seconds`] more CPU time than its
    /// files before it took, and ends it a second after that whatever it does with `SIGXCPU`. Set
    /// here, since the helper's filter refuses it any change to its own limits. `false` where
    /// that would raise its hard limit, which takes a privilege the program does not have.
    #[cfg(target_os = "linux")]
    fn give_cpu(&mut self, limits: &Limits) -> bool {
        let Some(seconds) = limits.cpu_seconds else {
            return true;
        };
        let fresh = std::mem::replace(&mut self.fresh, false);
        let pid = self.process.id();
        let Some((used, hard)) = cpu_spent(pid) else {
            return true;
        };
        match cpu_limits(used, seconds, hard, fresh) {
            Some(given) => {
                set_cpu(pid, given);
                self.soft = Some(given[0]);
                true
            }
            None => false,
        }
    }
}

/// The CPU limits, soft then hard, that let a helper that has used `used` seconds take `seconds`
/// more, and end it a second after; `None` where they would raise its hard limit, `hard`. One
/// given time for no file yet takes what its hard limit leaves it.
#[cfg(any(target_os = "linux", test))]
fn cpu_limits(used: u64, seconds: u64, hard: u64, fresh: bool) -> Option<[u64; 2]> {
    let soft = used.saturating_add(seconds);
    match soft.checked_add(1) {
        Some(end) if end <= hard => Some([soft, end]),
        _ if fresh => Some([soft.min(hard), hard]),
        _ => None,
    }
}

/// Linux: the CPU seconds the helper `pid` has used, rounded up, and its hard CPU limit. `pid` is
/// a child not yet waited for, so it is the helper's still, ended or not.
#[cfg(target_os = "linux")]
fn cpu_spent(pid: u32) -> Option<(u64, u64)> {
    use nix::libc;
    let pid = libc::pid_t::try_from(pid).ok()?;
    let mut clock: libc::clockid_t = 0;
    let mut used = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // As `struct rlimit64`: the soft limit, then the hard.
    let mut limit = [0u64; 2];
    // SAFETY: each call writes only to what it is handed, which outlives it.
    let read = unsafe {
        libc::clock_getcpuclockid(pid, &raw mut clock) == 0
            && libc::clock_gettime(clock, &raw mut used) == 0
            && libc::syscall(
                libc::SYS_prlimit64,
                pid,
                libc::RLIMIT_CPU,
                std::ptr::null::<u64>(),
                limit.as_mut_ptr(),
            ) == 0
    };
    read.then(|| (u64::try_from(used.tv_sec).unwrap_or(0) + 1, limit[1]))
}

/// Linux: the CPU time the helper `pid` used, once it has ended, read without reaping it, which
/// its `Child` does; `None` while it runs.
#[cfg(target_os = "linux")]
fn cpu_at_end(pid: u32) -> std::io::Result<Option<Duration>> {
    use nix::libc;
    let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: the kernel writes only to `info` and `usage`, which outlive the call.
    let r = unsafe {
        libc::syscall(
            libc::SYS_waitid,
            libc::P_PID,
            pid,
            info.as_mut_ptr(),
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            usage.as_mut_ptr(),
        )
    };
    if r != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: zeroed before the call, which writes both whole where a child ended.
    let (info, usage) = unsafe { (info.assume_init(), usage.assume_init()) };
    // SAFETY: an answer of `waitid`, whose pid is 0 where no child ended.
    if unsafe { info.si_pid() } == 0 {
        return Ok(None);
    }
    let time = |t: libc::timeval| {
        Duration::from_secs(u64::try_from(t.tv_sec).unwrap_or(0))
            + Duration::from_micros(u64::try_from(t.tv_usec).unwrap_or(0))
    };
    Ok(Some(time(usage.ru_utime) + time(usage.ru_stime)))
}

/// Linux: sets the CPU limits of the helper `pid`, soft then hard.
#[cfg(target_os = "linux")]
fn set_cpu(pid: u32, given: [u64; 2]) {
    use nix::libc;
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return;
    };
    // SAFETY: reads only `given`, which outlives the call.
    unsafe {
        libc::syscall(
            libc::SYS_prlimit64,
            pid,
            libc::RLIMIT_CPU,
            given.as_ptr(),
            std::ptr::null_mut::<u64>(),
        );
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.finish(false);
    }
}

/// Linux: the file a helper is first asked to read ([`trial_pdf`]), in memory alone.
#[cfg(target_os = "linux")]
fn trial_file() -> std::io::Result<std::fs::File> {
    use nix::libc;
    use std::os::fd::FromRawFd;
    // SAFETY: the name outlives the call, which only reads it, and makes a descriptor owned
    // below.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_memfd_create,
            c"bookmole-pdf-trial".as_ptr(),
            libc::MFD_CLOEXEC,
        )
    };
    let fd = i32::try_from(fd)
        .ok()
        .filter(|fd| *fd >= 0)
        .ok_or_else(std::io::Error::last_os_error)?;
    // SAFETY: made for this process just now, and held nowhere else.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    file.write_all(&trial_pdf()?)?;
    Ok(file)
}

/// What a helper is first asked to read: a page whose text, under a heading, is compressed and
/// inflates past where memory comes from mappings of its own; `/Info` states its title.
#[cfg(any(target_os = "linux", test))]
fn trial_pdf() -> std::io::Result<Vec<u8>> {
    // A heading is the page's largest text, larger than most of it.
    let mut text = format!(
        "BT /F1 24 Tf 72 700 Td ({TRIAL_HEADING}) Tj ET\n\
         BT /F1 10 Tf 72 660 Td (Miss Brooke had that kind of beauty which seems to be thrown \
         into relief by poor dress.) Tj ET\n"
    )
    .into_bytes();
    text.resize(text.len() + (1 << 20), b' ');
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(&text)?;
    let content = z.finish()?;
    let mut stream = format!(
        "<< /Length {} /Filter /FlateDecode >>\nstream\n",
        content.len()
    )
    .into_bytes();
    stream.extend_from_slice(&content);
    stream.extend_from_slice(b"\nendstream");
    let info = format!("<< /Title ({TRIAL_TITLE}) >>");
    let objects: [&[u8]; 6] = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
        &stream,
        info.as_bytes(),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut at = Vec::new();
    for (n, body) in (1..).zip(objects) {
        at.push(out.len());
        out.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let (xref, size) = (out.len(), at.len() + 1);
    out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for o in at {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {size} /Root 1 0 R /Info 6 0 R >>\nstartxref\n{xref}\n%%EOF\n")
            .as_bytes(),
    );
    Ok(out)
}

/// Whether `e` is what [`trial_pdf`] says of itself.
#[cfg(any(target_os = "linux", test))]
fn trial_read(e: &PdfEvidence) -> bool {
    [TRIAL_TITLE, TRIAL_HEADING]
        .iter()
        .all(|t| e.titles.iter().any(|said| said.as_str() == *t))
}

/// A program's helpers started by a command of the test's own, so a test can read through a
/// program that calls [`run_helper_if_asked`] and through ones that misbehave.
#[cfg(any(test, feature = "internals"))]
pub struct TestHelper(Helpers);

#[cfg(any(test, feature = "internals"))]
impl TestHelper {
    /// `command` names the program; the helper's argument and pipes are added to it. `limits`
    /// are the import helper's; the interactive helper has half their memory. No helper is first
    /// asked to read the program's own file, which one written for a test would not answer.
    pub fn new(command: impl Fn() -> Command + Send + Sync + 'static, limits: Limits) -> Self {
        TestHelper(Helpers::new(
            Arc::new(move || Ok(command())),
            limits,
            || true,
            false,
        ))
    }

    /// As [`TestHelper::new`], with each helper first asked to read the program's own file until
    /// one has, as a program's is.
    pub fn tried(command: impl Fn() -> Command + Send + Sync + 'static, limits: Limits) -> Self {
        TestHelper(Helpers::new(
            Arc::new(move || Ok(command())),
            limits,
            || true,
            true,
        ))
    }

    /// Reads in this process, as a program that never called [`run_helper_if_asked`] does.
    pub fn in_process() -> Self {
        TestHelper(Helpers::new(
            Arc::new(|| Err("no program")),
            Limits::default(),
            || false,
            false,
        ))
    }

    pub fn info(&self, path: &Path, reads: &Operation) -> (Result<PdfInfo>, Route) {
        let (read, route) = self.0.of(reads).info(path, reads);
        (read.map_err(|d| info_failed(path, &d)), route)
    }

    /// Why the file cannot be read, as [`TestHelper::info`] finds it.
    pub fn refusal(&self, path: &Path, reads: &Operation) -> (Option<Diagnostic>, Route) {
        let (read, route) = self.0.of(reads).info(path, reads);
        (read.err(), route)
    }

    pub fn identity(
        &self,
        path: &Path,
        reads: &Operation,
    ) -> (
        std::result::Result<(PdfInfo, PdfEvidence), Diagnostic>,
        Route,
    ) {
        self.0.of(reads).identity(path, reads)
    }

    /// The evidence of [`TestHelper::identity`].
    pub fn evidence(
        &self,
        path: &Path,
        reads: &Operation,
    ) -> (std::result::Result<PdfEvidence, Diagnostic>, Route) {
        let (read, route) = self.identity(path, reads);
        (read.map(|(_, evidence)| evidence), route)
    }

    pub fn marks(
        &self,
        path: &Path,
        reads: &Operation,
    ) -> (std::result::Result<PdfScan, Diagnostic>, Route) {
        self.0.of(reads).marks(path, reads)
    }

    /// What a helper tried in the folder `dir` that it must not be able to do, and how each went.
    #[cfg(feature = "internals")]
    pub fn probe(&self, dir: &Path) -> (Option<Vec<Attempt>>, Route) {
        let Ok(folder) = Pdf::folder(dir) else {
            return (None, Route::Here);
        };
        self.0
            .batch
            .read(&folder, &Operation::batch(), Read::Probe, |b| match b {
                Body::Probe(attempts) => Some(attempts),
                _ => None,
            })
    }

    /// How a helper stops on a fault off any stack's guard, made while it reads `path`.
    #[cfg(feature = "internals")]
    pub fn fault(&self, path: &Path) -> Route {
        let Ok(pdf) = Pdf::open(path) else {
            return Route::Here;
        };
        self.0
            .batch
            .read(&pdf, &Operation::batch(), Read::Fault, |_| None::<()>)
            .1
    }

    /// What of its sandbox the last helper started said it was not held to; `None` where it was
    /// held to all of it, or none has started.
    pub fn unsandboxed(&self) -> Option<String> {
        lock(&self.0.batch.shared).unsandboxed.clone()
    }

    /// The process of the import helper running now, if one is.
    pub fn pid(&self) -> Option<u32> {
        Some(self.0.batch.pid.load(Relaxed)).filter(|p| *p != 0)
    }

    /// Ends its helpers that are not reading, as [`end_helpers`] does a program's.
    pub fn end_idle(&self) {
        self.0.batch.end_idle();
        self.0.interactive.end_idle();
    }

    /// The process of the interactive helper running now, if one is.
    pub fn interactive_pid(&self) -> Option<u32> {
        Some(self.0.interactive.pid.load(Relaxed)).filter(|p| *p != 0)
    }
}

#[cfg(test)]
mod tests;
