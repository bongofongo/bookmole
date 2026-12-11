//! The helper's side: bounds itself and gives up what it never needs, then answers one request
//! at a time until its input ends or it has waited too long for the next.

use std::io::{BufRead, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::wire::{Answer, Body, Read, Request, Setup};
use super::{EXIT_DEADLINE, EXIT_GARBLED};

/// Serves the program on stdin and stdout; the exit code.
pub(crate) fn serve() -> i32 {
    // A panic is caught where the file is read; nothing is printed for it.
    std::panic::set_hook(Box::new(|_| {}));
    no_core_dumps();
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    if writeln!(output, "{}", super::handshake())
        .and_then(|()| output.flush())
        .is_err()
    {
        return 0;
    }
    let setup = match line(&mut input) {
        Some(l) => match serde_json::from_slice::<Setup>(&l) {
            Ok(s) => s,
            Err(_) => return EXIT_GARBLED,
        },
        None => return 0,
    };
    bound_memory(&setup);
    // Before the watch's thread starts, which then holds to it too.
    let missing = super::sandbox::enter();
    let watch = Watch::start(&setup);
    let ready = if missing.is_empty() {
        "ready".to_string()
    } else {
        format!("ready without {}", missing.join(", "))
    };
    if writeln!(output, "{ready}")
        .and_then(|()| output.flush())
        .is_err()
    {
        return 0;
    }
    loop {
        watch.idle();
        let Some(l) = line(&mut input) else {
            return 0;
        };
        let Ok(request) = serde_json::from_slice::<Request>(&l) else {
            return EXIT_GARBLED;
        };
        if writeln!(output, "ack {}", request.id)
            .and_then(|()| output.flush())
            .is_err()
        {
            return 0;
        }
        watch.reading();
        bound_cpu(&setup);
        let answer = Answer {
            id: request.id,
            body: body(request.read, &request.path.path()),
        };
        if serde_json::to_writer(&mut output, &answer).is_err()
            || output.write_all(b"\n").is_err()
            || output.flush().is_err()
        {
            return 0;
        }
    }
}

fn body(read: Read, path: &std::path::Path) -> Body {
    // The helper's heap cap bounds what a document holds.
    match read {
        Read::Info => Body::Info(
            crate::pdf::info_here(path, None)
                .map(Into::into)
                .map_err(Into::into),
        ),
        Read::Identity => Body::Identity(
            crate::pdf::identity_here(path, None)
                .map(Into::into)
                .map_err(Into::into),
        ),
        Read::Marks => Body::Marks(
            crate::preview::marks_here(path, None)
                .map(Into::into)
                .map_err(Into::into),
        ),
        #[cfg(feature = "internals")]
        Read::Probe => Body::Probe(probe(path)),
    }
}

/// Tries what a helper must not be able to do, in the folder `dir`; how each went.
#[cfg(feature = "internals")]
fn probe(dir: &std::path::Path) -> Vec<super::wire::Attempt> {
    let outcome = |r: std::io::Result<()>| r.err().map(|e| e.to_string());
    let port = || -> std::io::Result<u16> {
        let text = std::fs::read_to_string(dir.join("port"))?;
        text.trim().parse().map_err(std::io::Error::other)
    };
    let connect = port().and_then(|p| std::net::TcpStream::connect(("127.0.0.1", p)).map(drop));
    let thread = std::thread::Builder::new()
        .spawn(|| ())
        .and_then(|t| t.join().map_err(|_| std::io::Error::other("it panicked")));
    [
        ("write", std::fs::write(dir.join("written"), b"Middlemarch")),
        ("connect", connect),
        (
            "socket",
            std::net::UdpSocket::bind(("127.0.0.1", 0)).map(drop),
        ),
        (
            "exec",
            std::process::Command::new("/bin/true").status().map(drop),
        ),
        ("thread", thread),
    ]
    .into_iter()
    .map(|(act, r)| super::wire::Attempt {
        act: act.into(),
        refused: outcome(r),
    })
    .collect()
}

/// One line of the program's, without its newline; `None` at the end of input, on a read
/// error, or past the longest line a request takes.
fn line(input: &mut impl BufRead) -> Option<Vec<u8>> {
    let mut l = Vec::new();
    let n = std::io::Read::take(&mut *input, super::MAX_REQUEST_BYTES as u64 + 1)
        .read_until(b'\n', &mut l)
        .ok()?;
    if n == 0 || l.pop() != Some(b'\n') {
        return None;
    }
    Some(l)
}

fn bound_memory(setup: &Setup) {
    // Counting even with no cap, so memory the system refuses ends the helper with its own code.
    super::alloc::cap(setup.heap_bytes.unwrap_or(u64::MAX));
    #[cfg(target_os = "linux")]
    if let Some(bytes) = setup.address_space_bytes {
        use nix::sys::resource::{Resource, getrlimit, setrlimit};
        let hard = getrlimit(Resource::RLIMIT_AS).map_or(bytes, |(_, hard)| hard);
        let v = bytes.min(hard);
        let _ = setrlimit(Resource::RLIMIT_AS, v, v);
    }
}

/// Unix: the next file may take `cpu_seconds` more than every file before it took.
fn bound_cpu(setup: &Setup) {
    #[cfg(unix)]
    if let Some(seconds) = setup.cpu_seconds {
        use nix::sys::resource::{Resource, UsageWho, getrlimit, getrusage, setrlimit};
        let Ok(usage) = getrusage(UsageWho::RUSAGE_SELF) else {
            return;
        };
        let used = usage.user_time().tv_sec() + usage.system_time().tv_sec() + 1;
        let soft = u64::try_from(used).unwrap_or(0).saturating_add(seconds);
        let hard = getrlimit(Resource::RLIMIT_CPU).map_or(soft, |(_, hard)| hard);
        let _ = setrlimit(Resource::RLIMIT_CPU, soft.min(hard), hard);
    }
    #[cfg(not(unix))]
    let _ = setup;
}

/// A helper ended by a limit leaves no core file behind.
fn no_core_dumps() {
    #[cfg(unix)]
    {
        use nix::sys::resource::{Resource, setrlimit};
        let _ = setrlimit(Resource::RLIMIT_CORE, 0, 0);
    }
    // A core pattern that pipes to a crash reporter ignores RLIMIT_CORE.
    #[cfg(target_os = "linux")]
    let _ = nix::sys::prctl::set_dumpable(false);
}

enum Phase {
    Idle { since: Instant },
    Reading { since: Instant },
}

/// A thread that ends the helper when one file takes past its deadline, which holds even where
/// the program is gone, and when no request has come for a while.
struct Watch {
    phase: Arc<(Mutex<Phase>, Condvar)>,
}

impl Watch {
    fn start(setup: &Setup) -> Watch {
        let phase = Arc::new((
            Mutex::new(Phase::Idle {
                since: Instant::now(),
            }),
            Condvar::new(),
        ));
        let deadline = setup.deadline_ms.map(Duration::from_millis);
        let idle = Duration::from_millis(setup.idle_ms);
        let watched = Arc::clone(&phase);
        let started = std::thread::Builder::new()
            .name("pdf-helper-watch".into())
            .stack_size(64 * 1024)
            .spawn(move || watch(&watched, deadline, idle));
        if started.is_err() {
            std::process::exit(0);
        }
        Watch { phase }
    }

    fn set(&self, p: Phase) {
        let (lock, cv) = &*self.phase;
        *lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = p;
        cv.notify_one();
    }

    fn idle(&self) {
        self.set(Phase::Idle {
            since: Instant::now(),
        });
    }

    fn reading(&self) {
        self.set(Phase::Reading {
            since: Instant::now(),
        });
    }
}

/// Ends the helper while its reading may still be running: on Unix without running anything
/// more in this process.
fn leave(code: i32) -> ! {
    #[cfg(unix)]
    super::alloc::end(code);
    #[cfg(not(unix))]
    std::process::exit(code);
}

fn watch(phase: &(Mutex<Phase>, Condvar), deadline: Option<Duration>, idle: Duration) {
    let (lock, cv) = phase;
    let mut p = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    loop {
        let (end, code) = match *p {
            Phase::Idle { since } => (Some(since + idle), 0),
            Phase::Reading { since } => (deadline.map(|d| since + d), EXIT_DEADLINE),
        };
        let wait = match end {
            Some(end) => {
                let now = Instant::now();
                if now >= end {
                    leave(code);
                }
                end - now
            }
            None => Duration::from_secs(3600),
        };
        p = cv
            .wait_timeout(p, wait)
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0;
    }
}
