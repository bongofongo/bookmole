use std::path::Path;

use anyhow::{Result, bail};
use bookmole::{
    Engine, EngineError, FileImportOptions, FileOutcome, FoundIn, ItemSuggestion, RelatedItem,
};

use super::resolve_one;
use crate::render;

/// `add`: an ISBN as it always was; a DOI or an arXiv id looked up with its owner and saved.
pub async fn add(engine: &Engine, text: &str, no_cover: bool) -> Result<()> {
    if written_as_isbn(text) {
        return super::book::add_isbn(engine, text, no_cover).await;
    }
    let Some((scheme, value)) = bookmole::identifiers::classify(text) else {
        bail!("'{text}' is not an ISBN, a DOI or an arXiv id");
    };
    if scheme == "isbn" {
        return super::book::add_isbn(engine, text, no_cover).await;
    }
    let lookup = engine.lookup_identifier(text).await?;
    for w in &lookup.warnings {
        eprintln!("warning: {w}");
    }
    let Some(found) = lookup.results.into_iter().next() else {
        if lookup.none_asked {
            bail!("no provider that knows {scheme} {value} is turned on, so nothing was asked");
        }
        if lookup.warnings.is_empty() {
            bail!("no record found for {scheme} {value}");
        }
        bail!("{scheme} {value} could not be looked up now; try again later");
    };
    let saved = engine.save_item_record(&found.record).await?;
    match found.shelf_id {
        Some(_) => println!("already in the library: {}", render::book_line(&saved)),
        None => println!("saved {}", render::book_line(&saved)),
    }
    if let Some(kind) = &saved.kind {
        println!("  kind: {kind}");
    }
    Ok(())
}

/// `import`: the file added as an item, identified from what it says where a provider agrees.
pub async fn import(engine: &Engine, path: &Path, new: bool) -> Result<()> {
    let report = engine.import_file(path, FileImportOptions { new }).await?;
    let Some(id) = report.book_id else {
        println!("{} may be a book you already have:", path.display());
        for c in &report.candidates {
            println!(
                "    maybe #{}: {} ({:.0}%)",
                c.book_id,
                c.title,
                c.score * 100.0
            );
        }
        println!("    or add it as its own item: --new");
        return Ok(());
    };
    let book = engine
        .get_book(id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("book #{id} is gone"))?;
    let line = render::book_line(&book);
    match (&report.outcome, report.created_book) {
        (FileOutcome::AlreadyOwned, _) => println!("already in the library: {line}"),
        (_, true) => println!("added {line}"),
        (_, false) => println!("added the file to {line}"),
    }
    if report.restored {
        println!("  it was in Recently deleted and is back in the library");
    }
    if let Some(e) = &report.store_error {
        eprintln!("not copied into the book store: {e}");
    }
    if let Some(at) = report.store_file.as_ref().and_then(|f| f.path.as_ref()) {
        println!("  kept in the book store at {}", at.display());
    }

    let offered = engine.item_suggestions(id).await?;
    let waiting = engine.pending_identifiers(id).await?;
    match &report.identified_by {
        Some(by) => println!(
            "  identified as {} by {} {}, read from {}",
            book.kind.as_deref().unwrap_or("an item"),
            by.scheme,
            by.value,
            found_in(by.found_in)
        ),
        None if offered.is_empty() && waiting.is_empty() && report.created_book => {
            println!("  not identified; `bookmole set {id} --kind <kind>` says what it is");
        }
        None => {}
    }
    if !offered.is_empty() {
        println!("  a record is offered whose title is not the file's: bookmole identify {id}");
    }
    for c in &waiting {
        println!(
            "  not looked up yet: {} {}; `bookmole identify` tries again",
            c.scheme, c.value
        );
    }
    if report.created_book && !engine.list_highlights(id).await?.is_empty() {
        println!("  its marks: bookmole highlights {id}");
    }
    Ok(())
}

/// `identify`: one retry pass, then what is offered; or take or set aside one offer.
pub async fn identify(
    engine: &Engine,
    selector: Option<&str>,
    accept: Option<i64>,
    dismiss: Option<i64>,
) -> Result<()> {
    let no_such = |offer: i64| {
        anyhow::anyhow!("no record offered as {offer} — `bookmole identify <book>` lists them")
    };
    if let Some(offer) = accept {
        let id = match engine.accept_item_suggestion(offer).await {
            Err(EngineError::NotFound(_)) => return Err(no_such(offer)),
            other => other?,
        };
        let book = engine.get_book(id).await?;
        let line = book.map_or_else(|| format!("#{id}"), |b| render::book_line(&b));
        println!("took the record for {line}");
        return Ok(());
    }
    if let Some(offer) = dismiss {
        match engine.dismiss_item_suggestion(offer).await {
            Err(EngineError::NotFound(_)) => return Err(no_such(offer)),
            Ok(true) => println!("set aside; it is not offered again"),
            Ok(false) => println!("already set aside"),
            Err(e) => return Err(e.into()),
        }
        return Ok(());
    }

    let book = match selector {
        Some(s) => Some(resolve_one(engine, s).await?),
        None => None,
    };
    let report = engine.identify_pending().await?;
    for w in &report.warnings {
        eprintln!("warning: {w}");
    }
    for &id in &report.identified {
        if let Some(b) = engine.get_book(id).await? {
            println!("identified {}", render::book_line(&b));
        }
    }
    if report.kinds > 0 {
        println!(
            "{} with an EPUB here now of kind book",
            plural(report.kinds, "item")
        );
    }
    if !report.warnings.is_empty() {
        println!("what could not be looked up is tried again by the next `bookmole identify`");
    }

    let mut shown = Vec::new();
    match &book {
        Some(b) => shown.extend(b.id),
        None => shown.extend(report.suggested.iter().copied()),
    }
    for id in shown {
        let Some(b) = engine.get_book(id).await? else {
            continue;
        };
        let offered = engine.item_suggestions(id).await?;
        let waiting = engine.pending_identifiers(id).await?;
        if offered.is_empty() && waiting.is_empty() {
            if book.is_some() {
                println!(
                    "{}: nothing offered, nothing waiting",
                    render::book_line(&b)
                );
            }
            continue;
        }
        println!("{}", render::book_line(&b));
        for s in &offered {
            println!("  {}", offer_line(s));
        }
        if !offered.is_empty() {
            println!("    take one: bookmole identify --accept <offer>");
            println!("    set one aside: bookmole identify --dismiss <offer>");
        }
        for c in &waiting {
            println!("  not looked up yet: {} {}", c.scheme, c.value);
        }
    }
    if book.is_none() && report.identified.is_empty() && report.suggested.is_empty() {
        println!("nothing newly identified — `bookmole identify <book>` shows one book's offers");
    }
    Ok(())
}

/// Text that can only be meant as an ISBN: digits, hyphens and spaces, with an `X` at the end,
/// ten or thirteen characters once those are dropped. It goes to the ISBN path whether or not
/// its check digit is right.
fn written_as_isbn(text: &str) -> bool {
    let text = text.trim();
    if !text
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '-' | ' ' | 'x' | 'X'))
    {
        return false;
    }
    let kept: Vec<char> = text.chars().filter(|c| !matches!(c, '-' | ' ')).collect();
    let x_only_last = kept
        .iter()
        .take(kept.len().saturating_sub(1))
        .all(char::is_ascii_digit);
    matches!(kept.len(), 10 | 13) && x_only_last
}

fn offer_line(s: &ItemSuggestion) -> String {
    match s.record() {
        Ok(r) => {
            let title = r.book.title.as_deref().unwrap_or("(untitled)");
            let authors = if r.book.authors.is_empty() {
                String::new()
            } else {
                format!(" — {}", r.book.authors.join(", "))
            };
            let year = r
                .book
                .publish_year
                .map(|y| format!(" ({y})"))
                .unwrap_or_default();
            format!("offer {}: {title}{authors}{year}  [{}]", s.id, s.key)
        }
        Err(_) => format!("offer {}: [{}] from {}", s.id, s.key, s.provider),
    }
}

fn found_in(at: FoundIn) -> &'static str {
    match at {
        FoundIn::Xmp => "its XMP metadata",
        FoundIn::Info => "its document info",
        FoundIn::ArxivStamp => "arXiv's stamp on its first page",
        FoundIn::FirstPage => "its first page",
        FoundIn::CopyrightPage => "its copyright page",
        FoundIn::Epub => "its EPUB metadata",
    }
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

/// The lines `show` adds for an item's identifiers and details.
pub async fn show_item(engine: &Engine, id: i64) -> Result<()> {
    for i in engine.item_identifiers(id).await? {
        println!("  {:<14} {}", i.scheme, i.value);
    }
    for f in engine.item_fields(id).await? {
        println!("  {:<14} {}", f.field, f.value);
    }
    for whole in engine.wholes_of(id).await? {
        println!("  {:<14} {}", "part of", related_line(&whole));
    }
    let parts = engine.parts_of(id).await?;
    if !parts.is_empty() {
        println!("  parts");
        for part in &parts {
            println!("    {}", related_line(part));
        }
    }
    Ok(())
}

fn related_line(r: &RelatedItem) -> String {
    let id = r.book.id.map(|i| format!("#{i} ")).unwrap_or_default();
    let title = r.book.title.as_deref().unwrap_or("(untitled)");
    match &r.tie.locator {
        Some(locator) => format!("{id}{title}, {locator}"),
        None => format!("{id}{title}"),
    }
}

/// `part`: one item said to be a part of another, or said not to be.
pub async fn part(
    engine: &Engine,
    part: &str,
    whole: &str,
    pages: Option<&str>,
    position: Option<i64>,
    remove: bool,
) -> Result<()> {
    let part = resolve_one(engine, part).await?;
    let whole = resolve_one(engine, whole).await?;
    let (Some(part_id), Some(whole_id)) = (part.id, whole.id) else {
        bail!("both items must be in the library");
    };
    let part_title = part.title.as_deref().unwrap_or("(untitled)");
    let whole_title = whole.title.as_deref().unwrap_or("(untitled)");
    if remove {
        if engine.remove_part_of(part_id, whole_id).await? {
            println!("#{part_id} {part_title} is no longer a part of #{whole_id} {whole_title}");
        } else {
            println!(
                "#{part_id} {part_title} was not a part of #{whole_id} {whole_title}; \
                 `bookmole show {part_id}` lists what it is a part of"
            );
        }
        return Ok(());
    }
    engine
        .set_part_of(part_id, whole_id, position, pages)
        .await?;
    println!("#{part_id} {part_title} is a part of #{whole_id} {whole_title}");
    Ok(())
}
