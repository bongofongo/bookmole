use std::path::Path;

use anyhow::{Result, bail};
use bookmole::{BookQuery, BookSort, Engine, NoteScope};

use super::resolve_one;
use crate::{prompt, render};

pub async fn add_isbn(engine: &Engine, isbn: &str, no_cover: bool) -> Result<()> {
    let outcome = engine.lookup_isbn_result(isbn).await?;
    for w in &outcome.warnings {
        eprintln!("warning: {w}");
    }
    let Some(found) = outcome.results.into_iter().next() else {
        bail!("no edition found for ISBN {isbn}");
    };
    let saved = engine
        .save_search_result_unrecorded(&found.book, &found.claims)
        .await?;
    if !no_cover && found.book.cover_url.is_some() {
        super::search::cover_for(engine, &saved).await;
    }
    println!("saved {}", render::book_line(&saved));
    Ok(())
}

pub async fn import_epub(engine: &Engine, path: &Path) -> Result<()> {
    let (book, said) = engine.import_epub_reported(path).await?;
    for w in &said {
        eprintln!("warning: {w}");
    }
    let mut stored = None;
    if let Some(id) = book.id {
        let report = engine.add_file_to_book(id, path).await?;
        if let Some(e) = report.store_error {
            eprintln!("not copied into the book store: {e}");
        }
        stored = report.store_file.and_then(|f| f.path);
    }
    println!("imported {}", render::book_line(&book));
    if let Some(at) = stored {
        println!("kept in the book store at {}", at.display());
    }
    if book.page_count.is_none() {
        println!("note: no page count found — set one with `progress` math in mind");
    }
    Ok(())
}

pub async fn list(engine: &Engine, limit: i64, sort: &str) -> Result<()> {
    let sort = match sort {
        "title" => BookSort::Title,
        "progress" => BookSort::Progress,
        "author" => BookSort::Author,
        "year" => BookSort::Year,
        "last-modified" | "last_modified" => BookSort::LastModified,
        other => {
            bail!("unknown sort '{other}' (last-modified | title | progress | author | year)")
        }
    };
    let books = engine.list_books(&BookQuery::new(limit, sort)).await?;
    if books.is_empty() {
        println!("library is empty — try `bookmole search` or `bookmole epub`");
        return Ok(());
    }
    for b in &books {
        println!("{}", render::book_line(b));
    }
    Ok(())
}

pub async fn show(engine: &Engine, selector: &str) -> Result<()> {
    let book = resolve_one(engine, selector).await?;
    print!("{}", render::book_details(&book));
    if let Some(id) = book.id {
        super::items::show_item(engine, id).await?;
    }
    let notes = engine.list_notes(NoteScope::of_book(book.id), None).await?;
    if !notes.is_empty() {
        println!("  {:<14} {}", "notes", notes.len());
    }
    if let Some(id) = book.id {
        let highlights = engine.list_highlights(id).await?;
        if !highlights.is_empty() {
            println!("  {:<14} {}", "highlights", highlights.len());
        }
        let readings = engine.list_readings(id).await?;
        for (i, r) in readings.iter().enumerate() {
            println!("  {}", render::reading_line(r, i + 1, readings.len()));
        }
    }
    Ok(())
}

pub async fn toc(engine: &Engine, selector: &str) -> Result<()> {
    let book = resolve_one(engine, selector).await?;
    let id = book.id.expect("a stored book has an id");
    let title = book.display_title();

    let Some(toc) = engine.table_of_contents(id).await? else {
        println!("{title}: no epub here to read a chapter list from.");
        println!("    bookmole epub <path>");
        return Ok(());
    };
    if toc.entries.is_empty() {
        println!("{title}: this epub carries no table of contents.");
        println!("    read from {}", short_sha(&toc.sha256));
        return Ok(());
    }

    println!("{title} — {} chapters", toc.entries.len());
    for e in &toc.entries {
        println!("  {}{}", "  ".repeat(e.depth), e.label);
    }
    println!("    read from {}", short_sha(&toc.sha256));
    Ok(())
}

fn short_sha(sha256: &str) -> String {
    sha256.chars().take(12).collect()
}

pub async fn remove(engine: &Engine, selector: &str, yes: bool) -> Result<()> {
    let book = resolve_one(engine, selector).await?;
    let id = book.id.expect("stored book has id");
    if !yes
        && !prompt::confirm(&format!(
            "move {} to Recently deleted on every device? it can be restored for 30 days",
            render::book_line(&book)
        ))?
    {
        println!("kept.");
        return Ok(());
    }
    let removed = engine.remove_book(id).await?;
    println!(
        "moved {} to Recently deleted; this computer removes it for good after {}",
        book.display_title(),
        render::date(removed.goes_after)
    );
    println!("    bookmole restore {id}");
    Ok(())
}

/// Removes a book for good now, from the library or Recently deleted, after showing what goes
/// and asking for its title.
pub async fn remove_now(engine: &Engine, selector: &str, title: Option<&str>) -> Result<()> {
    let (book, in_library) = match resolve_one(engine, selector).await {
        Ok(book) => (book, true),
        Err(_) => (resolve_removed(engine, selector).await?.book, false),
    };
    let id = book.id.expect("stored book has id");
    let name = book.display_title().to_string();
    println!(
        "removes {} for good, now, on every device:",
        render::book_line(&book)
    );
    println!("  its highlights, readings, copies, cards and places on lists go;");
    println!("  its notes stay, with no book; no file is deleted from disk.");
    println!("  it cannot be restored.");
    match title {
        Some(given) if given == name => {}
        Some(given) => bail!("'{given}' is not the title '{name}'; nothing was removed"),
        None => {
            let typed = prompt::get_user_input(&format!("type the title ({name}) to remove it: "))?;
            if typed != name {
                println!("kept. (or pass it: bookmole rm {id} --now --title \"{name}\")");
                return Ok(());
            }
        }
    }
    let title = name;
    let done = if in_library {
        engine.delete_book(id).await?
    } else {
        match engine.remove_for_good(id).await {
            Err(bookmole::EngineError::InLibrary { .. }) => {
                println!(
                    "{title} was brought back to the library before it could go; nothing was removed"
                );
                println!("    bookmole rm {id} --now");
                return Ok(());
            }
            done => done?,
        }
    };
    match done {
        bookmole::RemovedNow::Removed => {
            println!("removed {title} for good; other devices follow at their next sync");
        }
        bookmole::RemovedNow::AfterSync
            if engine
                .sync_schedule()
                .await
                .is_ok_and(|s| s.stopped_by == Some(bookmole::SyncError::LibraryDeleted)) =>
        {
            println!(
                "{title} waits in Recently deleted: the sync server deleted the library, so it \
                 goes for good after the first sync once this device moves to a library made \
                 anew (`bookmole sync remake`, or `sync follow` on the others), or at once if it \
                 leaves (`bookmole sync leave`, which keeps everything else)"
            );
        }
        bookmole::RemovedNow::AfterSync => println!(
            "{title} waits in Recently deleted and goes for good after the next sync \
             (bookmole sync)"
        ),
        bookmole::RemovedNow::RestoredElsewhere => {
            println!("another device brought {title} back before it could go; it is in the library")
        }
    }
    Ok(())
}

/// A book in Recently deleted named by `selector`: its id, or part of its title.
async fn resolve_removed(engine: &Engine, selector: &str) -> Result<bookmole::RemovedBook> {
    let removed = engine.removed_books().await?;
    let id = selector.trim_start_matches('#').parse::<i64>().ok();
    let needle = selector.to_lowercase();
    let mut found: Vec<_> = removed
        .into_iter()
        .filter(|r| match id {
            Some(id) => r.book.id == Some(id),
            None => r.book.display_title().to_lowercase().contains(&needle),
        })
        .collect();
    match found.len() {
        0 => bail!("nothing in Recently deleted matches '{selector}' — try `bookmole removed`"),
        1 => Ok(found.remove(0)),
        _ => {
            let mut msg = format!("'{selector}' is ambiguous:\n");
            for r in &found {
                msg.push_str(&format!("  {}\n", render::book_line(&r.book)));
            }
            msg.push_str("use the #id instead");
            bail!(msg)
        }
    }
}

pub async fn restore(engine: &Engine, selector: &str) -> Result<()> {
    let removed = resolve_removed(engine, selector).await?;
    let id = removed.book.id.expect("stored book has id");
    engine.restore_book(id).await?;
    println!("restored {}", render::book_line(&removed.book));
    Ok(())
}

pub async fn removed(engine: &Engine) -> Result<()> {
    let removed = engine.removed_books().await?;
    if removed.is_empty() {
        println!("Recently deleted is empty — `bookmole rm <book>` moves a book there");
        return Ok(());
    }
    for r in &removed {
        let newer = if r.newer_work {
            "; newer work arrived since"
        } else {
            ""
        };
        println!(
            "{}  removed {}, goes for good here after {}{newer}",
            render::book_line(&r.book),
            render::date(r.removed_at),
            render::date(r.goes_after),
        );
    }
    println!("    bookmole restore <book>");
    Ok(())
}

pub async fn progress(
    engine: &Engine,
    selector: &str,
    page: Option<i64>,
    finished: bool,
    reread: bool,
) -> Result<()> {
    let book = resolve_one(engine, selector).await?;
    let id = book.id.expect("stored book has id");
    if reread {
        if finished {
            bail!("--reread and --finished contradict each other");
        }
        engine.reread(id).await?;
    }
    let updated = engine
        .update_progress(id, page, finished.then_some(true))
        .await?;

    println!("{}", render::book_line(&updated));
    let readings = engine.list_readings(id).await?;
    let touched = engine.active_reading(id).await?;
    let touched = touched.as_ref().or(readings.last());
    if let Some(r) = touched
        && let Some(nth) = readings.iter().position(|x| x.id == r.id)
    {
        println!("  {}", render::reading_line(r, nth + 1, readings.len()));
    }
    if finished {
        println!(
            "\n🎉 finished {}! congratulations.",
            updated.display_title()
        );
        println!("your reflection is here when you want it:  bookmole reflect {id}");
    }
    Ok(())
}

pub async fn merge(
    engine: &Engine,
    src_selector: &str,
    dst_selector: &str,
    yes: bool,
) -> Result<()> {
    let src = resolve_one(engine, src_selector).await?;
    let dst = resolve_one(engine, dst_selector).await?;
    let (Some(src_id), Some(dst_id)) = (src.id, dst.id) else {
        bail!("both books must be saved before they can be merged");
    };
    if src_id == dst_id {
        println!("{} is already one book.", src.display_title());
        return Ok(());
    }

    if !yes
        && !prompt::confirm(&format!(
            "fold {} into {}, keeping the second's details? one of the two is deleted",
            render::book_line(&src),
            render::book_line(&dst),
        ))?
    {
        println!("cancelled.");
        return Ok(());
    }

    let r = engine.merge_books(src_id, dst_id).await?;
    let remains = engine
        .get_book(r.remains)
        .await?
        .map_or_else(|| format!("#{}", r.remains), |b| render::book_line(&b));
    println!("merged into {remains}");
    println!(
        "  {} highlights moved, {} dropped as duplicates",
        r.highlights_moved, r.highlights_dropped
    );
    println!(
        "  {} notes, {} flashcards moved ({} dropped), {} device links moved",
        r.notes_moved, r.flashcards_moved, r.flashcards_dropped, r.device_links_moved
    );
    println!("  {} readings moved", r.readings_moved);
    Ok(())
}

pub async fn highlights(engine: &Engine, selector: &str) -> Result<()> {
    let book = resolve_one(engine, selector).await?;
    let id = book.id.expect("stored book has id");
    let hs = engine.list_highlights(id).await?;
    if hs.is_empty() {
        match engine.pdf_marks_unread(id).await? {
            Some(why) => println!(
                "no highlights for {} — its PDF was not read: {}",
                book.display_title(),
                why.detail
            ),
            None => println!(
                "no highlights for {} — try `bookmole ko import`",
                book.display_title()
            ),
        }
        return Ok(());
    }
    println!("{} — {} highlights\n", book.display_title(), hs.len());

    let readings = engine.list_readings(id).await?;
    if readings.len() < 2 {
        for h in &hs {
            print_highlight(h, "  ");
        }
        return Ok(());
    }

    for (i, r) in readings.iter().enumerate() {
        println!("  {}", render::reading_line(r, i + 1, readings.len()));
        let mine: Vec<_> = hs.iter().filter(|h| h.reading_id == Some(r.id)).collect();
        if mine.is_empty() {
            println!("    (none)");
        }
        for h in mine {
            print_highlight(h, "    ");
        }
        println!();
    }

    // `reading_id` is NULL when no reading's window holds the capture date; those are listed last.
    let unplaced: Vec<_> = hs.iter().filter(|h| h.reading_id.is_none()).collect();
    if !unplaced.is_empty() {
        println!("  not placed in a reading ({})", unplaced.len());
        for h in unplaced {
            print_highlight(h, "    ");
        }
    }
    Ok(())
}

fn print_highlight(h: &bookmole::Highlight, indent: &str) {
    let page = h.page.map(|p| format!("p.{p} ")).unwrap_or_default();
    let chapter = h
        .chapter
        .as_deref()
        .map(|c| format!("[{c}] "))
        .unwrap_or_default();
    println!("{indent}{page}{chapter}{}", render::highlight_words(h));
    if let Some(note) = &h.origin_note {
        println!("{indent}    ↳ {note}");
    }
    if let Some(annotation) = &h.annotation {
        println!("{indent}    » {annotation}");
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use bookmole::providers::{MetadataProvider, ProviderBook, ProviderId, SearchRequest};
    use bookmole::{Book, EngineConfig};

    use super::*;

    /// One edition, found by its ISBN and by any search.
    struct OneEdition(Book);

    #[async_trait]
    impl MetadataProvider for OneEdition {
        fn id(&self) -> ProviderId {
            ProviderId::OpenLibrary
        }
        async fn search(&self, _req: &SearchRequest) -> bookmole::Result<Vec<ProviderBook>> {
            Ok(vec![ProviderBook {
                book: self.0.clone(),
                provider: ProviderId::OpenLibrary,
                position: 0,
            }])
        }
        async fn by_isbn(&self, _isbn: &str) -> bookmole::Result<Option<ProviderBook>> {
            Ok(self
                .search(&SearchRequest::default())
                .await?
                .into_iter()
                .next())
        }
    }

    /// A book added by its ISBN with its cover is in the library, cover and all.
    #[tokio::test]
    async fn a_book_added_by_isbn_with_its_cover_is_in_the_library() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = Engine::open(EngineConfig::rooted_at(dir.path()))
            .await
            .unwrap();
        engine.fetch_covers_from_loopback();
        let (_covers, cover_url) = bookmole::test_server::serve_cover().unwrap();
        engine.replace_providers(vec![Box::new(OneEdition(Book {
            title: Some("Middlemarch".into()),
            authors: vec!["George Eliot".into()],
            isbn_13: Some("9780141439549".into()),
            cover_url: Some(cover_url),
            ..Book::default()
        }))]);

        add_isbn(&engine, "9780141439549", false).await.unwrap();

        let storage = engine.storage();
        let book = storage
            .find_book_by_isbn("9780141439549")
            .await
            .unwrap()
            .expect("saved");
        assert!(book.cover_path.is_some(), "the cover came: {book:?}");
        assert!(storage.in_library(book.id.unwrap()).await.unwrap());
    }
}
