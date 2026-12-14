//! `bookmole sync`: turning sync on, syncing, the library's devices, and leaving. A recovery code
//! never comes in as an argument, where shell history and the process list would keep it, and goes
//! out on stdout alone. An entitlement token is never printed.

use std::io::{BufRead, IsTerminal};

use anyhow::{Result, anyhow, bail};
use bookmole::{
    BooksAlike, DeviceProof, DuplicateKind, Engine, EngineError, HostedLink, HostedLinkStage,
    HostedLinkStatus, NoteFileNotice, NoteFileNoticeKind, PossibleDuplicates, ReadingsAlike,
    SecretsKept, SyncDevices, SyncDue, SyncError, SyncFeature, SyncLibraryStatus, SyncOutcome,
    SyncRemoval, SyncRow, SyncRowPlace, SyncRowTooLarge, SyncSchedule, SyncStatus, UnwrittenReason,
};
use bookmole::{SyncNotice, SyncNoticeMark, SyncStops, SyncTold};
use clap::{Subcommand, ValueEnum};

use crate::prompt;

#[derive(Subcommand)]
pub enum SyncCmd {
    /// Whether this library syncs, and with what
    Status,
    /// Make a synced library on a sync server from this one, and print its recovery code
    ///
    /// The recovery code is all that goes to stdout. It is the only way to join another device,
    /// and whoever has it has the library.
    Create {
        /// The server's address: https://host[:port] (http:// is accepted too)
        server: String,
        /// What to call this device in `sync status` and `sync devices` [default: this
        /// computer's name]
        #[arg(long)]
        label: Option<String>,
        /// Create with an entitlement token from the sync service, for a server that requires
        /// one. The token is read as `sync join` reads a recovery code, never as an argument; it
        /// is sent to the server alone, never stored or printed. After a lost answer or a refused
        /// token, run the same command again: nothing is registered twice
        #[arg(long)]
        entitlement: bool,
    },
    /// Join this library to a synced library, with its recovery code
    ///
    /// The code is read from a hidden prompt, or from the first line of stdin when that is not a
    /// terminal; it is never an argument. Every book here is kept and joins the library.
    Join {
        /// The server's address: https://host[:port] (http:// is accepted too)
        server: String,
        /// What to call this device in `sync status` and `sync devices` [default: this
        /// computer's name]
        #[arg(long)]
        label: Option<String>,
    },
    /// Make a hosted library from this one, paid by a subscription on the Bookmole site, and
    /// print its recovery code
    ///
    /// Prints a code and a page of the site; open the page in a browser, sign in, type the code
    /// and choose the subscription that pays. This waits until that is done, refused or expired,
    /// then creates the library. A library that already syncs with the hosted server is linked as
    /// it is, as when the site no longer accepts its earlier link.
    Link {
        /// What to call this device on the site, in `sync status` and in `sync devices`
        /// [default: this computer's name]
        #[arg(long)]
        label: Option<String>,
        /// The site's address [default: https://bookmole.app]
        #[arg(long)]
        site: Option<String>,
        /// The hosted sync server's address [default: https://sync.bookmole.app]
        #[arg(long)]
        server: Option<String>,
        /// Only finish a link already confirmed on the site, as after a failure once it was
        #[arg(long)]
        finish: bool,
        /// Make this hosted library anew instead, as after the hosted server deleted it: a new
        /// library is linked to the subscription you confirm, created, and this one moves to it,
        /// as `sync remake` moves one; its recovery code is printed for `sync follow`
        #[arg(long, conflicts_with = "server")]
        remake: bool,
        /// With `--remake`: make it anew even though the server still serves it
        #[arg(long, requires = "remake")]
        force: bool,
        /// Drop a link under way instead, with the credentials it stored while sync is off;
        /// nothing is sent to the site
        #[arg(long, conflicts_with_all = ["finish", "label", "site", "server", "remake"])]
        abandon: bool,
    },
    /// What the sync server says of the library: whether its subscription is current, and the
    /// file storage it counts
    ServerStatus,
    /// Renew a lapsed library: through this device's link to the Bookmole site, or else with a
    /// new entitlement token from the sync service
    ///
    /// A token is read from a hidden prompt, or from the first line of stdin when that is not a
    /// terminal; it is never an argument, and never stored or printed.
    Renew {
        /// Read a token even where this device is linked to the site
        #[arg(long)]
        token: bool,
    },
    /// The library's devices, by name; or rename or remove one
    Devices {
        #[command(subcommand)]
        cmd: Option<DevicesCmd>,
    },
    /// Make a new synced library from this one, as after the server deleted the one it synced
    /// with, and print its recovery code
    ///
    /// Every book keeps its identity: the other devices follow the new library with `sync
    /// follow`, and each keeps one copy of every book. Everything here goes to the new library at
    /// the next `sync now`, with what the deleted library never took. After a failure, run the
    /// same command again: it makes the same library and registers nothing twice. A hosted
    /// library is made anew through its site: `sync link --remake`.
    Remake {
        /// The server's address: https://host[:port] (http:// is accepted too)
        server: String,
        /// What to call this device in `sync status` and `sync devices` [default: this
        /// computer's name]
        #[arg(long)]
        label: Option<String>,
        /// Make it with an entitlement token from the sync service, for a server that requires
        /// one; read as `sync create --entitlement` reads it
        #[arg(long)]
        entitlement: bool,
        /// Make it anew even though the server still serves the library this device syncs with,
        /// which leaves the devices that sync with it behind
        #[arg(long)]
        force: bool,
    },
    /// Follow a library another device made with `sync remake` from the one both synced with
    ///
    /// The recovery code is read as `sync join` reads it. Unlike `sync join`, nothing is doubled:
    /// every book keeps its identity. Everything here goes to the new library at the next `sync
    /// now`, with what the old library never took.
    Follow {
        /// The server's address: https://host[:port] (http:// is accepted too)
        server: String,
        /// What to call this device in `sync status` and `sync devices` [default: this
        /// computer's name]
        #[arg(long)]
        label: Option<String>,
    },
    /// Bring this device back after it was removed from the library; what was written here
    /// meanwhile is sent by the next `sync now`
    ///
    /// The recovery code is read as `sync join` reads it.
    Rejoin,
    /// Send what changed here and bring in what changed on other devices
    Now {
        /// Leave covers that changed on other devices for a later sync to fetch
        #[arg(long)]
        no_cover: bool,
    },
    /// List the files in the vault that sync kept or left rather than write over or remove
    ///
    /// A note's file that held your edit when another device's text arrived (that text is
    /// beside it as a `.conflict.md` copy), the old file of a note moved on another device, and
    /// the file of a note deleted on another device. Each is listed until the file it names is
    /// gone (for a conflict, the copy), or until dismissed. Nothing is changed.
    Notes {
        /// Stop listing this notice; its files stay as they are
        #[arg(long, value_name = "ID")]
        dismiss: Option<i64>,
    },
    /// What syncs on this device told that you have not seen, newest first
    ///
    /// Conflicts, a copied data directory, notes refused or not written, files that stopped:
    /// what a sync that ran on its own told with no one reading. Each is listed until marked
    /// seen, the newest 200 of each kind. What still stands (an update needed, files stopped)
    /// is in `sync status`.
    Unseen {
        /// Mark what is listed as seen, after listing it
        #[arg(long)]
        mark_seen: bool,
    },
    /// Whether this device syncs on its own, or turn that on or off
    ///
    /// On (the default), the app and `bookmoled` sync when the engine says one is due: soon after
    /// changes here, every 15 minutes otherwise. Off, this device syncs only when asked. The
    /// setting is this device's alone.
    Auto {
        /// on or off; without it, prints the setting
        state: Option<OnOff>,
    },
    /// Print the recovery code of the library this one syncs with
    RecoveryCode,
    /// Stop syncing on this device; every book, note and highlight here stays
    Leave {
        /// Skip the confirmation prompt
        #[arg(long)]
        yes: bool,
    },
    /// List what may be one thing recorded twice, as after joining a library this one also held
    ///
    /// Copies of one book of the same form and tenure; readings of one book finished on one day,
    /// or put down having begun on one day; books without an ISBN under one title and author, or
    /// one Open Library or Google Books id; books sharing a DOI or arXiv id that were not made
    /// one. Groups marked with `sync not-duplicates` are left out. Nothing is changed.
    Duplicates {
        /// List the groups marked as not duplicates instead
        #[arg(long)]
        marked: bool,
    },
    /// Mark rows that look alike as two or more things, not one recorded twice
    ///
    /// Every two of the ids are marked, and the marks sync. A group every two of whose rows are
    /// marked leaves `sync duplicates` on every device until another row joins it.
    NotDuplicates {
        /// What the ids name
        kind: Kind,
        /// Two or more ids, as `sync duplicates` lists them
        #[arg(required = true, num_args = 2..)]
        ids: Vec<i64>,
        /// Take back the marks between these instead
        #[arg(long)]
        undo: bool,
    },
    /// Fold two copies of a book into one (places, highlights and notes move), as `merge` folds
    /// two books
    MergeCopies {
        /// The duplicate: its details fill only what the kept copy lacks
        duplicate: i64,
        /// The copy whose details to keep
        keep: i64,
        /// Skip the confirmation prompt
        #[arg(long)]
        yes: bool,
    },
    /// Fold two readings of a book into one (highlights, notes and logged days move), as `merge`
    /// folds two books
    MergeReadings {
        /// The duplicate: its page and device details fill only what the kept reading lacks
        duplicate: i64,
        /// The reading whose status, finish and reflection to keep
        keep: i64,
        /// Skip the confirmation prompt
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum OnOff {
    On,
    Off,
}

#[derive(Subcommand)]
pub enum DevicesCmd {
    /// List the library's devices (the default)
    List,
    /// Name a device on every device of the library, from their next sync
    Rename {
        /// The device's id, as `sync devices` lists it
        device: String,
        name: String,
    },
    /// Remove a device from the library on the sync server, which then refuses all it asks
    ///
    /// What that device had not synced arrives only if it rejoins with the recovery code. This
    /// device may be named too.
    Remove {
        /// The device's id, as `sync devices` lists it
        device: String,
        /// Skip the confirmation prompt
        #[arg(long)]
        yes: bool,
    },
}

pub async fn run(engine: &Engine, cmd: SyncCmd, quiet: bool) -> Result<()> {
    match cmd {
        SyncCmd::Status => status(engine).await,
        SyncCmd::Create {
            server,
            label,
            entitlement,
        } => create(engine, &server, label, entitlement, quiet).await,
        SyncCmd::Join { server, label } => join(engine, &server, label).await,
        SyncCmd::Remake {
            server,
            label,
            entitlement,
            force,
        } => {
            let seen = library_seen(engine).await?;
            refuse_served(engine, &seen, force).await?;
            remake(engine, &server, label, entitlement, &seen, quiet).await
        }
        SyncCmd::Follow { server, label } => follow(engine, &server, label).await,
        SyncCmd::Link {
            label,
            site,
            server,
            finish,
            remake,
            force,
            abandon: false,
        } => {
            let how = match (remake, finish) {
                (true, false) => Linking::Remake,
                (_, true) => Linking::Finish,
                (false, false) => Linking::Start,
            };
            let mut seen = String::new();
            if how == Linking::Remake {
                seen = library_seen(engine).await?;
                refuse_served(engine, &seen, force).await?;
            }
            link(engine, label, site, server, how, &seen, quiet).await
        }
        SyncCmd::Link { abandon: true, .. } => abandon_link(engine).await,
        SyncCmd::ServerStatus => server_status(engine).await,
        SyncCmd::Renew { token } => renew(engine, token).await,
        SyncCmd::Devices { cmd } => match cmd.unwrap_or(DevicesCmd::List) {
            DevicesCmd::List => devices(engine).await,
            DevicesCmd::Rename { device, name } => rename(engine, &device, &name).await,
            DevicesCmd::Remove { device, yes } => remove(engine, &device, yes, quiet).await,
        },
        SyncCmd::Rejoin => rejoin(engine).await,
        SyncCmd::Now { no_cover } => now(engine, no_cover, quiet).await,
        SyncCmd::Notes { dismiss } => notes(engine, dismiss).await,
        SyncCmd::Unseen { mark_seen } => unseen(engine, mark_seen).await,
        SyncCmd::Auto { state } => auto(engine, state).await,
        SyncCmd::RecoveryCode => recovery_code(engine, quiet).await,
        SyncCmd::Leave { yes } => leave(engine, yes, quiet).await,
        SyncCmd::Duplicates { marked } => duplicates(engine, marked).await,
        SyncCmd::NotDuplicates { kind, ids, undo } => {
            not_duplicates(engine, kind, &ids, undo).await
        }
        SyncCmd::MergeCopies {
            duplicate,
            keep,
            yes,
        } => merge(engine, Merge::Copies, duplicate, keep, yes).await,
        SyncCmd::MergeReadings {
            duplicate,
            keep,
            yes,
        } => merge(engine, Merge::Readings, duplicate, keep, yes).await,
    }
}

/// The engine's refusal, with the command that gets past it.
/// How to sync again once the server deleted the library: joining the new one with what a device
/// holds doubles what has no natural identity.
macro_rules! made_anew {
    () => {
        "Make the library anew on one device: `bookmole sync remake <server>` prints its \
         recovery code; then `bookmole sync follow <server>` with that code on each other device. \
         Every book keeps its identity, so nothing is doubled, and each device sends what the old \
         library never took"
    };
}

fn explain(e: EngineError) -> anyhow::Error {
    let EngineError::Sync(sync) = &e else {
        return e.into();
    };
    let next = match sync {
        SyncError::Off => {
            "turn it on with `bookmole sync create <server>`, or join a synced library with \
             `bookmole sync join <server>`"
        }
        SyncError::AlreadyOn => "`bookmole sync leave` first to sync with another library",
        SyncError::NeedsCredentials => NEEDS_CREDENTIALS,
        SyncError::CodeInvalid => "check the code and try again",
        SyncError::Unreachable => "check the address and the connection, then try again",
        SyncError::Refused { .. } => "check the address, then try again",
        SyncError::ClockSkew => "set this computer's clock right, then try again",
        SyncError::SchemaMismatch => "update bookmole, then try again",
        SyncError::Interrupted => "try again",
        SyncError::ServerLogChanged { .. } => LOG_CHANGED,
        SyncError::ChangeTooLarge { .. } => {
            "nothing here is lost, and changes from other devices still come in; writing the \
             field again does not clear it yet"
        }
        SyncError::DeviceRemoved => {
            "`bookmole sync rejoin` brings this device back with the recovery code and sends what \
             waited; or `bookmole sync leave` stops syncing here and keeps everything"
        }
        SyncError::NotAMember => {
            "check the address; `bookmole sync rejoin` adds this device again with the recovery \
             code"
        }
        SyncError::NoSuchLibrary => {
            concat!(
                "check the address; if the service deleted the library, everything here is kept. ",
                made_anew!()
            )
        }
        SyncError::LibraryDeleted => {
            concat!("everything here is kept. ", made_anew!())
        }
        SyncError::Lapsed => {
            "renew the subscription, then `bookmole sync renew` with the new token; changes from \
             other devices still come in meanwhile"
        }
        SyncError::LibraryLapsed => {
            "renew the subscription, then `bookmole sync renew` with the new token; everything here \
             is kept, and nothing syncs until then"
        }
        SyncError::EntitlementRefused => {
            "the token may have expired or be for another library: get a new one from the sync \
             service and run the same command again; nothing was registered twice"
        }
        SyncError::EntitlementNeeded => {
            "get an entitlement token from the sync service, then run `bookmole sync create \
             <server> --entitlement`, which asks for it"
        }
        SyncError::RemovedBeforeRegistering => {
            "nothing here is lost; run the same `bookmole sync join` (or `create`) again to \
             register this device anew"
        }
        SyncError::LibraryFull | SyncError::OverAllowance => {
            "nothing is lost; free space on the server or raise the library's allowance, then \
             sync again"
        }
        SyncError::DeviceLimit => {
            "`bookmole sync devices remove <id>` on a device of the library frees a place; a \
             removed device comes back with `bookmole sync rejoin` rather than as a new one"
        }
        SyncError::NotOffered(SyncFeature::DeviceRemoval) => {
            "this server keeps every device it was given"
        }
        SyncError::NotOffered(_) => "the sync service renews the library from its own side",
        SyncError::KeychainUnavailable => {
            "unlock the system keychain, or allow bookmole to use it, then try again; nothing was \
             changed"
        }
        SyncError::NeedsHttps => "give the https:// address of the server or site named",
        SyncError::NotLinked => {
            "`bookmole sync link` links this device to a subscription on the Bookmole site; \
             `bookmole sync renew --token` renews with a token instead"
        }
        SyncError::LinkRevoked => "run `bookmole sync link`",
        SyncError::LinkLost => "run `bookmole sync link` again; the library keeps its id",
        SyncError::SiteBusy { .. } => "nothing is lost; wait, then run the same command again",
        SyncError::SiteUnavailable => {
            "check the connection, then run the same command again; nothing is lost"
        }
        SyncError::SiteRefused { .. } => "update bookmole, then try again",
        SyncError::LinkUnderWay => {
            "`bookmole sync status` shows it; `bookmole sync link --finish` carries it on, \
             `bookmole sync link --abandon` drops it"
        }
        SyncError::SiteNeeded => "name the site with `--site <address>`",
        SyncError::MoveUnfinished => {
            "`bookmole sync follow <server>` with the new library's recovery code finishes the \
             move (`bookmole sync recovery-code` shows it on a device that moved), and so does \
             `bookmole sync remake <server>` on this one, which makes a library to move on to; \
             everything here is kept"
        }
        SyncError::LibraryChanged => "`bookmole sync status` shows the library it syncs with now",
        SyncError::RemakeUnfinished => {
            "nothing was changed. `bookmole sync remake <server>` makes it, for the other devices \
             to follow; `bookmole sync leave` drops it"
        }
        _ => return e.into(),
    };
    anyhow!("{e} — {next}")
}

const LOG_CHANGED: &str = "this version has no repair for it. the only way to sync again is \
     `bookmole sync leave`, then `bookmole sync join <server>` with the recovery code, on each \
     device that says this; joining again makes duplicates on every device: of books without an \
     ISBN and their highlights, of every copy and reading, and of lists and their entries";

const NEEDS_CREDENTIALS: &str = "`bookmole sync leave` stops syncing here and keeps everything; \
     then `bookmole sync join <server>` with the recovery code";

async fn status(engine: &Engine) -> Result<()> {
    match engine.sync_status().await? {
        SyncStatus::Off => match engine.hosted_link_status().await? {
            Some(hosted) => {
                println!("sync is off for this library.");
                for line in hosted_lines(&hosted, unix_now()) {
                    println!("{line}");
                }
            }
            None => println!(
                "sync is off for this library.\nturn it on with `bookmole sync create <server>`, \
                 or join a synced library with `bookmole sync join <server>`."
            ),
        },
        SyncStatus::NeedsCredentials => println!(
            "this library syncs, but this device's sync identity is missing from the data \
             directory, so nothing syncs.\n{NEEDS_CREDENTIALS}."
        ),
        SyncStatus::On(state) => {
            println!("syncs with {} as \"{}\"", state.server, state.device_label);
            println!("library {}", state.library_id);
            if state.log_position == 0 {
                println!("not synced yet — `bookmole sync now` syncs");
            } else {
                println!("read the server's log to position {}", state.log_position);
            }
            match (state.last_sync, state.last_succeeded_at) {
                (Some(last), _) if last.succeeded => {
                    println!("last synced {}", crate::render::date(last.ended_at));
                }
                (Some(last), Some(ok)) => println!(
                    "the last sync, {}, did not finish; last synced {}",
                    crate::render::date(last.ended_at),
                    crate::render::date(ok)
                ),
                (Some(last), None) => println!(
                    "the last sync, {}, did not finish",
                    crate::render::date(last.ended_at)
                ),
                (None, _) => {}
            }
            if let Some(problem) = state.last_problem {
                println!("the last sync stopped: {problem}");
                if matches!(problem, SyncError::ServerLogChanged { .. }) {
                    println!("{LOG_CHANGED}.");
                }
            }
            match state.secrets_kept {
                SecretsKept::FileNoKeychain => println!(
                    "this device's sync secret is kept in the data directory's identity file, \
                     readable by this user only: no system keychain answered"
                ),
                SecretsKept::FileKeychainRefused => println!(
                    "this device's sync secret is kept in the data directory's identity file, \
                     readable by this user only: the system keychain refused it (locked, or \
                     access denied); it moves there at a later start once the keychain takes it"
                ),
                _ => {}
            }
            if let Some(hosted) = engine.hosted_link_status().await? {
                for line in hosted_lines(&hosted, unix_now()) {
                    println!("{line}");
                }
            }
            for line in too_large_lines(&engine.sync_rows_too_large().await?) {
                println!("{line}");
            }
            if let Some(stops) = engine.sync_stops().await? {
                for line in stops_lines(&stops) {
                    println!("{line}");
                }
            }
            println!(
                "{}",
                schedule_line(&engine.sync_schedule().await?, unix_now())
            );
        }
    }
    match engine.sync_keychain_items_left()? {
        0 => {}
        left => println!(
            "{left} system keychain item(s) holding sync secrets this device no longer uses are \
             left over: the keychain refused to remove them (locked, or access denied). each \
             sync tries again."
        ),
    }
    Ok(())
}

/// What `sync status` says of this device's link to a hosted site.
fn hosted_lines(hosted: &HostedLinkStatus, now: i64) -> Vec<String> {
    let site = &hosted.site;
    let mut lines = match &hosted.stage {
        Some(HostedLinkStage::Waiting {
            user_code,
            verification_uri,
            expires_at,
        }) => vec![format!(
            "a link to {site} is waiting: open {verification_uri}, sign in, and type {user_code}; \
             it expires in {}. `bookmole sync link --finish` waits for it, `bookmole sync link \
             --abandon` drops it",
            wait_words(*expires_at, now)
        )],
        Some(HostedLinkStage::Confirmed) => vec![format!(
            "the link to {site} was confirmed and is not finished: `bookmole sync link --finish` \
             creates the library"
        )],
        Some(HostedLinkStage::Linked) => vec![format!("linked to a subscription at {site}")],
        Some(HostedLinkStage::Revoked) => vec![format!(
            "the link to {site} was undone on the site, which no longer accepts this device: \
             `bookmole sync link` links this library again, or `bookmole sync link --abandon` \
             forgets it"
        )],
        Some(HostedLinkStage::Unfinished) => vec![format!(
            "this device holds no grant from {site} for this library — a link was started and not \
             confirmed here, or the library moved to one made anew, which the old link does not \
             cover: `bookmole sync link` links this device again (if you confirmed an earlier \
             code, choose the subscription already paying for this library), or `bookmole sync \
             link --abandon` drops it"
        )],
        Some(_) => Vec::new(),
        None => vec![format!(
            "a link to {site} is recorded, but the system keychain holding it could not be read \
             just now"
        )],
    };
    if hosted.remake_waiting {
        lines.push(format!(
            "a remake of this library through {site} was started and is not under way: \
             `bookmole sync link --remake` starts it again, which asks you to confirm it on the \
             site again and makes the same library, or `bookmole sync link --abandon` drops it"
        ));
    }
    lines.push(format!("account page: {}", hosted.account_page));
    lines
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// How long until `at`, from `now`, in the largest whole unit.
fn wait_words(at: i64, now: i64) -> String {
    let secs = at - now;
    if secs <= 0 {
        return "now".into();
    }
    let (n, unit) = match secs {
        s if s < 60 => (s, "second"),
        s if s < 3600 => ((s + 59) / 60, "minute"),
        s => ((s + 3599) / 3600, "hour"),
    };
    format!("in {n} {unit}{}", if n == 1 { "" } else { "s" })
}

/// Whether and when the app or `bookmoled`, while one has this library open, syncs on its own,
/// as one line. This command syncs only when asked, so it says what the schedule kept: a
/// back-off or a stop.
fn schedule_line(schedule: &SyncSchedule, now: i64) -> String {
    if !schedule.automatic {
        return "automatic sync is off on this device; it syncs only when asked \
                (`bookmole sync auto on` turns it on)"
            .into();
    }
    if let Some(stopped) = &schedule.stopped_by {
        let why = explain(EngineError::Sync(stopped.clone()));
        return match schedule.next_at {
            Some(at) => format!(
                "automatic sync stopped: {why}; the app checks again {}",
                wait_words(at, now)
            ),
            None => format!("automatic sync stopped: {why}"),
        };
    }
    match (schedule.why, schedule.next_at) {
        (Some(SyncDue::Retry), Some(at)) => format!(
            "the last sync failed; the app or bookmoled tries again {}",
            wait_words(at, now)
        ),
        _ => "automatic sync is on: the app or bookmoled syncs on its own while it has this \
              library open, soon after changes here and every 15 minutes otherwise"
            .into(),
    }
}

async fn auto(engine: &Engine, state: Option<OnOff>) -> Result<()> {
    if let Some(state) = state {
        engine
            .set_automatic_sync(matches!(state, OnOff::On))
            .await
            .map_err(explain)?;
    }
    let schedule = engine.sync_schedule().await.map_err(explain)?;
    println!(
        "{}",
        if schedule.automatic {
            "automatic sync is on on this device"
        } else {
            "automatic sync is off on this device; it syncs only when asked"
        }
    );
    Ok(())
}

/// A synced row as a reader knows it: the note or book it belongs to, else its table and key.
fn row_words(row: &SyncRow, place: &SyncRowPlace) -> String {
    let titled = |t: &bookmole::SyncTitled, what: &str| match &t.title {
        Some(title) => format!("{what} \"{title}\""),
        None => format!("{what} #{}", t.id),
    };
    match (&place.note, &place.book) {
        (Some(note), Some(book)) => format!("{} of {}", titled(note, "note"), titled(book, "book")),
        (Some(note), None) => titled(note, "note"),
        (None, Some(book)) if row.collection == "books" => titled(book, "book"),
        (None, Some(book)) => format!("{} of {}", row.collection, titled(book, "book")),
        (None, None) => match &row.key {
            Some(key) => format!("{} {key}", row.collection),
            None => row.collection.clone(),
        },
    }
}

/// The rows held back for their size, each with what to shorten.
fn too_large_lines(rows: &[SyncRowTooLarge]) -> Vec<String> {
    rows.iter()
        .map(|t| {
            format!(
                "`{}` of {} is too long to sync; shorten it and the next sync sends it; \
                 everything else syncs.",
                t.field,
                row_words(&t.row, &t.place)
            )
        })
        .collect()
}

async fn create(
    engine: &Engine,
    server: &str,
    label: Option<String>,
    entitlement: bool,
    quiet: bool,
) -> Result<()> {
    let label = label.unwrap_or_else(bookmole::default_device_name);
    let code = if entitlement {
        let token = read_token()?;
        engine
            .create_sync_library_with_entitlement(server, &label, &token)
            .await
    } else {
        engine.create_sync_library(server, &label).await
    }
    .map_err(refused_create)?;
    if !quiet {
        eprintln!(
            "this library now syncs; `bookmole sync now` sends it to the server.\n\
             below is its recovery code. `bookmole sync join <server>` on another device asks \
             for it, and whoever has it can read and change the library: keep it somewhere \
             safe. `bookmole sync recovery-code` shows it again."
        );
    }
    println!("{}", code.as_str());
    Ok(())
}

/// A create's refusal. Where the server finds the library an earlier try made, one whose answer
/// was lost, deleted or lapsed since, the reader learns which and what running it again does.
fn refused_create(e: EngineError) -> anyhow::Error {
    match e {
        EngineError::Sync(SyncError::LibraryDeleted) => anyhow!(
            "the server deleted the library an earlier try of this command made, so nothing was \
             made; run the same command again to make a new one"
        ),
        EngineError::Sync(SyncError::LibraryLapsed) => anyhow!(
            "the subscription of the library an earlier try of this command made has lapsed, so \
             nothing was made; renew it, then run the same command again to take that library up"
        ),
        e => explain(e),
    }
}

async fn join(engine: &Engine, server: &str, label: Option<String>) -> Result<()> {
    let label = label.unwrap_or_else(bookmole::default_device_name);
    let code = read_code()?;
    engine
        .join_sync_library(server, &code, &label)
        .await
        .map_err(explain)?;
    println!(
        "joined. `bookmole sync now` brings in the library and sends the books that were here."
    );
    Ok(())
}

/// The library this one syncs with as the status shows it, for a move to name; empty when it
/// does not sync, which the move answers as it should.
async fn library_seen(engine: &Engine) -> Result<String> {
    Ok(match engine.sync_status().await? {
        SyncStatus::On(state) => state.library_id,
        _ => String::new(),
    })
}

/// A line saying that this device's link to a hosted site needs making again, where it does.
async fn say_link_again(engine: &Engine) {
    if let Ok(Some(link)) = engine.hosted_link_status().await
        && link.stage == Some(HostedLinkStage::Unfinished)
    {
        eprintln!(
            "this device's link to {} was for the library left: `bookmole sync link` links it to \
             the new one, which renewing from this device needs",
            link.site
        );
    }
}

/// Refuses to make anew a library its server still serves this device, unless `force`: the move
/// would leave the devices that sync with it behind, as a second remake leaves those that
/// followed the first. `seen` is the library read before asking, which the remake names: one
/// that took its place meanwhile, as another remake makes, is refused as changed.
async fn refuse_served(engine: &Engine, seen: &str, force: bool) -> Result<()> {
    if force {
        return Ok(());
    }
    let answer = engine.sync_devices().await;
    if library_seen(engine).await? != seen {
        return Err(explain(SyncError::LibraryChanged.into()));
    }
    match answer {
        Ok(_) => bail!(
            "the server still serves the library this device syncs with, so nothing was made: \
             making it anew would move this device away from the devices that sync with it. \
             remaking is for a library the server deleted or no longer finds, or one this device \
             was removed from; `--force` makes it anew all the same"
        ),
        Err(EngineError::Sync(
            SyncError::LibraryDeleted
            | SyncError::NoSuchLibrary
            | SyncError::DeviceRemoved
            | SyncError::NotAMember,
        )) => Ok(()),
        Err(e @ EngineError::Sync(SyncError::Off | SyncError::NeedsCredentials)) => Err(explain(e)),
        Err(EngineError::Sync(SyncError::LibraryLapsed)) => bail!(
            "the server answered that this library's subscription lapsed, so nothing was made: \
             renew the subscription, then `bookmole sync renew` with the new token. the library \
             is kept, and needs no making anew"
        ),
        Err(e) => bail!(
            "could not ask the server whether it still serves this library ({e}), so nothing was \
             made; `--force` makes it anew all the same"
        ),
    }
}

async fn remake(
    engine: &Engine,
    server: &str,
    label: Option<String>,
    entitlement: bool,
    seen: &str,
    quiet: bool,
) -> Result<()> {
    let label = label.unwrap_or_else(bookmole::default_device_name);
    let token = entitlement.then(read_token).transpose()?;
    let code = match engine
        .remake_sync_library(server, &label, seen, token.as_deref())
        .await
    {
        Err(EngineError::Sync(SyncError::EntitlementNeeded))
            if engine.hosted_link_status().await.is_ok_and(|l| l.is_some()) =>
        {
            bail!(
                "a hosted library is made anew through its site, which confirms the subscription \
                 that pays for it: `bookmole sync link --remake`"
            )
        }
        remade => remade.map_err(explain)?,
    };
    if !quiet {
        eprintln!(
            "this library now syncs with a new library; `bookmole sync now` sends everything here \
             to it. below is its recovery code: on each other device, `bookmole sync follow \
             <server>` asks for it and keeps one copy of every book. whoever has it can read and \
             change the library: keep it somewhere safe."
        );
    }
    say_link_again(engine).await;
    println!("{}", code.as_str());
    Ok(())
}

async fn follow(engine: &Engine, server: &str, label: Option<String>) -> Result<()> {
    let label = label.unwrap_or_else(bookmole::default_device_name);
    let code = read_code()?;
    let seen = library_seen(engine).await?;
    match engine
        .follow_sync_library(server, &code, &label, &seen)
        .await
    {
        Err(EngineError::Sync(SyncError::AlreadyOn)) => {
            bail!("this library already syncs with the library that code names")
        }
        followed => followed.map_err(explain)?,
    }
    say_link_again(engine).await;
    println!(
        "this library now syncs with the new library. `bookmole sync now` brings it in and sends \
         everything here."
    );
    Ok(())
}

fn read_code() -> Result<String> {
    let code = if std::io::stdin().is_terminal() {
        rpassword::prompt_password("recovery code (input hidden): ")?
    } else {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        line
    };
    let code = code.trim();
    if code.is_empty() {
        bail!(
            "no recovery code given — type it at the prompt, or pass it on stdin: \
             `bookmole sync join <server> < code.txt`"
        );
    }
    Ok(code.to_owned())
}

/// An entitlement token, read as a recovery code is: a hidden prompt, or stdin. Never printed.
fn read_token() -> Result<String> {
    let token = if std::io::stdin().is_terminal() {
        rpassword::prompt_password("entitlement token (input hidden): ")?
    } else {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        line
    };
    let token = token.trim();
    if token.is_empty() {
        bail!(
            "no entitlement token given — type it at the prompt, or pass it on stdin: \
             `bookmole sync renew < token.txt`"
        );
    }
    Ok(token.to_owned())
}

async fn server_status(engine: &Engine) -> Result<()> {
    match engine.sync_library_status().await.map_err(explain)? {
        SyncLibraryStatus::NotOffered => println!(
            "this sync server does not tell a library's status; a lapsed subscription shows as \
             `bookmole sync now` refusing to send."
        ),
        SyncLibraryStatus::Known(standing) => {
            if standing.entitled {
                println!("the subscription is current.");
            } else {
                println!(
                    "the subscription has lapsed: the server takes no new changes until it is \
                     renewed with `bookmole sync renew`. what is written here waits."
                );
            }
            match standing.allowance_bytes {
                Some(allowance) => println!(
                    "files stored: {} of {}",
                    bytes(standing.used_bytes),
                    bytes(allowance)
                ),
                None => println!("files stored: {}", bytes(standing.used_bytes)),
            }
        }
    }
    Ok(())
}

fn bytes(n: u64) -> String {
    const MIB: u64 = 1 << 20;
    if n >= MIB {
        format!("{:.1} MiB", n as f64 / MIB as f64)
    } else {
        format!("{n} bytes")
    }
}

/// Waits this long, at most, through a site that cannot be reached or is busy, before giving up.
const SITE_PATIENCE: std::time::Duration = std::time::Duration::from_secs(120);
/// Keeps trying this long to store a grant the site gave, which it never gives again.
const GRANT_PATIENCE: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// What `sync link` does: start a link, make the library anew through one, or finish one.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Linking {
    Start,
    Remake,
    Finish,
}

async fn link(
    engine: &Engine,
    label: Option<String>,
    site: Option<String>,
    server: Option<String>,
    how: Linking,
    seen: &str,
    quiet: bool,
) -> Result<()> {
    if how != Linking::Finish {
        let label = label.unwrap_or_else(bookmole::default_device_name);
        let started = if how == Linking::Remake {
            engine
                .start_hosted_remake(&label, site.as_deref(), seen)
                .await
        } else {
            engine
                .start_hosted_link(&label, site.as_deref(), server.as_deref())
                .await
        }
        .map_err(explain)?;
        eprintln!(
            "open {} in a browser, sign in, and type this code: {}\n\
             type it only if you started this yourself, just now. it expires in {} minutes; \
             waiting for it…",
            started.verification_uri,
            started.user_code,
            started.expires_in.div_ceil(60)
        );
    }
    let mut troubled_since: Option<std::time::Instant> = None;
    let mut troubles = 0u32;
    let code = loop {
        match engine.poll_hosted_link().await {
            Ok(HostedLink::Pending) => {
                troubled_since = None;
                troubles = 0;
            }
            Ok(HostedLink::Linked(code)) => break code,
            Ok(HostedLink::Expired) => bail!(
                "the code expired before it was confirmed; nothing was created — run `bookmole \
                 sync link` again"
            ),
            Ok(HostedLink::Denied) => bail!(
                "the link was refused on the site; nothing was created. if you did not start it, \
                 nothing more is needed"
            ),
            Ok(_) => bail!("this version cannot read the site's answer — update bookmole"),
            Err(e) => {
                // A grant the site gave and that could not be stored yet lives only in this
                // process: it is never given again, so this keeps trying rather than exit.
                let holding = engine.hosted_grant_waiting().await;
                let patience = if holding {
                    GRANT_PATIENCE
                } else {
                    SITE_PATIENCE
                };
                let wait = match &e {
                    _ if holding => Some(5u64 << troubles.min(4)),
                    EngineError::Sync(SyncError::SiteBusy { retry_after }) => Some(*retry_after),
                    EngineError::Sync(SyncError::SiteUnavailable) => Some(5),
                    _ => None,
                };
                if let Some(wait) = wait
                    && troubled_since.is_none_or(|t| t.elapsed() < patience)
                {
                    troubled_since.get_or_insert_with(std::time::Instant::now);
                    if !quiet && troubles == 0 {
                        if holding {
                            eprintln!(
                                "{} — the site confirmed the link; its answer is kept here and \
                                 stored as soon as it can be. trying again…",
                                explain(e)
                            );
                        } else {
                            eprintln!("{e}; trying again…");
                        }
                    }
                    troubles += 1;
                    tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
                    continue;
                }
                let site_trouble = matches!(
                    &e,
                    EngineError::Sync(SyncError::SiteUnavailable | SyncError::SiteBusy { .. })
                );
                let e = explain(e);
                if site_trouble && how == Linking::Remake {
                    bail!(
                        "{e}. `bookmole sync link --remake` starts it again, for the same library"
                    );
                }
                if site_trouble {
                    bail!(
                        "{e}. if the code was already confirmed, `bookmole sync link --finish` \
                         creates the library without a new code"
                    );
                }
                return Err(e);
            }
        }
    };
    if !quiet && how == Linking::Remake {
        eprintln!(
            "made anew: this library now syncs with a new hosted library; `bookmole sync now` \
             sends everything here to it.\nbelow is its recovery code: on each other device, \
             `bookmole sync follow <server>` asks for it and keeps one copy of every book. \
             whoever has it can read and change the library: keep it somewhere safe."
        );
    } else if !quiet {
        eprintln!(
            "linked: this library now syncs with the hosted server; `bookmole sync now` sends it.\n\
             below is its recovery code. `bookmole sync join <server>` on another device asks \
             for it, and whoever has it can read and change the library: keep it somewhere \
             safe. `bookmole sync recovery-code` shows it again."
        );
    }
    println!("{}", code.as_str());
    Ok(())
}

async fn abandon_link(engine: &Engine) -> Result<()> {
    let abandoned = engine.abandon_hosted_link().await.map_err(explain)?;
    match (abandoned.account_page, abandoned.was_confirmed) {
        (Some(_), _) if abandoned.revoked => println!(
            "the link the site had undone is forgotten here. `bookmole sync link` links this \
             library again"
        ),
        (None, _) => println!("no link to a site was under way; nothing was changed."),
        (Some(page), true) => println!(
            "the link was dropped here. you had confirmed it on the site, which still lists this \
             device and keeps the library on the subscription you chose: undo that at {page}"
        ),
        (Some(page), false) => println!(
            "the link was dropped here. if you confirmed its code on the site, undo that at {page}"
        ),
    }
    Ok(())
}

async fn renew(engine: &Engine, with_token: bool) -> Result<()> {
    let linked = if with_token {
        None
    } else {
        match engine.renew_hosted_library().await {
            Err(EngineError::Sync(SyncError::NotLinked)) => None,
            renewed => Some(renewed.map_err(explain)?),
        }
    };
    let standing = match linked {
        Some(standing) => standing,
        None => {
            let token = read_token()?;
            engine
                .present_sync_entitlement(&token)
                .await
                .map_err(explain)?
        }
    };
    if standing.entitled {
        println!("the subscription is current; `bookmole sync now` sends what waited.");
    } else {
        println!(
            "the server took the token, but the library is still lapsed: the token may be older \
             than one it already holds. get a fresh one from the sync service."
        );
    }
    Ok(())
}

async fn devices(engine: &Engine) -> Result<()> {
    let list = engine.sync_devices().await.map_err(explain)?;
    for line in device_lines(&list) {
        println!("{line}");
    }
    Ok(())
}

fn device_lines(list: &SyncDevices) -> Vec<String> {
    let mut lines = Vec::new();
    for d in &list.devices {
        let name = d
            .name
            .clone()
            .unwrap_or_else(|| "(not named; `bookmole sync devices rename`)".into());
        let mut notes = Vec::new();
        if d.this_device {
            notes.push("this device".to_owned());
        }
        if d.removed {
            notes.push("removed".to_owned());
        }
        if let Some(seen) = d.last_seen {
            notes.push(format!("last seen {}", crate::render::date(seen as i64)));
        }
        if d.proof == DeviceProof::Invalid {
            notes.push(
                "its proof of membership does not check: it may not be one of yours".to_owned(),
            );
        }
        let notes = if notes.is_empty() {
            String::new()
        } else {
            format!("  ({})", notes.join("; "))
        };
        lines.push(format!("{}  {name}{notes}", d.id));
    }
    if let Some(max) = list.max_devices {
        lines.push(format!("the server allows {max} devices not removed."));
    }
    lines
}

async fn rename(engine: &Engine, device: &str, name: &str) -> Result<()> {
    engine
        .rename_sync_device(device, name)
        .await
        .map_err(explain)?;
    println!("renamed; other devices show the name after their next sync.");
    Ok(())
}

async fn remove(engine: &Engine, device: &str, yes: bool, quiet: bool) -> Result<()> {
    let list = engine.sync_devices().await.map_err(explain)?;
    let Some(target) = list
        .devices
        .iter()
        .find(|d| d.id == device.trim().to_lowercase())
    else {
        bail!("no device {device} in this library — `bookmole sync devices` lists them");
    };
    let this = target.this_device;
    let last = !target.removed && list.devices.iter().filter(|d| !d.removed).count() == 1;
    let mut warning = if this {
        "this device will no longer sync; what it has not sent stays here, and `bookmole sync \
         rejoin` with the recovery code brings it back."
            .to_owned()
    } else {
        "what that device has not synced will not arrive unless it rejoins with the recovery \
         code."
            .to_owned()
    };
    if last {
        warning.push_str(
            " it is the library's last device: only the recovery code adds a device again.",
        );
    }
    if yes {
        if !quiet {
            eprintln!("{warning}");
        }
    } else if !prompt::confirm(&format!("{warning}\nremove it?"))? {
        println!("nothing was removed.");
        return Ok(());
    }
    match engine.remove_sync_device(device).await.map_err(explain)? {
        SyncRemoval::ThisDevice => println!(
            "this device is removed from the library. `bookmole sync leave` stops syncing here, \
             or `bookmole sync rejoin` brings it back."
        ),
        SyncRemoval::Removed(list) => {
            println!("removed. the library's devices now:");
            for line in device_lines(&list) {
                println!("{line}");
            }
        }
    }
    Ok(())
}

async fn rejoin(engine: &Engine) -> Result<()> {
    let code = read_code()?;
    engine.rejoin_sync_library(&code).await.map_err(explain)?;
    println!("this device is back in the library; `bookmole sync now` sends what waited.");
    Ok(())
}

async fn now(engine: &Engine, no_cover: bool, quiet: bool) -> Result<()> {
    let outcome = engine.sync_now().await.map_err(explain)?;
    for line in summary(&outcome) {
        println!("{line}");
    }
    for line in note_file_lines(&outcome, engine.vault_dir()) {
        println!("{line}");
    }
    if !outcome.covers_to_fetch.is_empty() {
        if no_cover {
            println!(
                "covers changed on other devices; `bookmole sync now` without --no-cover \
                 fetches them."
            );
        } else {
            let fetched = fetch_covers(engine, &outcome.covers_to_fetch, quiet).await;
            if fetched > 0 {
                let covers = if fetched == 1 { "cover" } else { "covers" };
                println!("fetched {fetched} {covers} that changed on other devices.");
            }
        }
    }
    if !quiet {
        for line in warnings(&outcome) {
            eprintln!("{line}");
        }
        engine.mark_sync_notices_seen(&outcome.notices).await?;
        if !engine.sync_notices().await?.is_empty() {
            eprintln!("earlier syncs told things you have not seen: `bookmole sync unseen`.");
        }
    }
    Ok(())
}

/// What the last sync that succeeded found standing.
fn stops_lines(stops: &SyncStops) -> Vec<String> {
    let mut lines = Vec::new();
    if stops.needs_update {
        lines.push(
            "the last sync stopped reading at a change a newer version of bookmole wrote; \
             update bookmole to bring in the rest."
                .to_string(),
        );
    }
    if stops.blocked {
        lines.push(
            "the last sync stopped reading at a change from a device the server does not list \
             yet; the next sync tries again."
                .to_string(),
        );
    }
    if let Some(stopped) = stops.files_stopped {
        lines.push(format!(
            "book files are not sent: {}.",
            super::files::refusal_words(stopped)
        ));
    }
    if let Some(stopped) = stops.covers_stopped {
        lines.push(format!(
            "covers are not sent: {}.",
            super::files::refusal_words(stopped)
        ));
    }
    lines
}

/// One thing a sync told, as the reader is told it.
fn told_line(n: &SyncNotice) -> String {
    let note = |id: i64| match &n.place.note {
        Some(t) => match &t.title {
            Some(title) => format!("note \"{title}\""),
            None => format!("note #{id}"),
        },
        None => format!("note #{id}"),
    };
    let mut line = match &n.told {
        SyncTold::Conflict {
            row,
            field,
            remote_won,
        } => {
            let kept = if *remote_won {
                "another device's"
            } else {
                "this device's"
            };
            format!(
                "{} `{field}` was edited here and on another device; the newer edit, {kept}, \
                 was kept.",
                row_words(row, &n.place)
            )
        }
        SyncTold::Held { row } => format!(
            "a change to {} from another device waits on others that have not arrived; later \
             syncs try it again.",
            row_words(row, &n.place)
        ),
        SyncTold::RefusedNote { note_id } => format!(
            "{} from another device has a path that leaves the vault: it is kept, but never \
             written to disk.",
            note(*note_id)
        ),
        SyncTold::CopiedHere => "another copy of this library, such as a copied data directory \
             or a restored backup, syncs as this device; on one of the two, `bookmole sync \
             leave`, then join again."
            .to_string(),
        SyncTold::CopiedElsewhere => "two copies of another device's library sync as that one \
             device; on one of the two, leave and join again."
            .to_string(),
        SyncTold::CoverDeclined => "a cover another device named was refused here and is not \
             shown: it is larger than a cover may be, or not an image bookmole reads."
            .to_string(),
        SyncTold::FilesFailed { covers, message } => format!(
            "work on {} stopped ({message}); everything else synced, and later syncs carry on.",
            if *covers { "covers" } else { "book files" }
        ),
        SyncTold::NoteFileUnwritten { note_id, reason } => format!(
            "the file of {} was not written: {}; later syncs try again.",
            note(*note_id),
            match reason {
                UnwrittenReason::TooLarge => "its text is longer than a note may be",
                UnwrittenReason::NotAFile => {
                    "a folder or link is where the file or one of its folders would be"
                }
                UnwrittenReason::Refused => "the disk refused the write",
            }
        ),
        SyncTold::NoteFilesFailed { message } => format!(
            "work on notes' files stopped ({message}); the notes synced all the same, and later \
             syncs carry on."
        ),
    };
    if n.place_removed {
        line.push_str(" (removed since)");
    }
    line
}

async fn unseen(engine: &Engine, mark_seen: bool) -> Result<()> {
    let notices = engine.sync_notices().await?;
    if notices.is_empty() {
        println!(
            "nothing a sync told waits for you; `bookmole sync status` says how syncing stands."
        );
        return Ok(());
    }
    for n in &notices {
        println!("{}  {}", crate::render::date(n.at), told_line(n));
    }
    if mark_seen {
        let shown: Vec<SyncNoticeMark> = notices
            .iter()
            .map(|n| SyncNoticeMark {
                id: n.id,
                rev: n.rev,
            })
            .collect();
        engine.mark_sync_notices_seen(&shown).await?;
    } else {
        println!("`bookmole sync unseen --mark-seen` marks these seen.");
    }
    Ok(())
}

async fn fetch_covers(engine: &Engine, books: &[i64], quiet: bool) -> usize {
    let mut fetched = 0;
    for &book in books {
        match engine.fetch_cover(book).await {
            Ok(Some(_)) => fetched += 1,
            Ok(None) => {}
            Err(e) => {
                if !quiet {
                    eprintln!("the cover of book #{book} was not fetched: {e}");
                }
            }
        }
    }
    fetched
}

/// What a sync did, for stdout. Says whether things happened, never how many.
fn summary(o: &SyncOutcome) -> Vec<String> {
    let mut lines = vec![
        match (o.sent, o.received) {
            (false, false) => "nothing to send or bring in.",
            (true, false) => "sent what changed here.",
            (false, true) => "brought in what changed on other devices.",
            (true, true) => "sent what changed here and brought in what changed on other devices.",
        }
        .to_string(),
    ];
    for c in &o.conflicts {
        let row = row_words(&c.row, &c.place);
        let kept = if c.remote_won {
            "another device's"
        } else {
            "this device's"
        };
        lines.push(format!(
            "{row} `{}` was edited here and on another device; the newer edit, {kept}, was kept.",
            c.field
        ));
    }
    for b in &o.removed_for_good {
        lines.push(format!(
            "removed {} for good: its 30 days in Recently deleted were over; its notes stay.",
            b.title
        ));
    }
    for b in &o.removed_elsewhere {
        lines.push(format!(
            "another device removed {} for good, so it is gone here too; its notes stay.",
            b.title
        ));
    }
    for moved in &o.late_work_moved {
        let id = moved.book_id;
        lines.push(format!(
            "work written here on {}, which another device removed for good, is in Recently \
             deleted as {} (#{id}): bookmole restore {id}",
            moved.original.title, moved.title
        ));
    }
    if !o.refused_notes.is_empty() {
        let ids: Vec<String> = o.refused_notes.iter().map(|id| format!("#{id}")).collect();
        lines.push(format!(
            "notes from another device whose path leaves the vault are kept, but never written \
             to disk: {}",
            ids.join(", ")
        ));
    }
    if let Some(files) = &o.files {
        if files.sent {
            lines.push("sent this computer's book files that the server lacked.".to_string());
        }
        if files.fetched {
            lines.push("fetched the book files asked for here.".to_string());
        }
    }
    if let Some(covers) = &o.covers {
        if covers.sent {
            lines.push("sent covers chosen or taken from files here.".to_string());
        }
        if covers.fetched {
            lines.push("brought in covers chosen on other devices.".to_string());
        }
    }
    if o.duplicates_arrived == Some(true) {
        lines.push(
            "some of what came in may already have been here; `bookmole sync duplicates` \
             shows what may be recorded twice."
                .to_string(),
        );
    }
    lines
}

/// A file in the vault, as the reader finds it.
fn vault_file(vault: &std::path::Path, rel: &str) -> String {
    vault.join(rel).display().to_string()
}

/// One notice, said to the reader.
fn notice_line(n: &NoteFileNotice, vault: &std::path::Path) -> String {
    let file = vault_file(vault, &n.file);
    match n.kind {
        NoteFileNoticeKind::Conflict => match &n.copy {
            Some(copy) => format!(
                "note \"{}\": {file} held an edit made here when another device's text \
                 arrived; the file was kept, and that text is beside it in {}. remove the copy \
                 once you have taken what you want from it.",
                n.title,
                vault_file(vault, copy)
            ),
            None => format!(
                "note \"{}\": {file} held an edit made here when another device's text \
                 arrived; the file was kept.",
                n.title
            ),
        },
        NoteFileNoticeKind::LeftAfterMove => format!(
            "note \"{}\" moved to {} on another device; {file} held an edit made here and \
             was left where it is.",
            n.title,
            n.moved_to
                .as_deref()
                .map_or_else(|| "a new file".to_string(), |to| vault_file(vault, to))
        ),
        NoteFileNoticeKind::LeftAfterDelete => format!(
            "note \"{}\" was deleted on another device; its file {file} was left here.",
            n.title
        ),
    }
}

/// What a sync did with notes' files, for stdout.
fn note_file_lines(o: &SyncOutcome, vault: &std::path::Path) -> Vec<String> {
    let Some(notes) = &o.note_files else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    if !notes.written.is_empty() {
        lines.push("wrote the files of notes that changed on other devices.".to_string());
    }
    for n in &notes.attention {
        lines.push(notice_line(n, vault));
    }
    if !notes.attention.is_empty() {
        lines.push(
            "`bookmole sync notes` lists the files left for you until each is settled.".into(),
        );
    }
    lines
}

/// What a sync left for later, for stderr.
fn warnings(o: &SyncOutcome) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    if let Some(notes) = &o.note_files {
        for u in &notes.unwritten {
            let why = match u.reason {
                UnwrittenReason::TooLarge => "its text is longer than a note may be",
                UnwrittenReason::NotAFile => {
                    "a folder or link is where the file or one of its folders would be"
                }
                UnwrittenReason::Refused => "the disk refused the write",
            };
            lines.push(format!(
                "the file of note #{} was not written: {why}; the next sync tries again.",
                u.note_id
            ));
        }
        if let Some(failed) = &notes.failed {
            lines.push(format!(
                "work on notes' files stopped ({failed}); the notes synced all the same, and the \
                 next sync carries on."
            ));
        }
    }
    if let Some(files) = &o.files {
        if let Some(stopped) = files.stopped {
            lines.push(format!(
                "book files were not sent: {}.",
                super::files::refusal_words(stopped)
            ));
        }
        if let Some(failed) = &files.failed {
            lines.push(format!(
                "work on book files stopped ({failed}); the books, notes and highlights synced \
                 all the same, and the next sync carries on."
            ));
        }
        if files.waiting {
            lines.push(
                "some book files still wait to be sent or fetched; `bookmole files transfers` \
                 says which and why."
                    .to_string(),
            );
        }
    }
    lines.extend(too_large_lines(&o.too_large));
    if let Some(covers) = &o.covers {
        if let Some(stopped) = covers.stopped {
            lines.push(format!(
                "covers were not sent: {}.",
                super::files::refusal_words(stopped)
            ));
        }
        if let Some(failed) = &covers.failed {
            lines.push(format!(
                "work on covers stopped ({failed}); the books, notes and highlights synced all \
                 the same, and the next sync carries on."
            ));
        }
        if covers.waiting {
            lines.push(
                "some covers still wait to be sent or to arrive; later syncs carry on.".to_string(),
            );
        }
        if covers.declined {
            lines.push(
                "a cover another device named was refused here and is not shown: it is larger \
                 than a cover may be, or not an image bookmole reads."
                    .to_string(),
            );
        }
    }
    if !o.held.is_empty() {
        lines.push(
            "some changes from other devices wait on others that have not arrived; the next \
             sync tries them again."
                .to_string(),
        );
    }
    if o.blocked {
        lines.push(
            "reading stopped at a change from a device the server does not list yet; the next \
             sync tries again."
                .into(),
        );
    }
    if o.needs_update {
        lines.push(
            "reading stopped at a change a newer version of bookmole wrote; update bookmole to \
             bring in the rest. what changed here was still sent."
                .into(),
        );
    }
    if o.copied_here {
        lines.push(
            "another copy of this library, such as a copied data directory or a restored backup, \
             syncs as this device; on one of the two, `bookmole sync leave`, then join again."
                .into(),
        );
    }
    if o.copied_elsewhere {
        lines.push(
            "two copies of another device's library sync as that one device; on one of the two, \
             leave and join again."
                .into(),
        );
    }
    lines
}

async fn notes(engine: &Engine, dismiss: Option<i64>) -> Result<()> {
    if let Some(id) = dismiss {
        if engine.dismiss_note_file_notice(id).await? {
            println!("no longer listed; its files are as they were.");
        } else {
            bail!("no notice {id} — `bookmole sync notes` lists them");
        }
        return Ok(());
    }
    let notices = engine.note_file_notices().await?;
    if notices.is_empty() {
        println!(
            "no file in the vault waits for you; `bookmole sync now` says when it keeps or \
             leaves one."
        );
        return Ok(());
    }
    for n in &notices {
        println!("{}  {}", n.id, notice_line(n, engine.vault_dir()));
    }
    println!("`bookmole sync notes --dismiss <id>` stops listing one; its files stay.");
    Ok(())
}

async fn recovery_code(engine: &Engine, quiet: bool) -> Result<()> {
    let code = engine.sync_recovery_code().await.map_err(explain)?;
    if !quiet {
        eprintln!(
            "the recovery code of the library this one syncs with. whoever has it can read and \
             change the library: keep it somewhere safe, and give it only to `bookmole sync join`."
        );
    }
    println!("{}", code.as_str());
    Ok(())
}

/// What joining the same library again does, said before anyone leaves.
const REJOIN: &str = "joining this library again later makes duplicates on every device: of books \
     without an ISBN and their highlights, of every copy and reading, and of lists and their \
     entries.";

async fn leave(engine: &Engine, yes: bool, quiet: bool) -> Result<()> {
    if engine.sync_status().await? == SyncStatus::Off {
        engine.leave_sync_library().await.map_err(explain)?;
        println!("this library does not sync; there is nothing to leave.");
        return Ok(());
    }
    if yes {
        if !quiet {
            eprintln!("{REJOIN}");
        }
    } else if !prompt::confirm(&format!(
        "{REJOIN}\nstop syncing on this device? everything here stays"
    ))? {
        println!("still syncing.");
        return Ok(());
    }
    engine.leave_sync_library().await.map_err(explain)?;
    println!("this device no longer syncs. every book, note and highlight here stays.");
    Ok(())
}

fn ids(ids: &[i64]) -> String {
    ids.iter()
        .map(|id| format!("#{id}"))
        .collect::<Vec<_>>()
        .join(", ")
}

async fn book_line(engine: &Engine, book_id: i64) -> Result<String> {
    Ok(engine
        .get_book(book_id)
        .await?
        .map_or_else(|| format!("#{book_id}"), |b| crate::render::book_line(&b)))
}

/// What `sync not-duplicates` marks.
#[derive(Clone, Copy, ValueEnum)]
pub enum Kind {
    Copies,
    Readings,
    Books,
}

impl Kind {
    fn engine(self) -> DuplicateKind {
        match self {
            Kind::Copies => DuplicateKind::Copies,
            Kind::Readings => DuplicateKind::Readings,
            Kind::Books => DuplicateKind::Books,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Kind::Copies => "copies",
            Kind::Readings => "readings",
            Kind::Books => "books",
        }
    }
}

async fn duplicates(engine: &Engine, marked: bool) -> Result<()> {
    let lines = if marked {
        let found = engine.marked_not_duplicates().await?;
        if found.is_empty() {
            vec![
                "nothing is marked as not duplicates; \
                 `bookmole sync not-duplicates <kind> <ids>...` marks a group."
                    .into(),
            ]
        } else {
            let mut lines = vec![
                "marked as not duplicates, and left out of `bookmole sync duplicates`; \
                 `bookmole sync not-duplicates --undo <kind> <ids>...` lists a group again:"
                    .into(),
            ];
            lines.extend(group_lines(engine, &found, false).await?);
            lines
        }
    } else {
        let found = engine.possible_duplicates().await?;
        let mut lines = if found.is_empty() {
            vec!["nothing here looks recorded twice.".into()]
        } else {
            group_lines(engine, &found, true).await?
        };
        if !found.is_empty() {
            lines.push(
                "if a group is two things, not one recorded twice, \
                 `bookmole sync not-duplicates <kind> <ids>...` keeps it out of this list."
                    .into(),
            );
        }
        if !engine.marked_not_duplicates().await?.is_empty() {
            lines.push(
                "groups marked as not duplicates are left out; \
                 `bookmole sync duplicates --marked` lists them."
                    .into(),
            );
        }
        lines
    };
    for line in lines {
        println!("{line}");
    }
    Ok(())
}

async fn not_duplicates(engine: &Engine, kind: Kind, ids: &[i64], undo: bool) -> Result<()> {
    let named = format!("{} {}", kind.name(), self::ids(ids));
    if undo {
        if engine.unmark_not_duplicates(kind.engine(), ids).await? {
            println!("took back the marks between {named}; `bookmole sync duplicates` lists them.");
        } else {
            println!(
                "no two of {named} were marked as not duplicates; \
                 `bookmole sync duplicates --marked` lists what is."
            );
        }
        return Ok(());
    }
    match engine.mark_not_duplicates(kind.engine(), ids).await {
        Err(e @ (EngineError::NotFound(_) | EngineError::InvalidInput(_))) => {
            bail!("{e}; `bookmole sync duplicates` lists the groups and their ids")
        }
        other => other?,
    }
    println!(
        "marked {named} as not duplicates; `bookmole sync duplicates` leaves them out until \
         another joins them."
    );
    Ok(())
}

/// The groups of `found`, each under a line saying what they are; with `fold`, each such line
/// names the command that folds one of them into another.
async fn group_lines(
    engine: &Engine,
    found: &PossibleDuplicates,
    fold: bool,
) -> Result<Vec<String>> {
    let how = |command: &str| {
        if fold {
            format!("; `bookmole {command} <duplicate> <keep>` folds one into the other:")
        } else {
            ":".into()
        }
    };
    let mut lines = Vec::new();
    if !found.copies.is_empty() {
        lines.push(format!(
            "copies of one book of the same form and tenure{}",
            how("sync merge-copies")
        ));
        for g in &found.copies {
            let book = book_line(engine, g.book_id).await?;
            lines.push(format!("  {book}: copies {}", ids(&g.copy_ids)));
        }
    }
    if !found.readings.is_empty() {
        lines.push(format!(
            "readings that may be one read{}",
            how("sync merge-readings")
        ));
        for g in &found.readings {
            let book = book_line(engine, g.book_id).await?;
            let why = match g.alike {
                ReadingsAlike::FinishedSameDay => "finished the same day",
                ReadingsAlike::PutDownSameStart => "put down, begun the same day",
            };
            lines.push(format!(
                "  {book}: readings {} ({why})",
                ids(&g.reading_ids)
            ));
        }
    }
    if !found.books.is_empty() {
        lines.push(format!("books that may be one book{}", how("merge")));
        for g in &found.books {
            let why: Vec<&str> = g
                .alike
                .iter()
                .map(|a| match a {
                    BooksAlike::TitleAndAuthor => "same title and author",
                    BooksAlike::OpenLibraryId => "same Open Library id",
                    BooksAlike::GoogleBooksId => "same Google Books id",
                    BooksAlike::SameIdentifier => "same DOI or arXiv id",
                })
                .collect();
            lines.push(format!("  {} ({})", ids(&g.book_ids), why.join(", ")));
            for &id in &g.book_ids {
                lines.push(format!("    {}", book_line(engine, id).await?));
            }
        }
    }
    Ok(lines)
}

#[derive(Clone, Copy)]
enum Merge {
    Copies,
    Readings,
}

async fn merge(engine: &Engine, what: Merge, duplicate: i64, keep: i64, yes: bool) -> Result<()> {
    let noun = match what {
        Merge::Copies => "copy",
        Merge::Readings => "reading",
    };
    if !yes
        && !prompt::confirm(&format!(
            "fold {noun} #{duplicate} into {noun} #{keep}, keeping #{keep}'s details? \
             one of the two is deleted"
        ))?
    {
        println!("cancelled.");
        return Ok(());
    }
    let stays = match what {
        Merge::Copies => engine.merge_copies(keep, duplicate).await?,
        Merge::Readings => engine.merge_readings(keep, duplicate).await?,
    };
    println!(
        "folded {noun}s #{duplicate} and #{keep} into {noun} #{stays}, with #{keep}'s details."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use bookmole::SyncConflict;

    use super::*;

    /// A library or server of a newer version, a newer registry among them, asks for an update.
    #[test]
    fn a_library_a_newer_version_used_asks_for_an_update() {
        let said = explain(EngineError::Sync(SyncError::SchemaMismatch)).to_string();
        assert!(said.ends_with("update bookmole, then try again"), "{said}");
    }

    /// A create repeated after its lost answer, refused for what became of the library it made,
    /// says what running it again does; other refusals read as anywhere else.
    #[test]
    fn a_create_refused_for_its_own_library_says_what_running_it_again_does() {
        let said = refused_create(EngineError::Sync(SyncError::LibraryDeleted)).to_string();
        assert!(said.contains("make a new one"), "{said}");
        let said = refused_create(EngineError::Sync(SyncError::LibraryLapsed)).to_string();
        assert!(said.contains("renew it"), "{said}");
        assert!(!said.contains("sync renew"), "{said}");
        let said = refused_create(EngineError::Sync(SyncError::SchemaMismatch)).to_string();
        assert!(said.ends_with("update bookmole, then try again"), "{said}");
    }

    #[test]
    fn a_remake_nothing_carries_on_says_how_to_start_it_again_or_drop_it() {
        let hosted = HostedLinkStatus {
            site: "https://site.example.test".into(),
            server: "https://sync.example.test".into(),
            account_page: "https://site.example.test/account".into(),
            stage: Some(HostedLinkStage::Linked),
            remake_waiting: true,
        };
        let said = hosted_lines(&hosted, 0).join("\n");
        assert!(said.contains("`bookmole sync link --remake`"), "{said}");
        assert!(said.contains("`bookmole sync link --abandon`"), "{said}");
        let linked = HostedLinkStatus {
            remake_waiting: false,
            ..hosted
        };
        let said = hosted_lines(&linked, 0).join("\n");
        assert!(!said.contains("--remake"), "{said}");
    }

    #[test]
    fn a_sync_that_moved_nothing_says_so_and_never_counts() {
        let quiet = summary(&SyncOutcome::default());
        assert_eq!(quiet, ["nothing to send or bring in."]);
        assert!(warnings(&SyncOutcome::default()).is_empty());
        let busy = SyncOutcome {
            sent: true,
            received: true,
            duplicates_arrived: Some(true),
            held: vec![SyncRow {
                collection: "highlights".into(),
                key: None,
            }],
            ..SyncOutcome::default()
        };
        let lines = summary(&busy).join("\n") + &warnings(&busy).join("\n");
        assert!(!lines.chars().any(|c| c.is_ascii_digit()), "{lines}");
        assert!(lines.contains("`bookmole sync duplicates`"), "{lines}");
    }

    #[test]
    fn a_file_left_for_the_reader_is_named_with_where_it_is_and_what_settles_it() {
        let vault = std::path::Path::new("/library/vault");
        let notice = |kind, copy: Option<&str>, moved_to: Option<&str>| NoteFileNotice {
            id: 3,
            kind,
            note_id: Some(4),
            title: "Prelude".into(),
            file: "middlemarch/prelude.md".into(),
            copy: copy.map(Into::into),
            moved_to: moved_to.map(Into::into),
            at: 0,
        };
        let o = SyncOutcome {
            note_files: Some(bookmole::NoteFilesOutcome {
                written: vec![4],
                attention: vec![
                    notice(
                        NoteFileNoticeKind::Conflict,
                        Some("middlemarch/prelude.conflict.md"),
                        None,
                    ),
                    notice(
                        NoteFileNoticeKind::LeftAfterMove,
                        None,
                        Some("eliot/prelude.md"),
                    ),
                    notice(NoteFileNoticeKind::LeftAfterDelete, None, None),
                ],
                unwritten: vec![bookmole::NoteFileUnwritten {
                    note_id: 9,
                    reason: UnwrittenReason::NotAFile,
                }],
                failed: None,
            }),
            ..SyncOutcome::default()
        };
        let lines = note_file_lines(&o, vault);
        assert_eq!(lines.len(), 5, "{lines:?}");
        assert!(lines[0].starts_with("wrote the files"), "{lines:?}");
        assert!(
            lines[1].contains("/library/vault/middlemarch/prelude.conflict.md"),
            "{lines:?}"
        );
        assert!(
            lines[2].contains("/library/vault/eliot/prelude.md"),
            "{lines:?}"
        );
        assert!(lines[3].contains("deleted on another device"), "{lines:?}");
        assert!(lines[4].contains("`bookmole sync notes`"), "{lines:?}");
        let warned = warnings(&o);
        assert!(warned[0].starts_with("the file of note #9"), "{warned:?}");
        assert!(note_file_lines(&SyncOutcome::default(), vault).is_empty());
    }

    #[test]
    fn a_row_too_long_to_sync_names_its_note_and_book() {
        let titled = |id, title: &str| bookmole::SyncTitled {
            id,
            title: Some(title.into()),
        };
        let o = SyncOutcome {
            too_large: vec![SyncRowTooLarge {
                row: SyncRow {
                    collection: "note_bodies".into(),
                    key: Some("[4]".into()),
                },
                field: "body".into(),
                place: SyncRowPlace {
                    book: Some(titled(7, "Middlemarch")),
                    note: Some(titled(4, "Prelude")),
                },
            }],
            ..SyncOutcome::default()
        };
        let lines = warnings(&o);
        assert!(
            lines[0].starts_with("`body` of note \"Prelude\" of book \"Middlemarch\" is too long"),
            "{lines:?}"
        );
    }

    #[test]
    fn a_conflict_names_the_field_and_whose_edit_was_kept() {
        let o = SyncOutcome {
            conflicts: vec![SyncConflict {
                row: SyncRow {
                    collection: "books".into(),
                    key: Some("[7]".into()),
                },
                field: "title".into(),
                remote_won: true,
                place: SyncRowPlace::default(),
            }],
            refused_notes: vec![12, 15],
            ..SyncOutcome::default()
        };
        let lines = summary(&o);
        assert!(lines[1].contains("books [7] `title`"), "{lines:?}");
        assert!(lines[1].contains("another device's"), "{lines:?}");
        assert!(lines[2].ends_with("#12, #15"), "{lines:?}");
    }

    #[test]
    fn a_sync_says_when_an_update_is_needed_and_when_a_device_was_copied() {
        let o = SyncOutcome {
            needs_update: true,
            copied_here: true,
            copied_elsewhere: true,
            ..SyncOutcome::default()
        };
        let lines = warnings(&o).join("\n");
        assert!(lines.contains("update bookmole"), "{lines}");
        assert!(lines.contains("syncs as this device"), "{lines}");
        assert!(lines.contains("another device's library"), "{lines}");
        assert!(!lines.chars().any(|c| c.is_ascii_digit()), "{lines}");
    }

    #[test]
    fn a_kept_conflict_names_its_note_and_says_when_the_note_is_gone() {
        let n = SyncNotice {
            id: 4,
            rev: 1,
            at: 0,
            told: SyncTold::Conflict {
                row: SyncRow {
                    collection: "note_bodies".into(),
                    key: Some("[9]".into()),
                },
                field: "body".into(),
                remote_won: false,
            },
            place: SyncRowPlace {
                book: None,
                note: Some(bookmole::SyncTitled {
                    id: 9,
                    title: Some("Prelude".into()),
                }),
            },
            place_removed: true,
        };
        let line = told_line(&n);
        assert!(line.starts_with("note \"Prelude\" `body`"), "{line}");
        assert!(line.contains("this device's"), "{line}");
        assert!(line.ends_with("(removed since)"), "{line}");
        let stops = SyncStops {
            at: 0,
            needs_update: true,
            blocked: false,
            files_stopped: None,
            covers_stopped: None,
        };
        assert_eq!(stops_lines(&stops).len(), 1);
    }
}
