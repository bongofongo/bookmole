//! The book store: where a library's ebook files live, and Bookmole's own folder of them.

use std::path::Path;

use anyhow::{Result, bail};
use bookmole::{
    AddOutcome, CalibreCopyOutcome, CalibreCopyReport, DropOutcome, Engine, EngineError,
    FetchOutcome, FileHome, FileRefusal, FileTransfer, FilesPaused, MoveOutcome, Presence,
    StoreLocation, StoreState, StoredFile, SyncedFile,
};

use super::resolve_one;

pub async fn status(engine: &Engine) -> Result<()> {
    let home = engine.file_home().await?;
    let location = engine.store_location().await?;
    println!("home      {}", home_word(home.home));
    println!("folder    {}", location_line(&location));
    if home.home == FileHome::Bookmole && home.calibre_copy_done_at.is_none() {
        println!();
        println!("the copy from calibre is not finished: bookmole files copy-from-calibre --yes");
    }
    Ok(())
}

pub async fn home(engine: &Engine, to: Option<&str>, yes: bool) -> Result<()> {
    let Some(to) = to else {
        return status(engine).await;
    };
    match to {
        "calibre" => {
            engine.set_file_home(FileHome::Calibre).await?;
            println!("calibre is the home of this library's files.");
            println!(
                "files already in {} stay there and are still listed (bookmole files list BOOK).",
                engine.store_location().await?.root.display()
            );
            Ok(())
        }
        "bookmole" => {
            let location = engine.store_location().await?;
            if !yes {
                let preview = engine.copy_from_calibre(true).await?;
                println!(
                    "Making Bookmole the home copies each file calibre holds into {} once.",
                    location.root.display()
                );
                println!(
                    "calibre's library is left as it is, so these books take twice the disk until \
                     you remove one copy. After the copy, changes made in calibre are not followed."
                );
                print_copy(&preview);
                println!("make Bookmole the home and copy: bookmole files home bookmole --yes");
                return Ok(());
            }
            engine.set_file_home(FileHome::Bookmole).await?;
            println!("Bookmole is the home of this library's files.");
            copy(engine, true).await
        }
        other => bail!("'{other}' is not a home of files: calibre | bookmole"),
    }
}

pub async fn location(
    engine: &Engine,
    path: Option<&Path>,
    default: bool,
    adopt: bool,
) -> Result<()> {
    let chosen = match path {
        Some(p) => Some(std::path::absolute(p)?),
        None => None,
    };
    if adopt && chosen.is_none() && !default {
        bail!(
            "name the folder to adopt: bookmole files location PATH --adopt (or --default --adopt)"
        );
    }
    let location = if default || chosen.is_some() {
        match engine.set_store_location(chosen.as_deref(), adopt).await {
            Ok(l) => l,
            Err(EngineError::StoreNeedsAdopting { root, reason }) => {
                let target = if chosen.is_some() {
                    root.display().to_string()
                } else {
                    "--default".to_string()
                };
                bail!(
                    "{reason}. Nothing was written. If it is this library's book store, take it \
                     back with: bookmole files location {target} --adopt"
                )
            }
            Err(e) => return Err(e.into()),
        }
    } else {
        engine.store_location().await?
    };
    println!("{}", location_line(&location));
    if let Some(a) = location.adoption {
        println!(
            "adopted: {} recorded file(s) found in place, {} recorded file(s) not there, {} \
             file(s) the records do not know",
            a.present, a.missing, a.unknown
        );
        if a.other_library {
            println!(
                "another library had marked this folder. If it still uses it, it will lose it. \
                 Files at this library's paths that differ from its records are left as they \
                 are, and this library's copies will be stored beside them."
            );
        }
    }
    if chosen.is_some() || default {
        eprintln!(
            "no file was moved: a folder you moved yourself is found again here. A new folder \
             must be empty; it gets one small marker file naming it this library's store."
        );
    }
    Ok(())
}

pub async fn add(engine: &Engine, book: &str, path: &Path) -> Result<()> {
    let book = resolve_one(engine, book).await?;
    let id = book.id.expect("a stored book has an id");
    let added = match engine.add_stored_file(id, path).await {
        Ok(a) => a,
        Err(e @ EngineError::StoreUnavailable { .. }) => {
            bail!("{e}. Nothing was copied. Point at the folder: bookmole files location PATH")
        }
        Err(e) => return Err(e.into()),
    };
    let what = match added.outcome {
        AddOutcome::Added => "added",
        AddOutcome::AlreadyHeld => "already held",
        AddOutcome::Restored => "put back",
    };
    println!("{what:<13} {}", file_line(&added.file));
    Ok(())
}

pub async fn list(engine: &Engine, book: Option<&str>) -> Result<()> {
    let Some(book) = book else {
        let files = engine.all_stored_files(-1, 0).await?;
        if files.is_empty() {
            println!("the book store records no file yet: bookmole files add BOOK PATH");
            return Ok(());
        }
        for f in &files {
            let title = f.book_title.as_deref().unwrap_or("");
            println!("{}  {title}", file_line(f));
        }
        hint_beside(&files);
        return Ok(());
    };
    let book = resolve_one(engine, book).await?;
    let id = book.id.expect("a stored book has an id");
    let files = engine.stored_files(id).await?;
    if files.is_empty() {
        println!("the book store holds no file of this book: bookmole files add BOOK PATH");
        return Ok(());
    }
    print_files(&files);
    hint_beside(&files);
    Ok(())
}

pub async fn verify(engine: &Engine, book: Option<&str>) -> Result<()> {
    let id = match book {
        Some(b) => resolve_one(engine, b).await?.id,
        None => None,
    };
    let files = engine.verify_stored_files(id).await?;
    if files.is_empty() {
        println!("the book store holds no file to verify.");
        return Ok(());
    }
    print_files(&files);
    hint_beside(&files);
    Ok(())
}

fn hint_beside(files: &[StoredFile]) {
    if files
        .iter()
        .any(|f| matches!(f.presence, Presence::Differs | Presence::Damaged))
    {
        eprintln!(
            "for a file that is damaged or differs from the record, adding the book's file again \
             stores a good copy beside it (bookmole files add BOOK PATH); the old file is left \
             where it is and listed by `bookmole files unreferenced`."
        );
    }
}

pub async fn unreferenced(engine: &Engine) -> Result<()> {
    let files = engine.unreferenced_stored_files().await?;
    let left = engine.left_book_files().await?;
    if files.is_empty() && left.is_empty() {
        println!("every file in the book store belongs to a book.");
        return Ok(());
    }
    print_files(&files);
    for f in &left {
        println!(
            "{}  {} bytes  {}  of {}, removed for good",
            f.sha256,
            f.size,
            engine.left_book_file_path(f).display(),
            f.title
        );
    }
    println!("    bookmole files remove <id or hash>");
    Ok(())
}

/// Removes this computer's copy of a file of no book, after a preview.
pub async fn remove_of_no_book(engine: &Engine, file: &str, yes: bool) -> Result<()> {
    if let Ok(id) = file.trim_start_matches('#').parse::<i64>() {
        let listed = engine.unreferenced_stored_files().await?;
        let Some(f) = listed.iter().find(|f| f.id == id) else {
            bail!("no file of no book has id {id} — try `bookmole files unreferenced`");
        };
        let at = f.path.as_ref().map_or_else(
            || "(not on this computer)".to_string(),
            |p| p.display().to_string(),
        );
        if !yes {
            println!("would remove {at} from this computer, if its bytes are the recorded ones");
            println!("remove: bookmole files remove {id} --yes");
            return Ok(());
        }
        let removed = engine.remove_file_of_no_book(id).await?;
        println!("removed {}", removed.path.display());
        if removed.still_named {
            println!("sync still names this file, so the server keeps its copy");
        } else {
            println!("the server's copy goes once every device has let go of it");
        }
        return Ok(());
    }
    let left = engine.left_book_files().await?;
    let Some(f) = left.iter().find(|f| f.sha256 == file) else {
        bail!("no file of no book is '{file}' — try `bookmole files unreferenced`");
    };
    if !yes {
        println!(
            "would remove {} (of {}) from this computer, if its bytes are the recorded ones",
            engine.left_book_file_path(f).display(),
            f.title
        );
        println!("remove: bookmole files remove {file} --yes");
        return Ok(());
    }
    let path = engine.remove_left_book_file(file).await?;
    println!("removed {}", path.display());
    Ok(())
}

pub async fn copy(engine: &Engine, yes: bool) -> Result<()> {
    if engine.file_home().await?.home != FileHome::Bookmole {
        println!("calibre is the home of this library's files: bookmole files home bookmole");
        return Ok(());
    }
    let report = match engine.copy_from_calibre(!yes).await {
        Ok(r) => r,
        Err(e @ EngineError::StoreUnavailable { .. }) => {
            bail!(
                "{e}. What was copied is kept; run this again once the folder is back \
                 (or point at it: bookmole files location PATH)"
            )
        }
        Err(e) => return Err(e.into()),
    };
    print_copy(&report);
    if !yes && report.done_at.is_none() {
        println!("copy: bookmole files copy-from-calibre --yes");
    }
    Ok(())
}

pub async fn tidy(engine: &Engine, yes: bool) -> Result<()> {
    let location = engine.store_location().await?;
    if location.state != StoreState::Ready {
        println!("{}", location_line(&location));
        println!("nothing can move until the folder is back: bookmole files location PATH");
        return Ok(());
    }
    let moves = engine.tidy_stored_files(!yes).await?;
    if moves.is_empty() {
        println!("every folder already matches its book's title and authors.");
        return Ok(());
    }
    for m in &moves {
        let what = match &m.outcome {
            MoveOutcome::WouldMove => "would move".to_string(),
            MoveOutcome::Moved => "moved".to_string(),
            MoveOutcome::Failed(e) => format!("not moved ({e})"),
        };
        println!("{what:<13} #{:<5} {} -> {}", m.book_id, m.from, m.to);
    }
    if !yes {
        println!("move them: bookmole files tidy --yes");
    }
    Ok(())
}

pub async fn transfers(engine: &Engine, book: Option<&str>) -> Result<()> {
    let id = match book {
        Some(b) => resolve_one(engine, b).await?.id,
        None => None,
    };
    let sync = engine.stored_file_sync(id).await?;
    if sync.files.is_empty() {
        println!("sync carries no book file yet: bookmole files add BOOK PATH");
    }
    for f in &sync.files {
        println!("{}", synced_line(f));
    }
    match sync.paused {
        Some(FilesPaused::SyncOff) => eprintln!(
            "this library does not sync, so no file moves: bookmole sync create SERVER, or \
             bookmole sync join SERVER"
        ),
        Some(FilesPaused::CalibreHome) => eprintln!(
            "this library's files live in calibre on this computer, so none is sent or fetched \
             here: bookmole files home bookmole"
        ),
        None => {}
    }
    Ok(())
}

pub async fn fetch(engine: &Engine, book: &str) -> Result<()> {
    let book = resolve_one(engine, book).await?;
    let id = book.id.expect("a stored book has an id");
    let files = engine.stored_file_sync(Some(id)).await?.files;
    let wanted: Vec<&SyncedFile> = files
        .iter()
        .filter(|f| f.file.presence != Presence::Present)
        .collect();
    if files.is_empty() {
        println!("sync carries no file of this book: bookmole files add BOOK PATH");
        return Ok(());
    }
    if wanted.is_empty() {
        println!("this computer holds every file of this book.");
        return Ok(());
    }
    for f in wanted {
        match engine.fetch_stored_file(f.file.id).await {
            Ok(FetchOutcome::Here(file)) => println!("fetched      {}", file_line(&file)),
            Ok(FetchOutcome::Waiting { transfer, failed }) => {
                println!(
                    "not here yet {}  {}",
                    file_line(&f.file),
                    transfer_words(transfer)
                );
                if let Some(failed) = failed {
                    eprintln!("{failed}; `bookmole sync now` carries the request on.");
                }
            }
            Err(e @ EngineError::StoreUnavailable { .. }) => {
                bail!("{e}. Nothing was fetched. Point at the folder: bookmole files location PATH")
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

pub async fn drop_copies(engine: &Engine, book: &str, yes: bool) -> Result<()> {
    let book = resolve_one(engine, book).await?;
    let id = book.id.expect("a stored book has an id");
    let here: Vec<SyncedFile> = engine
        .stored_file_sync(Some(id))
        .await?
        .files
        .into_iter()
        .filter(|f| f.file.presence == Presence::Present)
        .collect();
    if here.is_empty() {
        println!("this computer holds no file of this book that sync carries.");
        return Ok(());
    }
    if !yes {
        for f in &here {
            println!("would let go {}", file_line(&f.file));
        }
        println!(
            "a copy is let go only once the sync server holds the file whole; the record stays, \
             and `bookmole files fetch BOOK` brings the file back."
        );
        println!("let go: bookmole files drop BOOK --yes");
        return Ok(());
    }
    for f in &here {
        match engine.drop_stored_file_copy(f.file.id).await? {
            DropOutcome::Dropped => println!("let go       {}", file_line(&f.file)),
            DropOutcome::Kept => println!(
                "kept         {}  (not on the sync server yet, or something written here is not \
                 sent: bookmole sync now, then try again)",
                file_line(&f.file)
            ),
        }
    }
    Ok(())
}

fn synced_line(f: &SyncedFile) -> String {
    let line = format!("#{:<5} {}", f.file.id, file_line(&f.file));
    match f.transfer {
        FileTransfer::Idle => line,
        t => format!("{line}\n              {}", transfer_words(t)),
    }
}

fn transfer_words(t: FileTransfer) -> String {
    match t {
        FileTransfer::Idle => "nothing waits".into(),
        FileTransfer::ToSend { refused: None } => "waiting to be sent".into(),
        FileTransfer::ToSend { refused: Some(r) } => {
            format!("waiting to be sent: {}", refusal_words(r))
        }
        FileTransfer::ToFetch {
            chunks_done,
            chunks,
            refused: None,
        } => format!("asked for here; {chunks_done} of {chunks} parts have arrived"),
        FileTransfer::ToFetch {
            refused: Some(r), ..
        } => format!("asked for here: {}", refusal_words(r)),
        FileTransfer::Fetching {
            chunks_done,
            chunks,
        } => format!("being fetched; {chunks_done} of {chunks} parts have arrived"),
    }
}

/// Why a file waits, as the reader is told it.
pub(crate) fn refusal_words(r: FileRefusal) -> &'static str {
    match r {
        FileRefusal::NotOffered => "the sync server does not take files",
        FileRefusal::NotEntitled => {
            "the library may not store files on the sync server now; fetching still works"
        }
        FileRefusal::OverAllowance => {
            "the library is over its allowance of stored files; books and notes still sync"
        }
        FileRefusal::LibraryFull => "the sync server has no room for another file of this library",
        FileRefusal::TooLarge => "the file is larger than the sync server takes",
        FileRefusal::NotOnServer => "the device that holds it has not sent it yet",
        FileRefusal::Damaged => {
            "what the sync server sent failed its check and was thrown away; it is tried again"
        }
        FileRefusal::NotHeld => "this computer does not hold the bytes its record names",
        FileRefusal::TryLater => "the sync server refused it for now; it is tried again",
    }
}

fn print_copy(report: &CalibreCopyReport) {
    if let Some(done) = report.done_at {
        println!(
            "the copy from calibre finished {}; changes made in calibre since are not followed.",
            date(done)
        );
        if report.entries.is_empty() {
            return;
        }
    }
    for e in &report.entries {
        let what = match &e.outcome {
            CalibreCopyOutcome::WouldCopy => "would copy".to_string(),
            CalibreCopyOutcome::Copied => "copied".to_string(),
            CalibreCopyOutcome::AlreadyHeld => "already held".to_string(),
            CalibreCopyOutcome::SourceMissing => "not on disk".to_string(),
            CalibreCopyOutcome::NotRecorded => {
                "not recorded (bookmole calibre import records and copies it)".to_string()
            }
            CalibreCopyOutcome::Failed(why) => format!("failed ({why})"),
        };
        let source = e
            .source
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| format!("calibre book {}", e.calibre_uuid));
        println!("{what:<13} #{:<5} {source}", e.book_id);
    }
    if report.total_files > 0 {
        let verb = if report.dry_run {
            "would copy"
        } else {
            "copied"
        };
        let disk = match report.total_bytes {
            Some(bytes) if report.dry_run => format!(", taking {} more disk", size(bytes)),
            Some(bytes) => format!(", which took {} more disk", size(bytes)),
            None => String::new(),
        };
        println!("{verb} {} file(s){disk}", report.total_files);
    }
    if !report.dry_run && report.done_at.is_none() && !report.entries.is_empty() {
        println!(
            "the copy is not finished until every file is in; run it again any time to carry \
             on: bookmole files copy-from-calibre --yes"
        );
    }
}

fn print_files(files: &[StoredFile]) {
    for f in files {
        println!("{}", file_line(f));
        if let Some(planned) = &f.planned_path {
            println!("              would move to {planned} (bookmole files tidy)");
        }
    }
}

fn file_line(f: &StoredFile) -> String {
    let book = f
        .book_id
        .map(|b| format!("#{b}"))
        .unwrap_or_else(|| "no book".into());
    let place = f
        .path
        .as_ref()
        .map(|p| p.display().to_string())
        .or_else(|| f.rel_path.clone())
        .unwrap_or_else(|| "not on this device".into());
    format!(
        "{:<12} {book:<7} {:<5} {:>9}  {place}",
        presence_word(f.presence),
        f.format,
        size(f.size)
    )
}

fn presence_word(p: Presence) -> &'static str {
    match p {
        Presence::Present => "here",
        Presence::Missing => "missing",
        Presence::Damaged => "damaged",
        Presence::Differs => "differs",
        Presence::Unavailable => "unreachable",
        Presence::Moving => "moving",
        Presence::NotHere => "elsewhere",
        Presence::Refused => "refused",
    }
}

fn home_word(h: FileHome) -> &'static str {
    match h {
        FileHome::Calibre => "calibre",
        FileHome::Bookmole => "bookmole",
    }
}

fn location_line(l: &StoreLocation) -> String {
    let default = if l.is_default { " (default)" } else { "" };
    let state = match l.state {
        StoreState::Ready => String::new(),
        StoreState::Missing if l.is_default => {
            " — missing. No file is taken for gone; to make the folder again: bookmole files \
             location --default --adopt"
                .into()
        }
        StoreState::Missing => {
            " — missing; if it is on a drive, connect it. No file is taken for gone.".into()
        }
        StoreState::NotThisStore => format!(
            " — not marked as this library's book store (an empty mount point, or a folder whose \
             marker was lost). Connect the drive; or, if this is the store, take it back: \
             bookmole files location {} --adopt",
            if l.is_default {
                "--default".to_string()
            } else {
                l.root.display().to_string()
            }
        ),
        StoreState::NotCreated => " — set up when the first file is added".into(),
        other => format!(" — {other}"),
    };
    let cloud = match &l.cloud {
        Some(c) => format!(
            "\nwarning: another program also syncs this folder ({}). Bookmole compares each \
             file's size whenever it lists it; `bookmole files verify` checks its content.",
            c.root.display()
        ),
        None => String::new(),
    };
    format!("{}{default}{state}{cloud}", l.root.display())
}

fn size(bytes: i64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn date(unix: i64) -> String {
    time::OffsetDateTime::from_unix_timestamp(unix)
        .map(|t| t.date().to_string())
        .unwrap_or_else(|_| unix.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_as_a_person_would_say_them() {
        assert_eq!(size(17), "17 B");
        assert_eq!(size(2048), "2.0 KB");
        assert_eq!(size(3 * 1024 * 1024 + 1024 * 512), "3.5 MB");
    }
}
