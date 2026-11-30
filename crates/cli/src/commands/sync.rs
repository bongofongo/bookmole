//! `bookmole sync`: turning sync on, syncing, and leaving. A recovery code never comes in as an
//! argument, where shell history and the process list would keep it, and goes out on stdout alone.

use std::io::{BufRead, IsTerminal};

use anyhow::{Result, anyhow, bail};
use bookmole::{
    BooksAlike, DuplicateKind, Engine, EngineError, PossibleDuplicates, ReadingsAlike, SyncError,
    SyncOutcome, SyncStatus,
};
use clap::{Subcommand, ValueEnum};

use crate::prompt;

const LABEL: &str = "This computer";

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
        /// What to call this device in `sync status`
        #[arg(long, default_value = LABEL)]
        label: String,
    },
    /// Join this library to a synced library, with its recovery code
    ///
    /// The code is read from a hidden prompt, or from the first line of stdin when that is not a
    /// terminal; it is never an argument. Every book here is kept and joins the library.
    Join {
        /// The server's address: https://host[:port] (http:// is accepted too)
        server: String,
        /// What to call this device in `sync status`
        #[arg(long, default_value = LABEL)]
        label: String,
    },
    /// Send what changed here and bring in what changed on other devices
    Now {
        /// Leave covers that changed on other devices for a later sync to fetch
        #[arg(long)]
        no_cover: bool,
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
    /// one Open Library or Google Books id. Groups marked with `sync not-duplicates` are left
    /// out. Nothing is changed.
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

pub async fn run(engine: &Engine, cmd: SyncCmd, quiet: bool) -> Result<()> {
    match cmd {
        SyncCmd::Status => status(engine).await,
        SyncCmd::Create { server, label } => create(engine, &server, &label, quiet).await,
        SyncCmd::Join { server, label } => join(engine, &server, &label).await,
        SyncCmd::Now { no_cover } => now(engine, no_cover, quiet).await,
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
        SyncError::Refused { .. } => {
            "check the address; if this device was removed from the library, \
             `bookmole sync leave` and join again with the recovery code"
        }
        SyncError::ClockSkew => "set this computer's clock right, then try again",
        SyncError::SchemaMismatch => "update bookmole, then try again",
        SyncError::Interrupted => "try again",
        SyncError::ServerLogChanged { .. } => LOG_CHANGED,
        SyncError::ChangeTooLarge { .. } => {
            "nothing here is lost, and changes from other devices still come in; writing the \
             field again does not clear it yet"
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
        SyncStatus::Off => println!(
            "sync is off for this library.\nturn it on with `bookmole sync create <server>`, \
             or join a synced library with `bookmole sync join <server>`."
        ),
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
            if let Some(problem) = state.last_problem {
                println!("the last sync stopped: {problem}");
                if matches!(problem, SyncError::ServerLogChanged { .. }) {
                    println!("{LOG_CHANGED}.");
                }
            }
        }
    }
    Ok(())
}

async fn create(engine: &Engine, server: &str, label: &str, quiet: bool) -> Result<()> {
    let code = engine
        .create_sync_library(server, label)
        .await
        .map_err(explain)?;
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

async fn join(engine: &Engine, server: &str, label: &str) -> Result<()> {
    let code = read_code()?;
    engine
        .join_sync_library(server, &code, label)
        .await
        .map_err(explain)?;
    println!(
        "joined. `bookmole sync now` brings in the library and sends the books that were here."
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

async fn now(engine: &Engine, no_cover: bool, quiet: bool) -> Result<()> {
    let outcome = engine.sync_now().await.map_err(explain)?;
    for line in summary(&outcome) {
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
        let row = match &c.row.key {
            Some(key) => format!("{} {key}", c.row.collection),
            None => c.row.collection.clone(),
        };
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
    if o.duplicates_arrived == Some(true) {
        lines.push(
            "some of what came in may already have been here; `bookmole sync duplicates` \
             shows what may be recorded twice."
                .to_string(),
        );
    }
    lines
}

/// What a sync left for later, for stderr.
fn warnings(o: &SyncOutcome) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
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
        lines.push(format!(
            "books without an ISBN that may be one book{}",
            how("merge")
        ));
        for g in &found.books {
            let why: Vec<&str> = g
                .alike
                .iter()
                .map(|a| match a {
                    BooksAlike::TitleAndAuthor => "same title and author",
                    BooksAlike::OpenLibraryId => "same Open Library id",
                    BooksAlike::GoogleBooksId => "same Google Books id",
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
    use bookmole::{SyncConflict, SyncRow};

    use super::*;

    /// A library or server of a newer version, a newer registry among them, asks for an update.
    #[test]
    fn a_library_a_newer_version_used_asks_for_an_update() {
        let said = explain(EngineError::Sync(SyncError::SchemaMismatch)).to_string();
        assert!(said.ends_with("update bookmole, then try again"), "{said}");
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
    fn a_conflict_names_the_field_and_whose_edit_was_kept() {
        let o = SyncOutcome {
            conflicts: vec![SyncConflict {
                row: SyncRow {
                    collection: "books".into(),
                    key: Some("[7]".into()),
                },
                field: "title".into(),
                remote_won: true,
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
}
