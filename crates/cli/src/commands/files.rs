//! The book store: where a library's ebook files live, and Bookmole's own folder of them.

use std::path::Path;

use anyhow::{Result, bail};
use bookmole::{
    AddOutcome, CalibreCopyOutcome, CalibreCopyReport, Engine, EngineError, FileHome, MoveOutcome,
    Presence, StoreLocation, StoreState, StoredFile,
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

pub async fn list(engine: &Engine, book: &str) -> Result<()> {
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
    if files.is_empty() {
        println!("every file in the book store belongs to a book.");
        return Ok(());
    }
    print_files(&files);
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
    let mut bytes: i64 = 0;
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
        if matches!(
            e.outcome,
            CalibreCopyOutcome::WouldCopy | CalibreCopyOutcome::Copied
        ) {
            bytes += e.size.unwrap_or(0);
        }
        let source = e
            .source
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| format!("calibre book {}", e.calibre_uuid));
        println!("{what:<13} #{:<5} {source}", e.book_id);
    }
    if bytes > 0 {
        let verb = if report.dry_run { "would take" } else { "took" };
        println!("{verb} {} more disk", size(bytes));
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
