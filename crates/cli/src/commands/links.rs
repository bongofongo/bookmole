//! `bookmole links` and `bookmole backlinks`: the links a note's body holds, and the notes whose
//! links reach an item, passage, note or list.

use anyhow::{Result, bail};
use bookmole::links::LinkForm;
use bookmole::refs::{EntityUri, Fragment, RefKind};
use bookmole::storage::BodyLink;
use bookmole::{Engine, EngineError, NoteRecord};
use bookmole_api::{BacklinkDto, BodyLinkDto, NoteDto};

use super::refs::Kind;

/// Characters of a passage's text shown beside a link to it.
const PASSAGE_SHOWN: usize = 60;

/// What a note links to and what links back, one line per distinct link; a target that is not
/// here prints as text, not dropped.
pub async fn links(engine: &Engine, selector: &str, json: bool, quiet: bool) -> Result<()> {
    super::catch_up(engine, quiet).await;
    let note = super::resolve_note(engine, selector).await?;
    let out = engine.note_links_out(note.id).await?;
    let back = engine.backlinks_to(RefKind::Note, note.id).await?;
    if json {
        let doc = serde_json::json!({
            "note": NoteDto::from(note),
            "out": out.into_iter().map(BodyLinkDto::from).collect::<Vec<_>>(),
            "in": back.into_iter().map(BacklinkDto::from).collect::<Vec<_>>(),
        });
        println!("{doc}");
        return Ok(());
    }
    println!("#{} “{}”  ({})", note.id, note.title, note.file_path);

    println!("links out:");
    let mut lines = Vec::new();
    for link in &out {
        lines.push(format!("  → {}", reached(engine, link).await?));
    }
    print_distinct(lines, "  (none — a [[wikilink]] in the body makes one)");

    println!("links in:");
    let mut lines = Vec::new();
    for b in back {
        // A link to a place in its own note is listed above, as `this note`.
        if b.link.title.is_none() && b.note.id == note.id {
            continue;
        }
        lines.push(format!(
            "  ← #{:<4} “{}”{}",
            b.note.id,
            b.note.title,
            fragment(&b.link)
        ));
    }
    print_distinct(lines, "  (nothing links here yet)");
    Ok(())
}

/// The notes whose links reach an item, passage, note or list.
pub async fn backlinks(
    engine: &Engine,
    kind: Kind,
    selector: &str,
    json: bool,
    quiet: bool,
) -> Result<()> {
    super::catch_up(engine, quiet).await;
    let kind = RefKind::from(kind);
    let id = named(engine, kind, selector).await?;
    let found = match engine.backlinks_to(kind, id).await {
        Ok(found) => found,
        Err(EngineError::NotFound(_)) => bail!("no {} with id {id}", kind.as_str()),
        Err(e) => return Err(e.into()),
    };
    if json {
        let rows: Vec<BacklinkDto> = found.into_iter().map(Into::into).collect();
        println!("{}", serde_json::to_string(&rows)?);
        return Ok(());
    }
    println!("{}", describe(engine, kind, id).await?);
    if found.is_empty() {
        println!(
            "  nothing links here yet — `bookmole ref {} {id}` prints a link to put in a note",
            kind.as_str()
        );
        return Ok(());
    }
    println!("linked from:");
    let lines = found
        .iter()
        .map(|b| {
            format!(
                "  ← #{:<4} “{}”{}{}",
                b.note.id,
                b.note.title,
                fragment(&b.link),
                embedded(&b.link)
            )
        })
        .collect();
    print_distinct(lines, "");
    Ok(())
}

fn print_distinct(lines: Vec<String>, empty: &str) {
    if lines.is_empty() {
        println!("{empty}");
    }
    let mut seen = std::collections::HashSet::new();
    for line in lines {
        if seen.insert(line.clone()) {
            println!("{line}");
        }
    }
}

/// The id a selector names: an id, a reference or a `bookmole://` link of `kind`, or as
/// `bookmole show` takes an item and `bookmole links` a note.
async fn named(engine: &Engine, kind: RefKind, selector: &str) -> Result<i64> {
    let selector = selector.trim();
    if let Ok(id) = selector.parse::<i64>()
        && kind != RefKind::Item
    {
        return Ok(id);
    }
    if bookmole::refs::RefText::parse(selector).is_some() {
        let resolved = engine.resolve_ref(selector).await?;
        let named_kind = resolved.kind.as_ref().map(|k| k.as_str().to_string());
        return match (named_kind, resolved.id) {
            (Some(k), Some(id)) if k == kind.as_str() => Ok(id),
            (Some(k), _) if k != kind.as_str() => {
                bail!("`{selector}` names a {k}, not a {}", kind.as_str())
            }
            _ => bail!(
                "nothing here is `{selector}` — it may not have synced yet; `bookmole sync` \
                 fetches what your other devices have"
            ),
        };
    }
    match kind {
        RefKind::Item => Ok(super::resolve_one(engine, selector)
            .await?
            .id
            .unwrap_or_default()),
        RefKind::Note => Ok(super::resolve_note(engine, selector).await?.id),
        _ => bail!(
            "`{selector}` is not a {kind} id, reference or bookmole://{kind}/ link",
            kind = kind.as_str()
        ),
    }
}

/// One line naming the row links reach.
async fn describe(engine: &Engine, kind: RefKind, id: i64) -> Result<String> {
    Ok(match kind {
        RefKind::Passage => format!("passage #{id}{}", passage_face(engine, id).await?),
        RefKind::Item => match engine.get_book(id).await? {
            Some(b) => format!("item #{id} {}", b.display_title()),
            None => format!("item #{id}"),
        },
        RefKind::Note => match engine.get_note(id).await? {
            Some(n) => format!("#{id} “{}”", n.title),
            None => format!("note #{id}"),
        },
        RefKind::List => match engine.get_list(id).await {
            Ok(l) => format!("list #{id} “{}”", l.name),
            Err(_) => format!("list #{id}"),
        },
    })
}

/// ` Middlemarch, p.838 — “Who can quit young lives…”`, as far as it is known.
async fn passage_face(engine: &Engine, id: i64) -> Result<String> {
    let p = match engine.passage(id).await {
        Ok(p) => p,
        Err(EngineError::NotFound(_)) => return Ok(String::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = String::new();
    if let Some(book) = &p.book {
        out.push(' ');
        out.push_str(book.display_title());
    }
    if let Some(page) = p.page {
        out.push_str(&format!(", p.{page}"));
    }
    let text = p.text.split_whitespace().collect::<Vec<_>>().join(" ");
    if !text.is_empty() {
        let shown: String = text.chars().take(PASSAGE_SHOWN).collect();
        let cut = if shown.len() < text.len() { "…" } else { "" };
        out.push_str(&format!(" — “{shown}{cut}”"));
    }
    Ok(out)
}

fn fragment(link: &BodyLink) -> String {
    match &link.fragment {
        Some(Fragment::Heading(h)) => format!(" #{h}"),
        Some(Fragment::Block(b)) => format!(" #^{b}"),
        None => String::new(),
    }
}

fn embedded(link: &BodyLink) -> &'static str {
    if link.form == LinkForm::Embed {
        "  (embedded)"
    } else {
        ""
    }
}

/// What one link reaches, in words.
async fn reached(engine: &Engine, link: &BodyLink) -> Result<String> {
    let mut out = match (&link.title, link.note_id) {
        (Some(title), Some(id)) => note_face(engine, id, title).await?,
        (Some(title), None) => format!("“{title}”  (text — no note by that title yet)"),
        (None, Some(id)) if id == link.from_note && link.target.is_none() => "this note".into(),
        (None, Some(id)) if link.note_ref.is_some() => note_face(engine, id, "").await?,
        (None, None) => match &link.note_ref {
            Some(r) => format!("bookmole://note/{r}  (not here — it may not have synced yet)"),
            None => String::new(),
        },
        (None, Some(_)) => String::new(),
    };
    if link.title.is_some() || link.note_ref.is_some() || link.target.is_none() {
        out.push_str(&fragment(link));
    }
    if let Some(target) = &link.target {
        let by_ref = match (target.parsed(), link.resolved) {
            (Some((RefKind::Passage, _)), Some((RefKind::Passage, id))) => {
                format!("passage #{id}{}", passage_face(engine, id).await?)
            }
            (Some((RefKind::Note, _)), Some((RefKind::Note, id))) => {
                let title = match engine.get_note(id).await? {
                    Some(n) => n.title,
                    None => String::new(),
                };
                format!("#{id:<4} “{title}”{}", fragment(link))
            }
            (Some((kind, _)), Some((_, id))) => describe(engine, kind, id).await?,
            (Some((kind, r)), None) => format!(
                "{}  (not here — it may not have synced yet)",
                EntityUri::new(kind, r)
            ),
            (None, _) if target.kind.parse::<RefKind>().is_ok() => format!(
                "bookmole://{}/{}  (not a reference this version can read)",
                target.kind, target.reference
            ),
            (None, _) => format!(
                "bookmole://{}/{}  (a kind of link this version does not read)",
                target.kind, target.reference
            ),
        };
        if out.is_empty() {
            out = by_ref;
        } else {
            out.push_str(&format!(" — {by_ref}"));
        }
    }
    if out.is_empty() {
        out = "bookmole://  (a link that names nothing)".into();
    }
    out.push_str(embedded(link));
    Ok(out)
}

async fn note_face(engine: &Engine, id: i64, written: &str) -> Result<String> {
    let note: Option<NoteRecord> = engine.get_note(id).await?;
    let title = note.map_or_else(|| written.to_string(), |n| n.title);
    Ok(format!("#{id:<4} “{title}”"))
}
