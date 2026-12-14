use std::path::Path;

use anyhow::{Result, bail};
use bookmole::cite::{BibliographyFormat, CiteKey};
use bookmole::{
    Engine, EngineError, FileImportOptions, FileOutcome, FoundIn, ItemSuggestion, PdfUnread,
    RecordSaved, RelatedItem,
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
    let (saved, how) = engine.save_item_record_reported(&found.record).await?;
    match found.shelf_id {
        Some(_) => println!("already in the library: {}", render::book_line(&saved)),
        None => println!("saved {}", render::book_line(&saved)),
    }
    if let Some(id) = saved.id {
        match how {
            RecordSaved::Written => {}
            RecordSaved::Offered => println!(
                "  its record is offered, not taken: the title you gave it is not the record's; \
                 bookmole identify {id}"
            ),
            RecordSaved::Dismissed => println!(
                "  its record is not taken: the title you gave it is not the record's, and you \
                 dismissed its offer"
            ),
        }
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
    if let Some(why) = report.unread {
        println!("  its text was not read: {}", unread(why));
    }
    if let Some(at) = report.store_file.as_ref().and_then(|f| f.path.as_ref()) {
        println!("  kept in the book store at {}", at.display());
    }
    if let Some(why) = &report.marks_unread {
        println!("  its marks were not read: {}", why.detail);
    }

    let offered = engine.item_suggestions(id).await?;
    let waiting = engine.pending_identifiers(id).await?;
    match &report.identified_by {
        Some(by) => println!(
            "  identified as {} by {} {}, read from {}",
            book.shown_kind().unwrap_or("an item"),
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

fn unread(why: PdfUnread) -> &'static str {
    match why {
        PdfUnread::TooLarge => "too large to read on this device",
        PdfUnread::TooComplex => "too complex to read",
        PdfUnread::Encrypted => "it is encrypted",
        PdfUnread::Unreadable => "it is damaged, or not a PDF",
        PdfUnread::ReaderNotStarted => "the PDF reader did not start; importing it again retries",
    }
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
    let mut line = format!("{id}{title}");
    if let Some(locator) = &r.tie.locator {
        line.push_str(&format!(", {locator}"));
    }
    if let Some(position) = r.tie.position {
        line.push_str(&format!(", place {position}"));
    }
    line
}

/// The one item `selector` names, in the library or in Recently deleted.
async fn resolve_even_removed(engine: &Engine, selector: &str) -> Result<bookmole::Book> {
    let mut found = engine.resolve_books(selector).await?;
    if found.is_empty() {
        let id = selector.trim_start_matches('#').parse::<i64>().ok();
        let needle = selector.to_lowercase();
        found = engine
            .removed_books()
            .await?
            .into_iter()
            .map(|r| r.book)
            .filter(|b| match id {
                Some(id) => b.id == Some(id),
                None => b.display_title().to_lowercase().contains(&needle),
            })
            .collect();
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => bail!(
            "no book in the library or in Recently deleted matches '{selector}' — try \
             `bookmole list` or `bookmole removed`"
        ),
        _ => bail!("'{selector}' matches more than one book — use the #id instead"),
    }
}

/// `part`: one item said to be a part of another, or said not to be.
pub async fn part(
    engine: &Engine,
    part: &str,
    whole: &str,
    pages: Option<&str>,
    position: Option<u32>,
    remove: bool,
) -> Result<()> {
    // A tie to a book in Recently deleted is not listed and can still be taken back; one said
    // of such a book is refused with the way to bring it back.
    let part = resolve_even_removed(engine, part).await?;
    let whole = resolve_even_removed(engine, whole).await?;
    let (Some(part_id), Some(whole_id)) = (part.id, whole.id) else {
        bail!("both items must be in the library");
    };
    let part_title = part.title.as_deref().unwrap_or("(untitled)");
    let whole_title = whole.title.as_deref().unwrap_or("(untitled)");
    if part_id == whole_id {
        bail!("'#{part_id} {part_title}' was named twice; give the item it is a part of with --of");
    }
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
    if let Some(pages) = pages.map(str::trim)
        && (pages.len() > bookmole::MAX_LOCATOR_LEN || pages.chars().any(char::is_control))
    {
        bail!(
            "--pages takes the pages as printed, on one line and at most {} bytes: --pages 98-118",
            bookmole::MAX_LOCATOR_LEN
        );
    }
    let before = engine
        .wholes_of(part_id)
        .await?
        .into_iter()
        .find(|w| w.book.id == Some(whole_id))
        .map(|w| w.tie);
    match engine
        .set_part_of(part_id, whole_id, position.map(i64::from), pages)
        .await
    {
        Ok(()) => {}
        Err(bookmole::EngineError::InRecentlyDeleted { book_id }) => bail!(
            "#{book_id} is in Recently deleted; `bookmole restore {book_id}` brings it back, \
             then say this again"
        ),
        Err(bookmole::EngineError::TiedThroughHidden(tie)) => bail!(
            "{tie}\n`bookmole show` does not list it; \
             `bookmole part {} --of {} --remove` takes it back",
            tie.part,
            tie.whole
        ),
        // What is left once the input is checked: `whole` is already a part of `part`.
        Err(bookmole::EngineError::InvalidInput(said)) => bail!(
            "{said}\n`bookmole show {whole_id}` lists what #{whole_id} is a part of; \
             `bookmole part <part> --of <whole> --remove` takes a tie back"
        ),
        Err(other) => return Err(other.into()),
    }
    println!("#{part_id} {part_title} is a part of #{whole_id} {whole_title}");
    // Saying a part again replaces what the reader said, so what is left out is cleared.
    if let Some(before) = before {
        let gone = if before.source == "user" {
            "no longer recorded".to_owned()
        } else {
            format!("no longer shown, as {} gives them", before.source)
        };
        if let (Some(was), None) = (&before.locator, pages) {
            println!("  its pages there ({was}) are {gone}; add `--pages {was}` to keep them");
        }
        if let (Some(was), None) = (before.position, position) {
            println!("  its place ({was}) is {gone}; add `--position {was}` to keep it");
        }
    }
    Ok(())
}

/// `bib`: a bibliography of the books named, or of the whole library, printed or written.
pub async fn bib(
    engine: &Engine,
    selectors: &[String],
    csl: bool,
    out: Option<&Path>,
    force: bool,
    quiet: bool,
) -> Result<()> {
    let mut ids = Vec::new();
    for selector in selectors {
        ids.extend(resolve_one(engine, selector).await?.id);
    }
    let format = if csl {
        BibliographyFormat::CslJson
    } else {
        BibliographyFormat::BibLatex
    };
    let wanted = (!selectors.is_empty()).then_some(ids.as_slice());
    let bibliography = engine.bibliography(wanted, format).await?;
    if bibliography.keys.is_empty() {
        if let Some(r) = engine.removed_books().await?.first() {
            bail!(
                "nothing to cite: every book is in Recently deleted. Bring one back with \
                 `bookmole restore {}`, or see them all with `bookmole removed`",
                r.book.id.unwrap_or_default()
            );
        }
        bail!("nothing to cite: the library is empty. Add a book with `bookmole add`");
    }
    if !quiet {
        warn_of_keys(&bibliography.keys);
    }
    match out {
        Some(path) => {
            write_new(path, &bibliography.text, force)?;
            println!(
                "wrote {} to {}",
                plural(bibliography.keys.len(), "item"),
                path.display()
            );
        }
        None => write_data(&bibliography.text)?,
    }
    Ok(())
}

/// `quotes`: a book's highlights as Markdown with citations, and a .bib beside it if asked.
pub async fn quotes(
    engine: &Engine,
    selector: &str,
    bib: Option<&Path>,
    force: bool,
    quiet: bool,
) -> Result<()> {
    let book = resolve_one(engine, selector).await?;
    let Some(id) = book.id else {
        bail!("the book must be in the library");
    };
    let quotes = engine.quotes(id).await?;
    if let Some(path) = bib {
        let ids: Vec<i64> = quotes.cited.iter().map(|k| k.book_id).collect();
        let bibliography = engine
            .bibliography(Some(&ids), BibliographyFormat::BibLatex)
            .await?;
        write_new(path, &bibliography.text, force)?;
    }
    if !quiet {
        warn_of_keys(&quotes.cited);
        if !quotes.without_words.is_empty() {
            eprintln!(
                "warning: {} left out: no words could be read under {}",
                plural(quotes.without_words.len(), "highlight"),
                if quotes.without_words.len() == 1 {
                    "it"
                } else {
                    "them"
                }
            );
        }
    }
    write_data(&quotes.markdown)
}

/// A bibliography or quotes on stdout: data for a file or another program, so written byte for
/// byte as `--out` writes it and not as the text this program prints to be read.
fn write_data(text: &str) -> Result<()> {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    out.write_all(text.as_bytes())?;
    out.flush()?;
    Ok(())
}

fn warn_of_keys(keys: &[CiteKey]) {
    for k in keys.iter().filter(|k| k.clashed) {
        eprintln!(
            "warning: #{} is cited as {} because another item has the same key; give it its \
             own with `bookmole citekey {} KEY`",
            k.book_id, k.key, k.book_id
        );
    }
}

/// Writes `text` to `path`, which must not be there unless `force`. The text is written to a
/// file beside it first and then put in its place, so an interrupted write leaves what was
/// there, and a file that appeared meanwhile is not overwritten without `force`.
fn write_new(path: &Path, text: &str, force: bool) -> Result<()> {
    use std::io::Write as _;
    if path.is_dir() {
        bail!("{} is a directory; name a file to write", path.display());
    }
    if !force && path.symlink_metadata().is_ok() {
        bail!("{} is already there. Replace it: --force", path.display());
    }
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let mut builder = tempfile::Builder::new();
    builder.prefix(".bookmole-");
    // The mode a new file is given (the umask taken off), not the temporary file's 0600, which
    // the rename would keep.
    #[cfg(unix)]
    builder
        .permissions(<std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o666));
    let mut temp = builder
        .tempfile_in(dir)
        .map_err(|e| anyhow::anyhow!("could not write in {}: {e}", dir.display()))?;
    temp.write_all(text.as_bytes())
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|e| anyhow::anyhow!("could not write {}: {e}", path.display()))?;
    if force {
        temp.persist(path)
            .map_err(|e| anyhow::anyhow!("could not write {}: {}", path.display(), e.error))?;
    } else {
        match temp.persist_noclobber(path) {
            Ok(_) => {}
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
                bail!("{} is already there. Replace it: --force", path.display())
            }
            Err(e) => bail!("could not write {}: {}", path.display(), e.error),
        }
    }
    Ok(())
}

/// `citekey`: the key a book is cited by, shown or given.
pub async fn citekey(engine: &Engine, selector: &str, key: Option<&str>) -> Result<()> {
    let book = resolve_one(engine, selector).await?;
    let Some(id) = book.id else {
        bail!("the book must be in the library");
    };
    if let Some(key) = key {
        engine
            .set_item_field(id, bookmole::citekey::FIELD, key)
            .await?;
    }
    match engine.citation_key(id).await? {
        Some(key) => println!("#{id} {} is cited as @{key}", book.display_title()),
        None => {
            let made = engine
                .bibliography(Some(&[id]), BibliographyFormat::BibLatex)
                .await?;
            match made.keys.first() {
                Some(k) => println!(
                    "#{id} {} has no citation key of its own; exports cite it as @{}. \
                     Give it one: bookmole citekey {id} KEY",
                    book.display_title(),
                    k.key
                ),
                None => println!("#{id} {} has no citation key", book.display_title()),
            }
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    /// A file written has the mode any new file is given, the umask taken off, not the 0600 of
    /// the file it was first written to; replaced, too.
    #[test]
    fn a_file_written_has_the_mode_of_a_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let made = dir.path().join("made");
        std::fs::File::create(&made).unwrap();
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let written = dir.path().join("refs.bib");
        super::write_new(&written, "@book{eliot1871,}\n", false).unwrap();
        assert_eq!(mode(&written), mode(&made));
        super::write_new(&written, "@book{eliot1872,}\n", true).unwrap();
        assert_eq!(mode(&written), mode(&made));
    }
}
