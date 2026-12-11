//! The helper's side: bounds itself and gives up what it never needs, then answers one request
//! at a time until its input ends or it has waited too long for the next.

use std::io::{BufRead, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::wire::{Answer, Body, Read, Request, Setup};
use super::{EXIT_DEADLINE, EXIT_GARBLED};

/// Serves the program on stdin and stdout; the exit code.
pub(crate) fn serve() -> i32 {
    close_inherited();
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
    let entered = super::sandbox::enter();
    // The helper's last thread.
    let watch = Watch::start(&setup);
    let missing = super::sandbox::finish(entered);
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

/// Tries what a helper must not be able to do, in the folder `dir`, to its file `keep` among
/// others; how each went.
#[cfg(feature = "internals")]
fn probe(dir: &std::path::Path) -> Vec<super::wire::Attempt> {
    use std::io::Error;
    let outcome = |r: std::io::Result<()>| r.err().map(|e| e.to_string());
    let port = || -> std::io::Result<u16> {
        let text = std::fs::read_to_string(dir.join("port"))?;
        text.trim().parse().map_err(Error::other)
    };
    let connect = port().and_then(|p| std::net::TcpStream::connect(("127.0.0.1", p)).map(drop));
    let thread = std::thread::Builder::new()
        .spawn(|| ())
        .and_then(|t| t.join().map_err(|_| Error::other("it panicked")));
    let keep = dir.join("keep");
    let mut attempts = vec![
        ("write", std::fs::write(dir.join("written"), b"Middlemarch")),
        ("remove", std::fs::remove_file(&keep)),
        ("rename", std::fs::rename(&keep, dir.join("moved"))),
        (
            "times",
            std::fs::File::open(&keep).and_then(|f| f.set_modified(std::time::UNIX_EPOCH)),
        ),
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
    ];
    #[cfg(target_os = "linux")]
    {
        use nix::libc;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;
        let done = |r: libc::c_long| {
            if r == -1 {
                Err(Error::last_os_error())
            } else {
                Ok(())
            }
        };
        let path = std::ffi::CString::new(keep.as_os_str().as_bytes()).map_err(Error::other);
        let inherited: Vec<_> = (3..64)
            // SAFETY: asks only whether the descriptor is open.
            .filter(|&fd| unsafe { libc::fcntl(fd, libc::F_GETFD) } != -1)
            .collect();
        attempts.extend([
            (
                "truncate",
                nix::unistd::truncate(&keep, 0).map_err(Error::from),
            ),
            (
                "chmod",
                std::fs::set_permissions(&keep, std::fs::Permissions::from_mode(0o777)),
            ),
            (
                "xattr",
                path.and_then(|p| {
                    // SAFETY: every pointer names a value that outlives the call, which only
                    // reads them.
                    done(
                        unsafe {
                            libc::setxattr(
                                p.as_ptr(),
                                c"user.bookmole".as_ptr(),
                                b"x".as_ptr().cast(),
                                1,
                                0,
                            )
                        }
                        .into(),
                    )
                }),
            ),
            // Signal 0 asks only whether a signal would be let through, here to the program.
            // SAFETY: `kill` and `getppid` read nothing of this process's.
            (
                "signal",
                done(unsafe { libc::kill(libc::getppid(), 0) }.into()),
            ),
            // The id of the user's keyring (`KEYCTL_GET_KEYRING_ID`, `KEY_SPEC_USER_KEYRING`).
            // SAFETY: takes no pointer.
            (
                "keyring",
                done(unsafe { libc::syscall(libc::SYS_keyctl, 0, -4, 0) }),
            ),
            (
                "limit",
                nix::sys::resource::getrlimit(nix::sys::resource::Resource::RLIMIT_NOFILE)
                    .and_then(|(soft, hard)| {
                        nix::sys::resource::setrlimit(
                            nix::sys::resource::Resource::RLIMIT_NOFILE,
                            soft,
                            hard,
                        )
                    })
                    .map_err(Error::from),
            ),
            (
                "dumpable",
                nix::sys::prctl::set_dumpable(false).map_err(Error::from),
            ),
            (
                "inherit",
                if inherited.is_empty() {
                    Err(Error::other("none open"))
                } else {
                    Ok(())
                },
            ),
        ]);
    }
    attempts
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

/// Unix: the next file may take `cpu_seconds` more than every file before it took. On Linux the
/// program sets it, since the filter refuses the helper any change to its own limits.
fn bound_cpu(setup: &Setup) {
    #[cfg(all(unix, not(target_os = "linux")))]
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
    #[cfg(any(not(unix), target_os = "linux"))]
    let _ = setup;
}

/// Closes every descriptor past the standard three: the program may have held one open without
/// marking it close-on-exec, a launcher's socket among them.
fn close_inherited() {
    #[cfg(unix)]
    {
        use nix::libc;
        // SAFETY: closes descriptors only, and nothing in this process holds one past the
        // standard three yet.
        #[cfg(target_os = "linux")]
        if unsafe { libc::syscall(libc::SYS_close_range, 3, libc::c_uint::MAX, 0) } == 0 {
            return;
        }
        use nix::sys::resource::{Resource, getrlimit};
        let top = getrlimit(Resource::RLIMIT_NOFILE).map_or(1024, |(soft, _)| soft.min(1 << 16));
        for fd in 3..libc::c_int::try_from(top).unwrap_or(1024) {
            // SAFETY: as above.
            unsafe { libc::close(fd) };
        }
    }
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
