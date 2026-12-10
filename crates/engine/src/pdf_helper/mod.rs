//! PDFs are read in a helper: a child process of this same program, started with
//! [`HELPER_ARG`], which bounds itself before it reads anything. A file that would make the
//! reading take too much memory or time ends the helper, not the program, and is refused as too
//! complex to read; the file is still added to the library, as any unreadable one is. One helper
//! reads file after file until a file ends it or it has been idle for [`IDLE_EXIT`], so an import
//! of many papers starts it once.
//!
//! Every program that links the engine calls [`run_helper_if_asked`] first thing in `main`.
//! Started as a helper, the call serves and never returns; otherwise it returns, and the program
//! may start helpers. A program that never calls it reads PDFs in its own process, saying so
//! once in the log, rather than start a copy of itself that would not answer.
//!
//! What bounds a helper ([`Limits::default`]):
//! - Heap, on every platform: the helper counts the bytes it asks for and ends itself past
//!   [`HEAP_LIMIT`]. macOS enforces no address-space limit, so there this is the memory bound.
//! - Address space, Linux: `RLIMIT_AS` at the heap cap and [`ADDRESS_SPACE_SLACK`] for the
//!   program's own mappings and the allocator's slack: a firm bound under the count.
//! - CPU time, Linux and macOS: `RLIMIT_CPU`, raised before each file to what the files before it
//!   used and [`FILE_TIMEOUT`] more.
//! - Wall-clock time, everywhere: this process kills a helper that has not answered within
//!   [`FILE_TIMEOUT`], and the helper ends itself [`GRACE`] after that, should this process be
//!   gone.
//! - Windows has the heap count and both clocks; no system memory limit (Job Object) yet.
//!
//! The reading's own caps, on the file's size ([`file_limit`]) and on the memory it reckons,
//! before lopdf parses the file, that the reading would take ([`reckoned_limit`]), are loose in a
//! helper, whose limits are the bound, and strict where a PDF is read without one.
//!
//! A helper that does not start, or does not answer as one within [`START_TIMEOUT`], leaves PDFs
//! read in this process, with a warning logged, until [`RETRY_AFTER`] has passed. Where a program
//! cannot start another (iOS and its siblings, Android), PDFs are read in-process only, chosen at
//! compile time.

mod alloc;
mod child;
mod wire;

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
use std::time::{Duration, Instant};

use crate::diagnostic::{Diagnostic, ErrorClass};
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

/// Most heap a helper holds at once.
pub const HEAP_LIMIT: u64 = 1 << 30;
/// Linux: a helper's address space past [`HEAP_LIMIT`].
pub const ADDRESS_SPACE_SLACK: u64 = 512 << 20;
/// Largest PDF read where no helper bounds the reading.
pub const FILE_LIMIT_HERE: u64 = 64 << 20;
/// Largest PDF read in a helper.
pub const FILE_LIMIT_IN_HELPER: u64 = 256 << 20;
/// Most memory a reading may be reckoned, before lopdf parses the file, to take where no helper
/// bounds it: the reckoning is then the only memory bound, so it is strict.
pub const RECKONED_LIMIT_HERE: u64 = 768 << 20;
/// The same in a helper, where [`HEAP_LIMIT`] is the bound. The reckoning over-counts real
/// papers' peaks by up to two and a half times, so past this a file would end the helper anyway.
pub const RECKONED_LIMIT_IN_HELPER: u64 = HEAP_LIMIT * 5 / 2;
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
/// Longest line a helper reads from the program.
const MAX_REQUEST_BYTES: usize = 64 << 10;
/// How long PDFs are read in this process after a helper did not start.
pub const RETRY_AFTER: Duration = Duration::from_secs(60);

/// A helper's exit code: it held more than its heap cap.
pub const EXIT_HEAP: i32 = 70;
/// A helper's exit code: the system refused it memory (its address-space limit).
pub const EXIT_SYSTEM_MEMORY: i32 = 71;
/// A helper's exit code: one file took past its deadline.
pub const EXIT_DEADLINE: i32 = 72;
/// A helper's exit code: the program sent what it cannot read.
pub const EXIT_GARBLED: i32 = 73;

const TOO_COMPLEX: &str = "too complex to read";

/// Set by [`run_helper_if_asked`]: this program answers as a helper when started as one.
static ARMED: AtomicBool = AtomicBool::new(false);
/// Set when this process is a helper.
static IN_HELPER: AtomicBool = AtomicBool::new(false);

/// The largest PDF this process reads: [`FILE_LIMIT_IN_HELPER`] in a helper,
/// [`FILE_LIMIT_HERE`] anywhere else.
pub fn file_limit() -> u64 {
    if IN_HELPER.load(Relaxed) {
        FILE_LIMIT_IN_HELPER
    } else {
        FILE_LIMIT_HERE
    }
}

/// The most memory a reading of a PDF in this process may be reckoned to take before it is
/// refused: [`RECKONED_LIMIT_IN_HELPER`] in a helper, [`RECKONED_LIMIT_HERE`] anywhere else.
pub fn reckoned_limit() -> u64 {
    if IN_HELPER.load(Relaxed) {
        RECKONED_LIMIT_IN_HELPER
    } else {
        RECKONED_LIMIT_HERE
    }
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
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            heap_bytes: Some(HEAP_LIMIT),
            address_space_bytes: Some(HEAP_LIMIT + ADDRESS_SPACE_SLACK),
            cpu_seconds: Some((FILE_TIMEOUT + GRACE).as_secs()),
            helper_deadline: Some(FILE_TIMEOUT + GRACE),
            file_timeout: FILE_TIMEOUT,
            start_timeout: START_TIMEOUT,
            idle_exit: IDLE_EXIT,
            max_answer_bytes: MAX_ANSWER_BYTES,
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
    /// In a helper, which stopped on it: the file is refused as too complex to read.
    Refused(Stop),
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
    /// Its answer was longer than [`Limits::max_answer_bytes`].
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

/// [`crate::pdf::pdf_info`], read in a helper.
pub(crate) fn info(path: &Path) -> Result<PdfInfo> {
    global().info(path).0
}

/// [`crate::pdf::pdf_evidence`], read in a helper.
pub(crate) fn evidence(path: &Path) -> std::result::Result<PdfEvidence, Diagnostic> {
    global().evidence(path).0
}

/// [`crate::preview::scan_pdf_annotations`], read in a helper.
pub(crate) fn marks(path: &Path) -> std::result::Result<PdfScan, Diagnostic> {
    global().marks(path).0
}

/// [`crate::preview::pdf_refusal`], read in a helper.
pub(crate) fn refusal(path: &Path) -> Option<Diagnostic> {
    global().refusal(path).0
}

fn global() -> &'static Helper {
    static GLOBAL: OnceLock<Helper> = OnceLock::new();
    GLOBAL.get_or_init(|| {
        Helper::new(Box::new(this_program), Limits::default(), || {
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

type Launch = Box<dyn Fn() -> Option<Command> + Send + Sync>;

pub(crate) struct Helper {
    launch: Launch,
    limits: Limits,
    armed: fn() -> bool,
    state: Mutex<State>,
    pid: AtomicU32,
}

#[derive(Default)]
struct State {
    running: Option<Running>,
    last_id: u64,
    /// When a helper last failed to start or answer.
    unavailable: Option<Instant>,
    said_unarmed: bool,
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
    fn new(launch: Launch, limits: Limits, armed: fn() -> bool) -> Helper {
        Helper {
            launch,
            limits,
            armed,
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
            None => Err(TOO_COMPLEX.into()),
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
            None => Err(too_complex(path)),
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
            None => Err(too_complex(path)),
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
            None => Some(too_complex(path)),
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
        let mut state = lock(&self.state);
        if !SPAWNS || !(self.armed)() {
            if !state.said_unarmed {
                state.said_unarmed = true;
                tracing::warn!(
                    "PDFs are read in this process, without a helper's limits: the program does \
                     not call run_helper_if_asked first in main"
                );
            }
            return (None, Route::Here);
        }
        if state.unavailable.is_some_and(|t| t.elapsed() < RETRY_AFTER) {
            return (None, Route::Here);
        }
        let full = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        // Twice: a helper kept from an earlier file may have ended while idle.
        for _ in 0..2 {
            let mut running = match state.running.take() {
                Some(r) => r,
                None => match self.start() {
                    Ok(r) => r,
                    Err(why) => {
                        tracing::warn!(
                            why,
                            "PDFs are read in this process: the PDF helper did not start"
                        );
                        state.unavailable = Some(Instant::now());
                        return (None, Route::Here);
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
                    tracing::info!(
                        ?stop,
                        "the PDF helper stopped on a file, which is refused as too complex to read"
                    );
                    return (None, Route::Refused(stop));
                }
            }
        }
        tracing::warn!("PDFs are read in this process: the PDF helper does not take requests");
        state.unavailable = Some(Instant::now());
        (None, Route::Here)
    }

    fn start(&self) -> std::result::Result<Running, &'static str> {
        let mut command = (self.launch)().ok_or("this program's file is unknown")?;
        command
            .arg(HELPER_ARG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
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
        let (tx, lines) = mpsc::channel();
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

fn too_complex(path: &Path) -> Diagnostic {
    Diagnostic::pdf_unreadable(path.to_path_buf(), ErrorClass::Other, TOO_COMPLEX)
}

enum Line {
    Text(Vec<u8>),
    TooLong,
    End,
}

/// Each line of a helper's output, without its newline, until it ends or writes a line longer
/// than `max`.
fn read_lines(out: ChildStdout, tx: &mpsc::Sender<Line>, max: usize) {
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

/// A helper started by a command of the test's own, so a test can read through a program that
/// calls [`run_helper_if_asked`] and through ones that misbehave.
#[cfg(any(test, feature = "internals"))]
pub struct TestHelper(Helper);

#[cfg(any(test, feature = "internals"))]
impl TestHelper {
    /// `command` names the program; the helper's argument and pipes are added to it.
    pub fn new(command: impl Fn() -> Command + Send + Sync + 'static, limits: Limits) -> Self {
        TestHelper(Helper::new(
            Box::new(move || Some(command())),
            limits,
            || true,
        ))
    }

    /// Reads in this process, as a program that never called [`run_helper_if_asked`] does.
    pub fn in_process() -> Self {
        TestHelper(Helper::new(Box::new(|| None), Limits::default(), || false))
    }

    pub fn info(&self, path: &Path) -> (Result<PdfInfo>, Route) {
        self.0.info(path)
    }

    pub fn evidence(&self, path: &Path) -> (std::result::Result<PdfEvidence, Diagnostic>, Route) {
        self.0.evidence(path)
    }

    pub fn marks(&self, path: &Path) -> (std::result::Result<PdfScan, Diagnostic>, Route) {
        self.0.marks(path)
    }

    pub fn refusal(&self, path: &Path) -> (Option<Diagnostic>, Route) {
        self.0.refusal(path)
    }

    /// The process of the helper running now, if one is.
    pub fn pid(&self) -> Option<u32> {
        Some(self.0.pid.load(Relaxed)).filter(|p| *p != 0)
    }
}

#[cfg(test)]
mod tests;
