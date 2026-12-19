//! `bookmole ref` and `bookmole passage`: a permanent reference for something in the library,
//! and the passage one names.

use anyhow::{Result, bail};
use bookmole::refs::{EntityUri, RefKind};
use bookmole::{Engine, EngineError};
use bookmole_api::PassageDto;

use crate::render;

/// What `bookmole ref` names, as typed.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum Kind {
    Item,
    Passage,
    Note,
    List,
}

impl From<Kind> for RefKind {
    fn from(k: Kind) -> Self {
        match k {
            Kind::Item => RefKind::Item,
            Kind::Passage => RefKind::Passage,
            Kind::Note => RefKind::Note,
            Kind::List => RefKind::List,
        }
    }
}

/// Prints the `bookmole://` URI of a row, making its reference if it has none. An item may be
/// named as `bookmole show` takes it; the others by id.
pub async fn make(engine: &Engine, kind: Kind, selector: &str, json: bool) -> Result<()> {
    let kind = RefKind::from(kind);
    let id = match (kind, selector.trim().parse::<i64>()) {
        // As `show` takes it: an ISBN reads as a number too.
        (RefKind::Item, _) => super::resolve_one(engine, selector)
            .await?
            .id
            .unwrap_or_default(),
        (_, Ok(id)) => id,
        (_, Err(_)) => bail!(
            "{} ids are numbers — `{selector}` is not one",
            kind.as_str()
        ),
    };
    let reference = match engine.ensure_ref(kind, id).await {
        Ok(r) => r,
        Err(EngineError::NotFound(_)) => bail!("{}", no_such(kind, id)),
        Err(e) => return Err(e.into()),
    };
    let uri = EntityUri::new(kind, reference).to_string();
    if json {
        let out = serde_json::json!({
            "kind": kind.as_str(),
            "id": id,
            "ref": reference.to_string(),
            "uri": uri,
        });
        println!("{out}");
    } else {
        println!("{uri}");
    }
    Ok(())
}

/// Prints the passage an id, a reference or a `bookmole://passage/` URI names.
pub async fn show_passage(engine: &Engine, named: &str, json: bool) -> Result<()> {
    let found = match named.trim().parse::<i64>() {
        Ok(id) => engine.passage(id).await,
        Err(_) => engine.passage_by_ref(named).await,
    };
    let passage = match found {
        Ok(p) => p,
        Err(EngineError::NotFound(_)) => bail!("{}", no_passage(named)),
        Err(EngineError::InvalidInput(_)) => bail!("{}", not_a_passage(named)),
        Err(e) => return Err(e.into()),
    };
    if json {
        println!("{}", serde_json::to_string(&PassageDto::from(passage))?);
        return Ok(());
    }
    let mut about = format!("#{}", passage.id);
    if let Some(book) = &passage.book {
        about.push(' ');
        about.push_str(book.display_title());
    }
    if let Some(page) = passage.page {
        about.push_str(&format!(" — p.{page}"));
    }
    if let Some(chapter) = passage.chapter.as_deref().filter(|c| !c.trim().is_empty()) {
        about.push_str(&format!(", {chapter}"));
    }
    println!("{about}");
    println!("  {}", passage.text.trim());
    if let Some(a) = passage
        .annotation
        .as_deref()
        .filter(|a| !a.trim().is_empty())
    {
        println!("  note: {}", a.trim());
    }
    let mut marked = format!(
        "  marked {} in {}",
        render::date(passage.marked_at),
        passage.origin
    );
    if let Some(colour) = &passage.colour {
        marked.push_str(&format!(", {colour}"));
    }
    println!("{marked}");
    if let Some(r) = passage.reference {
        println!("  {}", EntityUri::new(RefKind::Passage, r));
    }
    Ok(())
}

/// Pure so the wording is testable.
fn no_such(kind: RefKind, id: i64) -> String {
    let list = match kind {
        RefKind::Item => "bookmole list",
        RefKind::Passage => "bookmole query --passages",
        RefKind::Note => "bookmole notes",
        RefKind::List => return format!("no list with id {id}"),
    };
    format!(
        "no {} with id {id} — `{list}` shows their ids",
        kind.as_str()
    )
}

fn no_passage(named: &str) -> String {
    format!(
        "no passage here is `{}` — it may not have synced yet; `bookmole query --passages` \
         lists the passages this library holds",
        named.trim()
    )
}

fn not_a_passage(named: &str) -> String {
    format!(
        "`{}` is not a passage id, reference or bookmole://passage/ link",
        named.trim()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_row_names_where_to_find_ids() {
        assert_eq!(
            no_such(RefKind::Note, 42),
            "no note with id 42 — `bookmole notes` shows their ids"
        );
        assert!(not_a_passage(" bookmole://item/x ").starts_with("`bookmole://item/x`"));
    }

    /// An ISBN names the item that carries it, as `bookmole show` reads it, though it is a number.
    #[tokio::test]
    async fn an_item_is_named_by_its_isbn() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::open(bookmole::EngineConfig::in_memory(tmp.path()))
            .await
            .unwrap();
        let book = engine
            .save_book(&bookmole::Book {
                title: Some("Middlemarch".into()),
                isbn_13: Some("9780141439549".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        let id = book.id.unwrap();
        assert_eq!(engine.ref_of(RefKind::Item, id).await.unwrap(), None);
        make(&engine, Kind::Item, "9780141439549", true)
            .await
            .unwrap();
        assert!(engine.ref_of(RefKind::Item, id).await.unwrap().is_some());
    }
}
