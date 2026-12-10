use anyhow::{Result, bail};
use bookmole::zotero::{
    ZoteroChange, ZoteroMatch, ZoteroOptions, ZoteroOutcome, ZoteroReport, ZoteroWork,
};
use bookmole::{Engine, EngineError};

pub async fn read(engine: &Engine, new: bool, base: Option<String>) -> Result<()> {
    let report = match engine.read_zotero(&ZoteroOptions { base, new }).await {
        Ok(r) => r,
        Err(EngineError::Http(_) | EngineError::Timeout { .. }) => bail!(
            "Zotero did not answer. Is it running on this computer, and does it let other \
             applications in (Zotero's settings > Advanced > Allow other applications on this \
             computer to communicate with Zotero)?"
        ),
        Err(e) => return Err(e.into()),
    };
    for w in &report.works {
        print_work(w);
    }
    if !report.works.is_empty() {
        println!();
    }
    print_summary(&report);
    if let Some(why) = &report.stopped {
        bail!(
            "the read stopped part way: {why}. What it took is kept, and the next `bookmole \
             zotero read` goes on from there."
        );
    }
    Ok(())
}

pub async fn link(engine: &Engine, key: &str, book: &str) -> Result<()> {
    let book = super::resolve_one(engine, book).await?;
    let Some(book_id) = book.id else {
        bail!("that book has no id");
    };
    let report = engine.link_zotero_work(key, book_id).await?;
    for w in &report.works {
        print_work(w);
    }
    print_summary(&report);
    Ok(())
}

fn title(w: &ZoteroWork) -> &str {
    w.title.as_deref().unwrap_or("(untitled)")
}

fn print_work(w: &ZoteroWork) {
    match &w.outcome {
        ZoteroOutcome::Created { book_id } => println!("new      #{book_id} {}", title(w)),
        ZoteroOutcome::Matched { book_id, by } => {
            let how = match by {
                ZoteroMatch::Reader => "as you said",
                ZoteroMatch::Identifier => "already its book",
                ZoteroMatch::Attachment => "the book of its attachment",
                ZoteroMatch::Isbn => "by its ISBN",
                ZoteroMatch::Title => "by its title and authors",
            };
            println!("placed   #{book_id} {} ({how})", title(w));
        }
        ZoteroOutcome::Unmatched { candidates } => {
            println!("undecided {} {}", w.key, title(w));
            for c in candidates {
                println!(
                    "    maybe #{}: {} ({:.0}%)",
                    c.book_id,
                    c.title,
                    c.score * 100.0
                );
            }
            println!(
                "    it is one of those : bookmole zotero link {} <book>",
                w.key
            );
            println!("    or it is not       : bookmole zotero read --new");
        }
    }
}

fn library_name(library: Option<&str>) -> String {
    library.map_or_else(
        || "no zotero.org library".to_string(),
        |l| format!("zotero.org's {l}"),
    )
}

fn print_summary(r: &ZoteroReport) {
    let anew = "every item was read again, and nothing was taken as deleted";
    match &r.changed {
        Some(ZoteroChange::Installation) => println!(
            "This Zotero is another installation than the one read before, or numbered its items \
             anew: {anew}."
        ),
        Some(ZoteroChange::Library { was, now }) => println!(
            "Zotero is signed in to {} now, and was to {}: {anew}.",
            library_name(now.as_deref()),
            library_name(was.as_deref())
        ),
        Some(ZoteroChange::Earlier) => println!(
            "Zotero's library is at an earlier version than at the last read (a backup put \
             back?): {anew}."
        ),
        None => {}
    }
    if r.listed == 0 && r.stopped.is_none() {
        println!(
            "Zotero listed no items. If its library holds some, check that Zotero opened the \
             data directory you use; nothing was taken as deleted."
        );
    }
    let count =
        |want: fn(&ZoteroOutcome) -> bool| r.works.iter().filter(|w| want(&w.outcome)).count();
    let made = count(|o| matches!(o, ZoteroOutcome::Created { .. }));
    let placed = count(|o| matches!(o, ZoteroOutcome::Matched { .. }));
    let undecided = count(|o| matches!(o, ZoteroOutcome::Unmatched { .. }));
    println!(
        "{} items read from Zotero; {made} books made, {placed} placed on books you had, \
         {undecided} left for you to decide about.",
        r.read
    );
    println!(
        "{} highlights added, {} refreshed, {} unchanged.",
        r.highlights.inserted, r.highlights.updated, r.highlights.unchanged
    );
    if r.annotations_waiting > 0 {
        println!(
            "{} annotations wait for their work to have a book here.",
            r.annotations_waiting
        );
    }
    if r.annotations_left > 0 {
        println!(
            "{} annotations are images or drawings, which are not kept.",
            r.annotations_left
        );
    }
    if r.items_too_large > 0 {
        println!("{} items were too large to read.", r.items_too_large);
    }
    if r.removed > 0 {
        println!(
            "{} highlights removed: Zotero put their annotations in its trash.",
            r.removed
        );
    }
    if r.kept > 0 {
        println!(
            "{} highlights kept although Zotero put their annotations in its trash: each carries \
             something of yours (an annotation, a note, a card or a citation).",
            r.kept
        );
    }
    if r.passed_over > 0 {
        println!(
            "{} works stay without a book, as you removed their books for good; a work gets one \
             again once it changes in Zotero.",
            r.passed_over
        );
    }
    for (key, citekey) in &r.refused_keys {
        println!(
            "Zotero's citation key {citekey:?} for {key} is not one Bookmole can hold; it was \
             left out."
        );
    }
    for said in &r.diagnostics {
        println!("{said}");
    }
    if r.missing > 0 {
        println!(
            "{} items Zotero listed were gone when asked for; the next read asks again.",
            r.missing
        );
    }
    if r.unreadable > 0 {
        println!(
            "{} items Zotero listed in a form Bookmole does not read.",
            r.unreadable
        );
    }
    if r.unsteady {
        println!(
            "Zotero's items changed while this read went through them; the next read looks again."
        );
    }
    if r.left > 0 {
        println!(
            "{} changed items are left for the next `bookmole zotero read`, which goes on from \
             here.",
            r.left
        );
    }
    if !r.complete && r.stopped.is_none() {
        println!(
            "Not every change was taken in; the next `bookmole zotero read` goes on from here."
        );
    }
}
